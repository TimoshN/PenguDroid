/*
 * PenguDroid Qt host: a Silica application that owns the visible window for
 * an Android guest and displays its frames as EGL-image textures, replacing
 * the daemon's own Wayland presentation (PENGUDROID_QT_HOST=1).
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "androidsurface.h"
#include "guestcamera.h"
#include "hostlink.h"
#include "guestnotifications.h"
#include "auroracalls.h"
#ifndef Q_MOC_RUN // Qt 5.6 moc cannot parse C++17 nested namespaces.
#include "../../native/camera-provider/streamcamera/bridge.h"
#endif

#include <QCryptographicHash>
#include <QDateTime>
#include <QDir>
#include <QElapsedTimer>
#include <QFile>
#include <QFileInfo>
#include <QGuiApplication>
#include <QMutex>
#include <QProcess>
#include <QQuickView>
#include <QScopedPointer>
#include <QSettings>
#include <QStandardPaths>
#include <QTextStream>
#include <QThread>
#include <QTimer>
#include <QUrl>
#include <QtQml>

#include <auroraapp.h>

#include <fcntl.h>
#include <sys/socket.h>
#include <unistd.h>
#include <thread>

namespace {
/** The Sailjail sandbox names the per-application data and cache
 *  directories after the running executable (~/.cache/<organization>/
 *  <name>). The same name is used for the Qt application name, so the logs
 *  and the guest data land where the platform already expects them for this
 *  package. */
QString packageName()
{
    // Also available before QCoreApplication, when early Qt messages can arrive.
    static const QString name = QFileInfo(
        QFile::symLinkTarget(QStringLiteral("/proc/self/exe"))).fileName();
    return name;
}

QString organizationName()
{
    const QString name = packageName();
    const int dot = name.lastIndexOf(QLatin1Char('.'));
    return dot > 0 ? name.left(dot) : QStringLiteral("io.github.denizomer10");
}

QString applicationName()
{
    const QString name = packageName();
    const QString app = name.section(QLatin1Char('.'), -1);
    return app.isEmpty() || app == QStringLiteral("exe") ? QStringLiteral("PenguDroidQtHost") : app;
}

QString packagedDataPath()
{
    return QStringLiteral("/opt/app/") + packageName() + QStringLiteral("/current/data");
}

QString desktopEntry(const QString &key, const QString &fallback)
{
    const QString packaged = packagedDataPath() + QStringLiteral("/qt-host.desktop");
    const QString installed = QStringLiteral("/usr/share/applications/") + packageName()
                              + QStringLiteral(".desktop");
    QSettings desktop(QFileInfo::exists(packaged) ? packaged : installed, QSettings::IniFormat);
    desktop.setIniCodec("UTF-8");
    return desktop.value(key, fallback).toString();
}

QString applicationLabel()
{
    return desktopEntry(QStringLiteral("Desktop Entry/Name"), applicationName());
}

QUrl applicationIcon()
{
    const QString packaged = packagedDataPath() + QStringLiteral("/qt-host.png");
    if (QFileInfo::exists(packaged))
        return QUrl::fromLocalFile(packaged);
    const QString path = QStringLiteral("/usr/share/icons/hicolor/172x172/apps/")
                         + packageName() + QStringLiteral(".png");
    return QFileInfo::exists(path) ? QUrl::fromLocalFile(path)
                                  : QUrl(QStringLiteral("qrc:/qml/images/pengudroid.png"));
}

QString hostCachePath()
{
    const QString cache = QString::fromLocal8Bit(qgetenv("XDG_CACHE_HOME"));
    if (!cache.isEmpty())
        return cache;
    return QDir::homePath() + QStringLiteral("/.cache/") + organizationName()
           + QLatin1Char('/') + applicationName() + QStringLiteral("/cache");
}

