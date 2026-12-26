// SPDX-License-Identifier: Apache-2.0
#include "webenginehost.h"

#include <QFile>
#include <QGuiApplication>
#include <QJsonDocument>
#include <QJsonObject>
#include <QtEndian>
#include <cerrno>
#include <csignal>
#include <spawn.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
namespace {
constexpr int limit = 4 * 1024 * 1024;

int endpoint(QLocalSocket &socket) {
    int pair[2];
    if (::socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, pair) != 0) return -1;
    if (!socket.setSocketDescriptor(pair[0])) {
        ::close(pair[0]);
        ::close(pair[1]);
        return -1;
    }
    socket.setReadBufferSize(limit + 16);
    return pair[1];
}

QByteArray packet(const QJsonObject &object) {
    QByteArray data(4, '\0');
    data += QJsonDocument(object).toJson(QJsonDocument::Compact);
    qToBigEndian<quint32>(data.size() - 4, reinterpret_cast<uchar *>(data.data()));
    return data;
}
}

WebEngineHost::WebEngineHost(QObject *parent) : QObject(parent) {
    peer = endpoint(guest);
    expiry.setSingleShot(true);
    watchdog.setSingleShot(true);
    connect(&guest, &QLocalSocket::readyRead, this, &WebEngineHost::readGuest);
    connect(&guest, &QLocalSocket::disconnected, this, &WebEngineHost::shutdown);
    connect(&engine, &QLocalSocket::readyRead, this, &WebEngineHost::readEngine);
    connect(&engine, &QLocalSocket::disconnected, this, &WebEngineHost::lost);
    connect(&expiry, &QTimer::timeout, this, &WebEngineHost::stop);
    connect(&watchdog, &QTimer::timeout, this, &WebEngineHost::reap);
    connect(qGuiApp, &QGuiApplication::applicationStateChanged, this, &WebEngineHost::focus);
    connect(qApp, &QCoreApplication::aboutToQuit, this, &WebEngineHost::shutdown);
}

WebEngineHost::~WebEngineHost() { shutdown(); closePeer(); }

void WebEngineHost::closePeer() {
    if (peer >= 0) ::close(peer);
    peer = -1;
}

bool WebEngineHost::launch() {
    const int fd = endpoint(engine);
    if (fd < 0) return false;
    // Start the same signed executable, not an external browser. Give the
    // engine its own group so a hung renderer cannot take the app down.
    posix_spawn_file_actions_t actions;
    posix_spawnattr_t attr;
    const bool haveActions = posix_spawn_file_actions_init(&actions) == 0;
    const bool haveAttr = posix_spawnattr_init(&attr) == 0;
    auto path = QFile::encodeName(QCoreApplication::applicationFilePath());
    char mode[] = "--pengudroid-web-engine";
    char *args[] = {path.data(), mode, nullptr};
    pid_t child = -1;
    const bool ok = haveActions && haveAttr &&
        posix_spawn_file_actions_adddup2(&actions, fd, STDIN_FILENO) == 0 &&
        posix_spawnattr_setpgroup(&attr, 0) == 0 &&
        posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETPGROUP) == 0 &&
        ::posix_spawn(&child, path.constData(), &actions, &attr, args, environ) == 0;
    if (haveAttr) posix_spawnattr_destroy(&attr);
    if (haveActions) posix_spawn_file_actions_destroy(&actions);
    ::close(fd);
    if (!ok) { engine.abort(); return false; }
    pid = child;
    qInfo("aurora-webview: engine started pid=%d", int(pid));
    focus();
    return true;
}

void WebEngineHost::focus() {
    if (pid > 0 && !stopping)
        engine.write(packet({{"op", "hostActive"}, {"value", qGuiApp->applicationState() == Qt::ApplicationActive}}));
}

void WebEngineHost::idle() {
    if (!pages.isEmpty() || pid <= 0 || stopping) expiry.stop();
    else if (!expiry.isActive()) expiry.start(cookies.isEmpty() ? 500 : 3000);
}

