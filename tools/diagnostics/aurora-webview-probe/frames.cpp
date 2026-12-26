#include "frames.h"
#include <QGuiApplication>
#include <QOffscreenSurface>
#include <QOpenGLContext>
#include <QOpenGLFunctions>
#include <QQuickItem>
#include <QQuickWindow>
#include <QSGTextureProvider>
#include <QSGTexture>
#include <QSocketNotifier>
#include <algorithm>
#include <cerrno>
#include <spawn.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

namespace {
constexpr int side = 256;

// Private socketpair between instances of the same signed executable.
// Pass the native handle with SCM_RIGHTS, never process-local GL names.
bool exchangeBuffer(int socket, GuestFrame &frame, bool sending) {
    struct Buffer {
        quint32 stride, nfds, nints;
        qint32 ints[1024];
    } b = {};
    alignas(cmsghdr) char control[CMSG_SPACE(64 * sizeof(int))] = {};
    iovec part = {&b, sizeof(b)};
    msghdr msg = {};
    msg.msg_iov = &part;
    msg.msg_iovlen = 1;
    msg.msg_control = control;
    msg.msg_controllen = sizeof(control);
    if (sending) {
        b.stride = frame.stride;
        b.nfds = frame.fds.size();
        b.nints = frame.ints.size();
        if (!b.nfds || b.nfds > 64 || b.nints > 1024) return false;
        std::copy(frame.ints.cbegin(), frame.ints.cend(), b.ints);
        msg.msg_controllen = CMSG_SPACE(b.nfds * sizeof(int));
        auto *c = CMSG_FIRSTHDR(&msg);
        c->cmsg_level = SOL_SOCKET;
        c->cmsg_type = SCM_RIGHTS;
        c->cmsg_len = CMSG_LEN(b.nfds * sizeof(int));
        std::copy(frame.fds.cbegin(), frame.fds.cend(), reinterpret_cast<int *>(CMSG_DATA(c)));
        return sendmsg(socket, &msg, MSG_NOSIGNAL) == sizeof(b);
    }
    if (recvmsg(socket, &msg, MSG_CMSG_CLOEXEC) != sizeof(b) ||
        (msg.msg_flags & (MSG_CTRUNC | MSG_TRUNC)) ||
        !b.nfds || b.nfds > 64 || b.nints > 1024 || b.stride < side) return false;
    auto *c = CMSG_FIRSTHDR(&msg);
    if (!c || c->cmsg_level != SOL_SOCKET || c->cmsg_type != SCM_RIGHTS ||
        c->cmsg_len != CMSG_LEN(b.nfds * sizeof(int))) return false;
    frame.stride = b.stride;
    auto *fds = reinterpret_cast<int *>(CMSG_DATA(c));
    for (unsigned i = 0; i < b.nfds; ++i) frame.fds << fds[i];
    for (unsigned i = 0; i < b.nints; ++i) frame.ints << b.ints[i];
    return true;
}

bool notify(const QByteArray &message) {
    return send(STDIN_FILENO, message.constData(), message.size(), MSG_NOSIGNAL) == message.size();
}

// The parent copies the WebView's Qt texture on the GPU. Only the receiver
// reads a pixel, after importing the buffer into its independent GL context.
QString transfer(unsigned source, unsigned destination = 0) {
    auto *gl = QOpenGLContext::currentContext()->functions();
    GLint saved = 0, binding = 0;
    gl->glGetIntegerv(GL_FRAMEBUFFER_BINDING, &saved);
    gl->glGetIntegerv(GL_TEXTURE_BINDING_2D, &binding);
    GLuint fbo = 0;
    gl->glGenFramebuffers(1, &fbo);
    gl->glBindFramebuffer(GL_FRAMEBUFFER, fbo);
    gl->glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, source, 0);
    const auto status = gl->glCheckFramebufferStatus(GL_FRAMEBUFFER);
    QString result;
    if (status != GL_FRAMEBUFFER_COMPLETE) {
        result = QString("FBO error %1").arg(status, 0, 16);
    } else if (destination) {
        gl->glBindTexture(GL_TEXTURE_2D, destination);
        gl->glCopyTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, 0, 0, side, side);
        gl->glFinish(); // diagnostic synchronization, not a production fence
        result = "copied";
    } else {
        unsigned char pixel[4] = {};
        gl->glReadPixels(side / 2, side / 2, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixel);
        result = QColor(pixel[0], pixel[1], pixel[2]).name();
    }
    const auto error = gl->glGetError();
    gl->glBindFramebuffer(GL_FRAMEBUFFER, saved);
    gl->glBindTexture(GL_TEXTURE_2D, binding);
    gl->glDeleteFramebuffers(1, &fbo);
    return error ? QString("GL error %1").arg(error, 0, 16) : result;
}
}