void logMessage(QtMsgType type, const QMessageLogContext &, const QString &message)
{
    static const char *const labels[] = { "debug", "warning", "critical", "fatal", "info" };
    const char *label = labels[type >= 0 && type <= 4 ? type : 0];
    fprintf(stderr, "qthost: %s: %s\n", label, message.toLocal8Bit().constData());
    fflush(stderr);

    // The journal is not readable on a regular development device. Keep the
    // same diagnostics in the package's whitelisted cache, including Qt
    // warnings that happen before the daemon link exists.
    // Sailjail exports XDG_CACHE_HOME as the whitelisted per-package cache
    // directory (~/.cache/<organization>/<ApplicationName>/cache); anything
    // outside it is not writable, so the log must not invent its own path.
    // Both Qt and the native camera broker can log from worker threads.
    static QMutex mutex;
    QMutexLocker lock(&mutex);
    static QFile log(hostCachePath() + QStringLiteral("/ui.log"));
    if (!log.isOpen()) {
        QDir().mkpath(QFileInfo(log).absolutePath());
        log.open(QIODevice::WriteOnly | QIODevice::Append | QIODevice::Text);
    }
    if (log.isOpen()) {
        log.write(QByteArray(label) + ": " + message.toUtf8() + '\n');
        log.flush();
    }
}

struct Options
{
    bool selfTest = false;
    bool cameraDiscovery = false;
    bool cameraPreview = false;
    bool cameraPhoto = false;
    bool cameraVideo = false;
    bool microphone = false;
    bool location = false;
    bool calls = false;
    bool mediaCodec2 = false;
    bool startDaemon = true;
    bool launchGuest = true;
    QString socketPath;
    QString daemonSocketPath;
    QString binary;      // the PenguDroid multi-call binary
    QStringList guestArgs;
};

Options parseOptions(const QStringList &arguments, const char *argv0)
{
    Options options;
    const QString runtime = QString::fromLocal8Bit(qgetenv("XDG_RUNTIME_DIR"));
    // Keep MaxNext's original endpoints for existing diagnostics. Other APK
    // packages must never connect to its daemon or replace each other's sockets.
    if (packageName() == QStringLiteral("io.github.denizomer10.MaxNext")) {
        options.socketPath = runtime + QStringLiteral("/pengudroid-qt-host.sock");
        options.daemonSocketPath = runtime + QStringLiteral("/pengudroid/qt-host-daemon.sock");
    } else {
        // Bound the path length for sockaddr_un even with a long package ID.
        const QString key = QString::fromLatin1(QCryptographicHash::hash(
            packageName().toUtf8(), QCryptographicHash::Sha256).toHex().left(16));
        options.socketPath = runtime + QStringLiteral("/pdqt-") + key + QStringLiteral(".sock");
        options.daemonSocketPath = runtime + QStringLiteral("/pengudroid/qt-") + key + QStringLiteral(".sock");
    }

    int index = 0;
    while (index < arguments.size()) {
        const QString argument = arguments.at(index);
        if (argument == QStringLiteral("--selftest")) {
            options.selfTest = true;
            options.startDaemon = false;
            options.launchGuest = false;
        } else if (argument == QStringLiteral("--camera2-discovery")) {
            options.cameraDiscovery = true;
        } else if (argument == QStringLiteral("--camera2-preview")
                   || argument == QStringLiteral("--camera2-photo")
                   || argument == QStringLiteral("--camera2-video")) {
            options.cameraDiscovery = true;
            options.cameraPreview = true;
            options.cameraVideo = argument == QStringLiteral("--camera2-video");
            options.cameraPhoto = options.cameraVideo || argument == QStringLiteral("--camera2-photo");
        } else if (argument == QStringLiteral("--calls")) {
            options.calls = true;
        } else if (argument == QStringLiteral("--microphone")) {
            options.microphone = true;
        } else if (argument == QStringLiteral("--location")) {
            options.location = true;
        } else if (argument == QStringLiteral("--media-codec2")) {
#if defined(Q_PROCESSOR_ARM_64) || defined(Q_PROCESSOR_ARM_32)
            options.mediaCodec2 = true;
#endif
        } else if (argument == QStringLiteral("--no-daemon")) {
            options.startDaemon = false;
        } else if (argument == QStringLiteral("--no-launch")) {
            options.launchGuest = false;
        } else if (argument == QStringLiteral("--socket")) {
            ++index;
            if (index < arguments.size())
                options.socketPath = arguments.at(index);
        } else if (argument == QStringLiteral("--daemon-socket")) {
            ++index;
            if (index < arguments.size())
                options.daemonSocketPath = arguments.at(index);
        } else if (argument == QStringLiteral("--pengudroid")) {
            ++index;
            if (index < arguments.size())
                options.binary = arguments.at(index);
        } else {
            options.guestArgs.append(argument);
        }
        ++index;
    }

    if (options.binary.isEmpty()) {
        options.binary = QString::fromLocal8Bit(qgetenv("PENGUDROID_BINARY"));
    }
    if (options.binary.isEmpty()) {
        // The package layout puts the multi-call binary under
        // /usr/share/<package>/runtime-bin/pengudroid: this executable is
        // /usr/bin/<package>, so the share tree is named after it.
        const QString ownName = QFileInfo(QString::fromLocal8Bit(argv0)).fileName();
        const QString shareRuntime = QStringLiteral("/usr/share/") + ownName
                                     + QStringLiteral("/runtime-bin/pengudroid");
        const QString packagedRuntime = packagedDataPath() + QStringLiteral("/runtime-bin/pengudroid");
        if (QFile::exists(packagedRuntime)) {
            options.binary = packagedRuntime;
        } else if (QFile::exists(shareRuntime)) {
            options.binary = shareRuntime;
        } else {
            const QString sibling = QCoreApplication::applicationDirPath()
                                    + QLatin1Char('/') + ownName;
            if (QFile::exists(sibling))
                options.binary = sibling;
        }
    }
    if (options.guestArgs.isEmpty() && options.launchGuest && !options.binary.isEmpty()) {
        // Keep desktop Exec as the bare Silica executable: a dedicated package
        // carries exactly one APK next to runtime-bin, not a hardcoded guest.
        const QDir runtimeBin = QFileInfo(options.binary).absoluteDir();
        QDir apps(runtimeBin.absoluteFilePath(QStringLiteral("../apps")));
        const QFileInfoList apks = apps.entryInfoList({QStringLiteral("*.apk")}, QDir::Files);
        if (apks.size() == 1) {
            options.guestArgs = QStringList()
                << apks.first().absoluteFilePath()
                << QStringLiteral("--backend") << QStringLiteral("art")
                << QStringLiteral("--log") << applicationName() + QStringLiteral(".launch.log");
        } else {
            qWarning("Expected exactly one packaged APK in %s, found %d",
                     qPrintable(apps.absolutePath()), apks.size());
        }
    }
    return options;
}