void WebEngineHost::readGuest() {
    commands += guest.readAll();
    while (!closing && commands.size() >= 4) {
        const quint32 size = qFromBigEndian<quint32>(reinterpret_cast<const uchar *>(commands.constData()));
        if (!size || size > limit) { guest.abort(); return; }
        if (commands.size() < int(size) + 4) return;
        const auto data = commands.left(4 + size);
        commands.remove(0, data.size());
        const auto msg = QJsonDocument::fromJson(data.mid(4)).object();
        const auto op = msg.value("op").toString();
        const int id = msg.value("id").toInt(-1);
        if (id == 0 && (op == "cookies" || op == "hasCookies" || op == "clearCookies")) {
            if (cookies.size() >= 16) continue;
            cookies.insert(msg.value("request").toInt());
            expiry.stop();
        } else if (id > 0 && op == "create") {
            if (pages.contains(id)) continue;
            if (pages.size() >= 4) {
                guest.write(packet({{"id",id},{"op","error"},{"value","Aurora WebView limit reached"}}));
                continue;
            }
            pages.insert(id);
        } else if (!pages.contains(id) || op == "hostActive") continue;
        else if (op == "destroy") pages.remove(id);
        if (op == "create" || op == "destroy")
            qInfo("aurora-webview: %s id=%d live=%d", qPrintable(op), id, pages.size());
        if (stopping) {
            if (deferred.size() + data.size() > 2 * limit) { guest.abort(); return; }
            deferred += data;
        } else {
            if (pid < 0 && !launch()) { lost(); return; }
            if (engine.bytesToWrite() > 2 * limit || engine.write(data) != data.size()) { lost(); return; }
        }
        idle();
    }
}

void WebEngineHost::readEngine() {
    // Never splice a partial frame from a dying engine into the next session.
    responses += engine.readAll();
    while (!stopping && !closing && responses.size() >= 4) {
        const qint32 n = qFromBigEndian<qint32>(reinterpret_cast<const uchar *>(responses.constData()));
        if (!n || n < -limit || n > limit) { lost(); return; }
        const int bytes = n < 0 ? 16 - n : 4 + n;
        if (responses.size() < bytes) return;
        if (n > 0 && !cookies.isEmpty()) {
            const auto msg = QJsonDocument::fromJson(responses.mid(4,n)).object();
            if (msg.value("op") == "cookie" && cookies.remove(msg.value("request").toInt())) {
                expiry.stop();
                idle();
            }
        }
        if (guest.bytesToWrite() > 2 * limit || guest.write(responses.constData(), bytes) != bytes) {
            guest.abort(); return;
        }
        responses.remove(0, bytes);
    }
}

void WebEngineHost::lost() {
    if (stopping || closing) return;
    for (int id : pages)
        guest.write(packet({{"op","engineLost"},{"id",id}}));
    pages.clear();
    stop();
}

void WebEngineHost::stop() {
    expiry.stop();
    cookies.clear();
    if (pid <= 0 || stopping) return;
    stopping = true;
    responses.clear();
    engine.abort(); // EOF requests normal CEF shutdown, including its helpers.
    watchdog.start(1200);
    QTimer::singleShot(40, this, [this, child=pid] {
        if (stopping && pid == child) reap();
    });
}

void WebEngineHost::reap() {
    if (pid <= 0 || !stopping) return;
    int status = 0;
    pid_t done;
    do { done = ::waitpid(pid, &status, WNOHANG); } while (done < 0 && errno == EINTR);
    if (!done) {
        if (!closing && watchdog.isActive()) {
            QTimer::singleShot(50, this, [this, child=pid] { if (pid == child) reap(); });
            return;
        }
        // Only our unreaped child, and only its private process group.
        if (::getpgid(pid) == pid) ::kill(-pid, SIGKILL);
        else ::kill(pid, SIGKILL);
        do { done = ::waitpid(pid, &status, 0); } while (done < 0 && errno == EINTR);
    }
    qInfo("aurora-webview: engine stopped pid=%d status=%d", int(pid), done > 0 ? status : -1);
    pid = -1;
    stopping = false;
    watchdog.stop();
    if (!closing && !deferred.isEmpty()) {
        const QByteArray queued = deferred;
        deferred.clear();
        if (!launch() || engine.write(queued) != queued.size()) { lost(); return; }
        idle();
    }
}

void WebEngineHost::shutdown() {
    if (closing) return;
    closing = true;
    stop();
    reap();
}