void Frames::startReceiver() {
    if (!allocator.allocateSelfTestBuffer(side, side)) {
        emit report(allocator.lastError());
        return;
    }
    frame.stride = allocator.selfTestStride();
    frame.width = frame.height = side;
    frame.format = 5; // HAL_PIXEL_FORMAT_BGRA_8888, same as the Qt host self-test
    frame.usage = 0x303;
    allocator.selfTestHandle(&frame.fds, &frame.ints);
    int pair[2];
    if (socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0, pair) != 0) {
        emit report("socketpair failed");
        return;
    }
    auto path = QCoreApplication::applicationFilePath().toLocal8Bit();
    char option[] = "--consume-frame";
    char *args[] = {path.data(), option, nullptr};
    posix_spawn_file_actions_t actions;
    int rc = posix_spawn_file_actions_init(&actions);
    if (!rc) {
        rc = posix_spawn_file_actions_adddup2(&actions, pair[1], STDIN_FILENO);
        if (!rc) rc = posix_spawn(&pid, args[0], &actions, nullptr, args, environ);
        posix_spawn_file_actions_destroy(&actions);
    }
    close(pair[1]);
    channel = pair[0];
    if (rc || !exchangeBuffer(channel, frame, true)) {
        if (rc) pid = -1;
        emit report(rc ? QString("spawn failed: %1").arg(rc) : "buffer send failed");
        finish();
        return;
    }
    emit report(QString("producer pid=%1 buffer=%2x%2 fds=%3").arg(getpid()).arg(side).arg(frame.fds.size()));
    auto *notifier = new QSocketNotifier(channel, QSocketNotifier::Read, this);
    connect(notifier, &QSocketNotifier::activated, this, [this, notifier, samples = 0]() mutable {
        char reply[256];
        auto size = recv(channel, reply, sizeof(reply), MSG_DONTWAIT);
        if (size < 0 && (errno == EAGAIN || errno == EINTR)) return;
        if (size <= 0) {
            notifier->setEnabled(false);
            finish();
            return;
        }
        const auto line = QByteArray(reply, int(size));
        emit report(QString::fromLatin1(line));
        idle = line.startsWith("consumer ready") || line.startsWith("consumer pixel=#");
        if (line.startsWith("consumer pixel=") && ++samples == 3) {
            idle = false;
            shutdown(channel, SHUT_WR);
        }
    });
    connect(this, &Frames::copied, this, [this](const QString &result) {
        if (result != "copied") { emit report(result); idle = true; }
        else if (send(channel, "F", 1, MSG_NOSIGNAL) != 1) emit report("notification failed");
    }, Qt::QueuedConnection);
}

void Frames::watch(QQuickWindow *window, QQuickItem *source) {
    connect(window, &QQuickWindow::afterRendering, source, [this, window, source] {
        if (!requested.exchange(false)) return;
        auto *provider = source->textureProvider();
        auto *texture = provider ? provider->texture() : nullptr;
        if (!texture || texture->textureSize() != QSize(side, side)) {
            emit copied("Qt texture missing or unexpected size");
            return;
        }
        if (!target) target = allocator.importTexture(frame, 0, &imported);
        emit copied(target ? transfer(texture->textureId(), target) : allocator.lastError());
        window->resetOpenGLState();
    }, Qt::DirectConnection);
}

void Frames::request() {
    if (!idle) { emit report("consumer not ready"); return; }
    idle = false;
    requested = true;
}

void Frames::finish() {
    idle = false;
    if (channel >= 0) { close(channel); channel = -1; }
    if (pid <= 0) return;
    int status = 0;
    for (int attempt = 0; attempt < 150; ++attempt) {
        auto result = waitpid(pid, &status, WNOHANG);
        if (result == pid) {
            if (WIFEXITED(status)) emit report(QString("consumer exit=%1 status=0").arg(WEXITSTATUS(status)));
            else emit report(QString("consumer signal=%1").arg(WTERMSIG(status)));
            pid = -1;
            return;
        }
        if (result < 0 && errno != EINTR) {
            emit report(QString("waitpid error=%1").arg(errno));
            pid = -1;
            return;
        }
        usleep(10000);
    }
    kill(pid, SIGKILL);
    while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {}
    pid = -1;
    emit report("consumer timeout");
}

Frames::~Frames() {
    finish();
    if (imported) allocator.releaseImport(imported);
    allocator.releaseSelfTestBuffer();
}

int Frames::receive(int argc, char **argv) {
    QGuiApplication app(argc, argv);
    GuestFrame local;
    if (!exchangeBuffer(STDIN_FILENO, local, false)) return 71;
    local.width = local.height = side;
    local.format = 5;
    local.usage = 0x303;
    QOpenGLContext context;
    if (!context.create()) return 72;
    QOffscreenSurface surface;
    surface.setFormat(context.format());
    surface.create();
    if (!surface.isValid() || !context.makeCurrent(&surface)) return 73;
    GrallocImporter importer;
    void *handle = nullptr;
    unsigned texture = importer.importTexture(local, 0, &handle);
    if (!texture) { notify("consumer " + importer.lastError().toUtf8()); return 74; }
    notify("consumer ready pid=" + QByteArray::number(getpid()));
    char cmd;
    while (recv(STDIN_FILENO, &cmd, 1, 0) == 1 && cmd == 'F') {
        if (!notify("consumer pixel=" + transfer(texture).toUtf8())) break;
    }
    context.doneCurrent();
    importer.releaseImport(handle);
    return 0;
}