QString runtimeLoader()
{
#if defined(Q_PROCESSOR_ARM_32)
    return QStringLiteral("/lib/ld-linux-armhf.so.3");
#else
    return QStringLiteral("/lib/ld-linux-aarch64.so.1");
#endif
}

/** Runs a program that ships without the executable bit (the regular
 *  security profile only allows /usr/bin/<package> to be executable) through
 *  the dynamic loader, which maps it regardless of the file mode. Same
 *  approach as the packager's template binary. */
QStringList commandLine(const QString &program, const QStringList &args)
{
    if (QFileInfo(program).isExecutable())
        return QStringList() << program << args;
    return QStringList() << runtimeLoader() << program << args;
}

/** Start the daemon with the Qt-host mode environment. The daemon is a
 *  QProcess child of the application, running in the foreground. Its log is
 *  kept in the package's whitelisted cache directory so it survives both
 *  direct and Sailjail launches and can be pulled from the device. Keeping
 *  the child in-process also ties its lifetime to the host window instead of
 *  leaking it after a guest exit. */
bool ensureDaemon(const Options &options)
{
    if (options.binary.isEmpty()) {
        qWarning("qthost: no PenguDroid binary found; set --pengudroid PATH");
        return false;
    }
    // A dedicated control socket keeps the qt-host daemon separate from any
    // regular PenguDroid daemon already serving this user.
    qputenv("PENGUDROID_QT_HOST", "1");
    qputenv("PENGUDROID_QT_HOST_SOCK", options.socketPath.toLocal8Bit());
    // The guest launcher replaces HOME with a per-app prefix.
    qputenv("PENGUDROID_QT_PICTURES", QDir::home().filePath(QStringLiteral("Pictures")).toLocal8Bit());
    qputenv("PENGUDROID_SOCKET", options.daemonSocketPath.toLocal8Bit());
    // Everything below re-executes the multi-call binary: tell it where it
    // really lives (current_exe is the loader on this path) and how to spawn
    // itself. PENGUDROID_CLI also serves the daemon's RunApk fork.
    qputenv("PENGUDROID_SELF_EXE", options.binary.toLocal8Bit());
    qputenv("PENGUDROID_CLI", options.binary.toLocal8Bit());
    if (!QFileInfo(options.binary).isExecutable()) {
        qputenv("PENGUDROID_SPAWN_LOADER", runtimeLoader().toLocal8Bit());
    }

    QStringList arguments;
    arguments << QStringLiteral("__daemon")
              << QStringLiteral("--socket") << options.daemonSocketPath;
    const QStringList command = commandLine(options.binary, arguments);
    qWarning("qthost: starting daemon: %s",
             qPrintable(command.join(QLatin1Char(' '))));
    QProcess *process = new QProcess(qApp);
    process->setProgram(command.first());
    process->setArguments(command.mid(1));
    const QString logDir = QStandardPaths::writableLocation(QStandardPaths::CacheLocation)
                           + QStringLiteral("/cache");
    QDir().mkpath(logDir);
    const QString logPath = logDir + QStringLiteral("/pengudroid-daemon.log");
    process->setStandardOutputFile(logPath);
    process->setStandardErrorFile(logPath);
    process->start();
    return process->waitForStarted(3000);
}

/** Opt-in census of StreamCamera modes; never opens or streams a camera. */
void prepareCameraDiscovery(const Options &options)
{
    qunsetenv("PENGUDROID_CAMERA2_DISCOVERY_MODES");
    if (!options.cameraDiscovery)
        return;

    namespace bridge = pengudroid::camera::bridge;
    const auto camera = bridge::createStreamCameraBackend();
    QStringList modes;
    if (camera) {
        for (const auto &mode : camera->modes()) {
            modes.append(QStringLiteral("%1,%2,%3,%4,%5")
                         .arg(mode.facing == bridge::Facing::Front ? 1 : 0)
                         .arg(mode.width).arg(mode.height).arg(mode.fps).arg(mode.orientation));
        }
    }
    if (modes.isEmpty()) {
        qWarning("camera2-discovery: StreamCamera has no physical modes");
        return;
    }
    qputenv("PENGUDROID_CAMERA2_DISCOVERY_MODES", modes.join(QLatin1Char(';')).toLatin1());
    qInfo("camera2-discovery: found %d physical StreamCamera modes", modes.size());
}

namespace bridge = pengudroid::camera::bridge;

template<bool baseline>
void cameraStats(const bridge::Mode &mode, const bridge::CameraWindow &w, bool last)
{
    // The broker is a std::thread without a Qt event dispatcher. Qt 5.6
    // drops singleShot callbacks here. Log the snapshot directly after the
    // mailbox lock is released, never on the driver callback thread.
    const double ms = (w.endNs - w.startNs) / 1e6;
    qInfo("camera-profile phase=%s facing=%s mode=%ux%u@%u mono_ms=%lld ms=%.1f "
          "in=%u packed=%u failed=%u replaced=%u out=%u in_fps=%.2f out_fps=%.2f "
          "max_gap_ms=%.2f pack_ms=%.2f wait_ms=%.2f final=%d",
          baseline ? "baseline" : "guest", mode.facing == bridge::Facing::Front ? "front" : "rear",
          mode.width, mode.height, mode.fps, static_cast<long long>(w.endNs / 1000000), ms,
          w.callbacks, w.packed, w.failed, w.replaced, w.reads,
          ms > 0 ? 1000 * w.callbacks / ms : 0, ms > 0 ? 1000 * w.reads / ms : 0,
          w.maxGapNs / 1e6, w.packed ? w.packNs / 1e6 / w.packed : 0,
          w.reads ? w.waitNs / 1e6 / w.reads : 0, int(last));
}

// The Qt process retains the power to shut down the peer socket, even if the
// guest is stuck in a graphics call or has duplicated its end of the socket.
class CameraGrant final : public QObject {
public:
    ~CameraGrant() { revoke(); if (worker.joinable()) worker.join(); }

    bridge::CameraSink sink = nullptr;

    int open() {
        auto backend = bridge::createStreamCameraBackend(sink);
        int pair[2];
        if (!backend || socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, pair) != 0)
            return -1;
        control = fcntl(pair[0], F_DUPFD_CLOEXEC, 3);
        if (control < 0) {
            close(pair[0]);
            close(pair[1]);
            return -1;
        }
        worker = std::thread([fd = pair[0], camera = std::move(backend)] {
            bridge::serve(fd, *camera);
        });
        return pair[1];
    }

    void revoke() {
        if (control < 0) return;
        shutdown(control, SHUT_RDWR);
        close(control);
        control = -1;
        qInfo("camera2-preview: host grant revoked");
    }
private:
    int control = -1;
    std::thread worker;
};

// One-shot, opt-in measurement before starting ART. Use the same broker
// and foreground grant as a guest, draining frames without displaying or
// storing them. A cache marker alone must never open the camera.
class CameraProbe final : public QThread {
    Q_OBJECT
    Q_PROPERTY(bool offered READ offered NOTIFY changed)
    Q_PROPERTY(bool measuring READ measuring NOTIFY changed)
public:
    CameraProbe() {
        grant.sink = cameraStats<true>;
        connect(this, &QThread::finished, this, [this] {
            grant.revoke();
            busy = false;
            emit changed();
            emit proceed();
        });
        connect(qGuiApp, &QGuiApplication::applicationStateChanged, this, [this](Qt::ApplicationState state) {
            if (state != Qt::ApplicationActive) cancel();
        });
        connect(qApp, &QCoreApplication::aboutToQuit, this, &CameraProbe::cancel);
    }
    ~CameraProbe() override { cancel(); wait(); }

    void offer(AndroidSurfaceItem *item) {
        surface = item;
        connect(item, &QQuickItem::visibleChanged, this, [this] {
            if (!surface || !surface->isVisible()) cancel();
        });
        pending = true;
        emit changed();
    }

    bool offered() const { return pending; }
    bool measuring() const { return busy; }

    Q_INVOKABLE void choose(bool accepted) {
        if (!pending) return;
        pending = false;
        if (accepted && surface && surface->isVisible()
                && qGuiApp->applicationState() == Qt::ApplicationActive) {
            fd = grant.open();
            if (fd >= 0) {
                busy = true;
                emit changed();
                start();
                return;
            }
        }
        emit changed();
        emit proceed();
    }

    Q_INVOKABLE void cancel() {
        if (busy) {
            requestInterruption();
            grant.revoke();
        }
    }

signals:
    void changed();
    void proceed();

private:
    void run() override {
        using namespace std::chrono_literals;
        bridge::Client client(fd);
        const auto modes = client.list();
        if (!modes) return;
        for (const auto &mode : *modes) {
            if (mode.facing != bridge::Facing::Front) continue;
            if (isInterruptionRequested() || !client.start(mode)) return;
            const auto deadline = std::chrono::steady_clock::now() + 10s;
            int missing = 0;
            while (!isInterruptionRequested() && std::chrono::steady_clock::now() < deadline) {
                if (client.nextFrame(mode, 500ms)) missing = 0;
                else if (++missing >= 10) break;
            }
            client.stop(mode);
            return;
        }
    }

    CameraGrant grant;
    QPointer<AndroidSurfaceItem> surface;
    int fd = -1;
    bool pending = false, busy = false;
};

// Qt 5 closes its own child plumbing before exec, but our camera fd must be
// inherited only by this child, not by any concurrent host subprocess.
class CameraGuest final : public QProcess {
public:
    explicit CameraGuest(int fd) : QProcess(qApp), fd(fd) {}
protected:
    void setupChildProcess() override {
        if (fcntl(fd, F_SETFD, 0) < 0) _exit(126);
    }
private:
    int fd;
};

/** Launch the guest once the link is up. Only preview has a supervised child. */
void launchGuest(const Options &options, CameraGrant *grant = nullptr)
{
    if (options.binary.isEmpty() || options.guestArgs.isEmpty())
        return;
    QStringList arguments;
    arguments << QStringLiteral("--cli") << QStringLiteral("launch")
              << options.guestArgs;
    const QStringList command = commandLine(options.binary, arguments);
    qWarning("qthost: launching guest: %s",
             qPrintable(command.join(QLatin1Char(' '))));
    if (grant && qGuiApp->applicationState() == Qt::ApplicationActive
            && !qgetenv("PENGUDROID_CAMERA2_DISCOVERY_MODES").isEmpty()) {
        const int fd = grant->open();
        if (fd >= 0) {
            auto *guest = new CameraGuest(fd);
            auto env = QProcessEnvironment::systemEnvironment();
            env.insert(QStringLiteral("PENGUDROID_CAMERA2_PREVIEW_FD"), QString::number(fd));
            env.remove(QStringLiteral("PENGUDROID_CAMERA2_PHOTO"));
            env.remove(QStringLiteral("PENGUDROID_CAMERA2_VIDEO"));
            if (options.cameraPhoto)
                env.insert(QStringLiteral("PENGUDROID_CAMERA2_PHOTO"), QStringLiteral("1"));
            if (options.cameraVideo && options.microphone)
                env.insert(QStringLiteral("PENGUDROID_CAMERA2_VIDEO"), QStringLiteral("1"));
            guest->setProcessEnvironment(env);
            guest->setProcessChannelMode(QProcess::ForwardedChannels);
            guest->start(command.first(), command.mid(1));
            const bool started = guest->waitForStarted(3000);
            close(fd);
            if (started) {
                const auto finished = static_cast<void (QProcess::*)(int, QProcess::ExitStatus)>(
                    &QProcess::finished);
                QObject::connect(guest, finished, grant, [grant, guest](int, QProcess::ExitStatus) {
                    grant->revoke();
                    guest->deleteLater();
                });
                if (guest->state() == QProcess::NotRunning) grant->revoke();
                qInfo("camera2-preview: passed foreground preview grant to runtime launcher");
                return;
            }
            grant->revoke();
            guest->deleteLater();
        }
        qWarning("camera2-preview: preview unavailable; falling back to discovery");
    }
    QProcess::startDetached(command.first(), command.mid(1));
}

/** Wire the link's signals into the surface item (called once both exist). */
void wireSurface(HostLink *link, AndroidSurfaceItem *surface)
{
    surface->setLink(link);
    QObject::connect(qGuiApp, &QGuiApplication::applicationStateChanged, surface,
                     [surface](Qt::ApplicationState) { surface->sendWindowVisibility(surface->isVisible()); });
    QObject::connect(surface, &AndroidSurfaceItem::dmabufResult,
                     link, &HostLink::sendDmabufResult, Qt::QueuedConnection);
    QObject::connect(link, &HostLink::frameReceived, surface, [link, surface]() {
        GuestFrame frame;
        if (link->takePendingFrame(&frame))
            surface->applyFrame(frame);
    });
    QObject::connect(link, &HostLink::statusReceived, surface,
                     [surface](quint32 id, bool isError, const QString &text) {
                         surface->applyStatus(id, isError, text);
                     });
    QObject::connect(link, &HostLink::surfaceClosed, surface,
                     [surface](quint32 id) {
                         surface->forgetSurface(id);
                         // A popup (context menu) closing is NOT an app exit:
                         // the base window is still there. Quit only when the
                         // guest has no windows left at all.
                         if (!surface->hasFrame())
                             QTimer::singleShot(250, []() { qApp->quit(); });
                     });
    QObject::connect(link, &HostLink::surfaceOrder, surface, &AndroidSurfaceItem::setSurfaceOrder);
    QObject::connect(link, &HostLink::windowScene, surface, &AndroidSurfaceItem::setWindowScene);
    QObject::connect(link, &HostLink::surfaceLayout, surface,
                     [surface](quint32 id, quint32 parent, qint32 x, qint32 y,
                               quint32 w, quint32 h) {
                         surface->setSurfaceLayout(id, parent, x, y, w, h);
                     });
    // The keyboard: show/hide comes from the daemon (which in turn follows
    // the Android app's own InputMethodManager), the typed text goes back.
    QObject::connect(link, &HostLink::imeVisibilityRequested, surface,
                     [surface](quint32, bool visible) {
                         surface->setKeyboardVisible(visible);
                     });
    QObject::connect(link, &HostLink::filePickRequested, surface,
                     [surface](quint32 id, const QString &action, const QString &mime) {
                         surface->requestFilePick(id, action, mime);
                     });
    QObject::connect(link, &HostLink::textMenuState, surface, &AndroidSurfaceItem::applyTextMenuState);
    QObject::connect(link, &HostLink::linkBroken, surface, [surface]() {
        surface->dismissTextMenu();
        surface->applyStatus(0, true, QStringLiteral("DAEMON LINK LOST"));
    });
    QObject::connect(surface, &AndroidSurfaceItem::selfTestMessage,
                     [surface](const QString &message) {
                         surface->applyStatus(1, false, message);
                     });
}

} // namespace

Q_DECL_EXPORT int main(int argc, char *argv[])
{
    QElapsedTimer startup;
    startup.start();
    qInstallMessageHandler(logMessage);
    QStringList rawArguments;
    for (int index = 1; index < argc; ++index)
        rawArguments.append(QString::fromLocal8Bit(argv[index]));
    const Options options = parseOptions(rawArguments, argc > 0 ? argv[0] : "");

    QScopedPointer<QGuiApplication> application(
        Aurora::Application::application(argc, argv));
    application->setOrganizationName(organizationName());
    application->setApplicationName(applicationName());
    application->setApplicationDisplayName(applicationLabel());
    application->setApplicationVersion(QStringLiteral(PENGUDROID_VERSION));
    qInfo("startup qt: application ready at %lld ms", static_cast<long long>(startup.elapsed()));

    qmlRegisterType<AndroidSurfaceItem>("PenguDroid.QtHost", 1, 0, "AndroidSurface");
    qmlRegisterType<GuestCamera>("PenguDroid.QtHost", 1, 0, "GuestCamera");

    CameraGrant grant;
    HostLink link;
    AuroraCalls calls(&link, application->applicationDisplayName());
    const QString notificationIcon = applicationIcon().toLocalFile();
    GuestNotifications notifications(application->applicationDisplayName(),
                                     notificationIcon.isEmpty() ? packageName() : notificationIcon);
    QObject::connect(&link, &HostLink::notificationReceived, &notifications, &GuestNotifications::receive);
    AndroidSurfaceItem *surface = nullptr;
    qunsetenv("PENGUDROID_CAMERA2_PREVIEW_FD");
    qunsetenv("PENGUDROID_CAMERA2_PHOTO");
    // Only the signed launch profile which requests Aurora's Microphone
    // permission enables guest capture. Open the source on AudioRecord.start.
    qunsetenv("PENGUDROID_MICROPHONE");
    qunsetenv("PENGUDROID_MICROPHONE_SOURCE");
    // GeoClue remains subject to Sailjail's Location D-Bus policy. The
    // guest connects through that same sandbox, not an unsandboxed broker.
    qunsetenv("PENGUDROID_LOCATION");
    if (options.location && options.launchGuest && !options.selfTest)
        qputenv("PENGUDROID_LOCATION", "1");
    // Request the Qt player profile. The launcher checks the device and
    // packaged codec bridges before enabling ARMv7 StreamCamera.
    if (options.mediaCodec2 && options.launchGuest && !options.selfTest
            && !qEnvironmentVariableIsSet("PENGUDROID_CODEC2_AVC"))
        qputenv("PENGUDROID_CODEC2_AVC", "1");
    if (options.microphone && options.launchGuest && !options.selfTest) {
        qputenv("PENGUDROID_MICROPHONE", "1");
        // Aurora's Pulse default is source.null when no recording is routed.
        qputenv("PENGUDROID_MICROPHONE_SOURCE", "source.droid");
    }
    QObject::connect(qGuiApp, &QGuiApplication::applicationStateChanged, &link,
                     [&grant](Qt::ApplicationState state) {
                         if (state != Qt::ApplicationActive) grant.revoke();
                     });
    QObject::connect(&link, &HostLink::linkBroken, &link, [&grant] { grant.revoke(); });
    QObject::connect(qApp, &QCoreApplication::aboutToQuit, &link, [&grant] { grant.revoke(); });

    CameraProbe probe;
    QScopedPointer<QQuickView> view(Aurora::Application::createView());
    view->rootContext()->setContextProperty(QStringLiteral("cameraProbe"), &probe);
    view->rootContext()->setContextProperty(QStringLiteral("hostLink"), &link);
    view->rootContext()->setContextProperty(QStringLiteral("hostDisplayName"), application->applicationDisplayName());
    view->rootContext()->setContextProperty(QStringLiteral("hostOrientation"),
            desktopEntry(QStringLiteral("X-Aurora-Application/Orientation"), QStringLiteral("Portrait")));
    view->rootContext()->setContextProperty(QStringLiteral("hostIconSource"), applicationIcon());
    view->rootContext()->setContextProperty(QStringLiteral("hostVersion"), application->applicationVersion());
    if (!options.selfTest) prepareCameraDiscovery(options);
    // Only the explicit preview, photo and video profiles can grant Camera2
    // access. Regular launches do not wait for a camera decision.
    const bool previewConfigured = options.cameraPreview
            && !qgetenv("PENGUDROID_CAMERA2_DISCOVERY_MODES").isEmpty();
    view->setSource(QUrl(QStringLiteral("qrc:/qml/qthost.qml")));
    qInfo("startup qt: QML loaded at %lld ms", static_cast<long long>(startup.elapsed()));

    // The item is created by QML; the context property for the link is set
    // before the component loads, so the item picks it up at construction.
    if (options.selfTest) {
        QTimer::singleShot(0, [&view, &surface]() {
            surface = qobject_cast<AndroidSurfaceItem *>(
                view->rootObject()->findChild<QQuickItem *>(QStringLiteral("androidSurface")));
            if (surface)
                surface->startSelfTest();
        });
    } else {
        if (options.startDaemon)
            ensureDaemon(options);
        QTimer::singleShot(0, [&link, &options, &view, &surface, &startup, &grant, &calls, &probe, previewConfigured]() {
            if (!link.connectToDaemon(options.socketPath, 15000)) {
                qWarning("qthost: cannot connect to %s",
                         qPrintable(options.socketPath));
                return;
            }
            qInfo("startup qt: daemon connected at %lld ms", static_cast<long long>(startup.elapsed()));
            if (options.calls)
                calls.start();
            surface = qobject_cast<AndroidSurfaceItem *>(
                view->rootObject()->findChild<QQuickItem *>(QStringLiteral("androidSurface")));
            if (surface) {
                surface->startStartupTiming();
                if (QFile::exists(hostCachePath() + QStringLiteral("/guest-frame-profile")))
                    surface->startFrameProfile();
                wireSurface(&link, surface);
            }
            if (!options.launchGuest)
                return;
            // Pass the theme height even when the bar starts hidden: the
            // launcher also needs it when the user turns the bar back on.
            const int top = surface ? view->rootObject()->property("guestStatusHeight").toInt() : 0;
            if (top > 0)
                qputenv("PENGUDROID_QT_STATUSBAR_HEIGHT", QByteArray::number(top));
            // Silica rotates the page, not the physical wl_output. The actual
            // Android item also excludes any space reserved by the window.
            if (surface && view->rootObject()->property("tabletDisplay").toBool()) {
                const int width = qRound(surface->width());
                const int height = qRound(surface->height());
                if (width > 0 && height > 0) {
                    qInfo("tablet guest viewport %dx%d, status bar %d", width, height, top);
                    qputenv("PENGUDROID_QT_TABLET_SIZE",
                            QByteArray::number(width) + 'x' + QByteArray::number(height));
                    if (view->rootObject()->property("rotatingGuest").toBool())
                        qputenv("PENGUDROID_QT_ROTATE", "1");
                }
            }
            if (!previewConfigured || !surface) {
                launchGuest(options);
                return;
            }

            QObject::connect(surface, &QQuickItem::visibleChanged, &link, [surface, &grant] {
                if (!surface->isVisible()) grant.revoke();
            });
            const auto launch = [&options, &grant, surface]() {
                launchGuest(options, surface->isVisible() ? &grant : nullptr);
            };
            if (QFile::remove(hostCachePath() + QStringLiteral("/camera-profile-once"))) {
                grant.sink = cameraStats<false>;
                QObject::connect(&probe, &CameraProbe::proceed, &link, launch);
                probe.offer(surface);
                return;
            }
            if (qGuiApp->applicationState() == Qt::ApplicationActive) {
                launch();
            } else {
                // Aurora may report activation just after the daemon connects.
                // Give explicit camera profiles one brief chance to start in
                // the foreground; launchGuest falls back to discovery otherwise.
                auto *timer = new QTimer(&link);
                timer->setSingleShot(true);
                QObject::connect(timer, &QTimer::timeout, timer, [timer, launch]() {
                    timer->blockSignals(true);
                    launch();
                    timer->deleteLater();
                });
                QObject::connect(qGuiApp, &QGuiApplication::applicationStateChanged, timer,
                                 [timer](Qt::ApplicationState state) {
                    if (state == Qt::ApplicationActive)
                        timer->start(0);
                });
                timer->start(1000);
            }
        });
    }

    view->show();
    return application->exec();
}

#include "main.moc"
