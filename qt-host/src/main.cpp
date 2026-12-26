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
#include "hostdiagnostics.h"
#include "hoststorage.h"
#include "hostopenuri.h"
#include "guestnotifications.h"
#include "auroracalls.h"
#include "runtime-version.h"
#ifdef PENGUDROID_AURORA_WEBVIEW
#include "aurorawebview.h"
#include "webenginehost.h"
#include "aurorawebcontext.h"
#include <webenginecontext.h>
// Stable CEF C API. The Aurora WebView development package supplies the
// library but not the CEF headers. Entries 4..7 are the Chromium version.
extern "C" int cef_version_info(int entry);
#endif
#ifndef Q_MOC_RUN // Qt 5.6 moc cannot parse C++17 nested namespaces.
#include "../../native/camera-provider/streamcamera/bridge.h"
#endif

#include <QCryptographicHash>
#include <QDateTime>
#include <QDir>
#include <QElapsedTimer>
#include <functional>
#include <QFile>
#include <QFileInfo>
#include <QGuiApplication>
#include <QScreen>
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
#ifdef PENGUDROID_AURORA_WEBVIEW
    WebEngineHost *browser = nullptr;
#endif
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
    QString launchLog;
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
                << QStringLiteral("--backend") << QStringLiteral("art");
        } else {
            qWarning("Expected exactly one packaged APK in %s, found %d",
                     qPrintable(apps.absolutePath()), apks.size());
        }
    }
    if (options.launchGuest && !options.guestArgs.isEmpty()) {
        int insertAt = options.guestArgs.indexOf(QStringLiteral("--"));
        if (insertAt < 0)
            insertAt = options.guestArgs.size();
        int log = -1;
        for (int i = 0; i + 1 < insertAt; ++i)
            if (options.guestArgs.at(i) == QStringLiteral("--log"))
                log = i + 1;
        options.launchLog = log < 0 ? applicationName() + QStringLiteral(".launch.log") : options.guestArgs.at(log);
        if (options.launchLog.startsWith(QLatin1String("~/")))
            options.launchLog = QDir::home().filePath(options.launchLog.mid(2));
        else if (options.launchLog.startsWith(QLatin1String("$HOME/")))
            options.launchLog = QDir::home().filePath(options.launchLog.mid(6));
        else if (!options.launchLog.contains(QLatin1Char('/')))
            options.launchLog = QDir(hostCachePath()).filePath(options.launchLog);
        else
            options.launchLog = QDir::current().absoluteFilePath(options.launchLog);
        if (log < 0) {
            options.guestArgs.insert(insertAt, QStringLiteral("--log"));
            options.guestArgs.insert(insertAt + 1, options.launchLog);
        } else {
            options.guestArgs[log] = options.launchLog;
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

void stopWithHost(QProcess *process)
{
    QObject::connect(qApp, &QCoreApplication::aboutToQuit, process, [process]() {
        process->blockSignals(true);
        if (process->state() != QProcess::NotRunning) {
            process->terminate();
            if (!process->waitForFinished(750)) {
                process->kill();
                process->waitForFinished(250);
            }
        }
    });
}

using ProcessFinished = void (QProcess::*)(int, QProcess::ExitStatus);

/** Start a supervised broker with its own persistent log. */
void ensureDaemon(const Options &options, HostDiagnostics &diagnostics)
{
    if (!QFileInfo(options.binary).isFile()) {
        diagnostics.fail(QObject::tr("Не найден исполняемый файл PenguDroid: %1")
                         .arg(options.binary.isEmpty() ? QStringLiteral("runtime-bin/pengudroid") : options.binary));
        return;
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
    diagnostics.addLog(QObject::tr("Демон PenguDroid"), logPath);
    process->setProcessChannelMode(QProcess::MergedChannels);
    process->setStandardOutputFile(logPath);
    QObject::connect(process, &QProcess::errorOccurred, &diagnostics, [process, &diagnostics](QProcess::ProcessError error) {
        if (error == QProcess::FailedToStart)
            diagnostics.fail(QObject::tr("Не удалось запустить демон PenguDroid: %1").arg(process->errorString()));
    });
    QObject::connect(process, static_cast<ProcessFinished>(&QProcess::finished), &diagnostics,
                     [&diagnostics](int code, QProcess::ExitStatus status) {
        if (code != 0 || status == QProcess::CrashExit)
            diagnostics.fail(QObject::tr("Демон PenguDroid завершился с кодом %1.").arg(code));
        else
            diagnostics.fail(QObject::tr("Демон PenguDroid завершился и закрыл соединение."));
    });
    stopWithHost(process);
    process->start();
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

// Focus loss stops physical acquisition without spending the one-launch
// socket. Guest exit, link loss and host shutdown revoke it permanently.
class CameraGrant final : public QObject {
public:
    ~CameraGrant() { revoke(); if (worker.joinable()) worker.join(); }

    bridge::CameraSink sink = nullptr;

    int open() {
        auto backend = bridge::createStreamCameraBackend(sink);
        int pair[2];
        if (!backend || !foreground.valid() || socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, pair) != 0)
            return -1;
        control = fcntl(pair[0], F_DUPFD_CLOEXEC, 3);
        if (control < 0) {
            close(pair[0]);
            close(pair[1]);
            return -1;
        }
        worker = std::thread([this, fd = pair[0], camera = std::move(backend)] {
            bridge::serve(fd, *camera, &foreground);
        });
        return pair[1];
    }

    void setForeground(bool active) {
        if (control < 0 || eligible == active) return;
        if (!foreground.set(active)) {
            revoke();
            return;
        }
        eligible = active;
        qInfo("camera2-preview: foreground %s", active ? "restored" : "suspended");
    }

    void revoke() {
        if (control < 0) return;
        foreground.set(false);
        shutdown(control, SHUT_RDWR);
        close(control);
        control = -1;
        qInfo("camera2-preview: host grant revoked");
    }
private:
    int control = -1;
    bool eligible = true;
    bridge::Foreground foreground;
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

// Only this child inherits the private sockets, not the daemon or a
// concurrent browser subprocess. All descriptors stay CLOEXEC in Qt.
class RuntimeGuest final : public QProcess {
public:
    RuntimeGuest(int camera, int web) : QProcess(qApp), camera(camera), web(web) {}
protected:
    void setupChildProcess() override {
        for (int fd : {camera, web})
            if (fd >= 0 && fcntl(fd, F_SETFD, 0) < 0) _exit(126);
    }
private:
    int camera, web;
};

void monitorGuest(QProcess *process, HostDiagnostics &diagnostics, HostStorage &storage, CameraGrant *grant = nullptr)
{
    QObject::connect(process, &QProcess::errorOccurred, &diagnostics, [process, &diagnostics](QProcess::ProcessError error) {
        if (error == QProcess::FailedToStart)
            diagnostics.fail(QObject::tr("Не удалось запустить загрузчик APK: %1").arg(process->errorString()));
    });
    QObject::connect(process, static_cast<ProcessFinished>(&QProcess::finished), &diagnostics,
                     [process, &diagnostics, &storage, grant](int code, QProcess::ExitStatus status) {
        if (grant)
            grant->revoke();
        process->deleteLater();
        if (storage.resetting())
            return; // the storage helper owns shutdown after a deliberate stop
        if (status == QProcess::CrashExit || code != 0)
            diagnostics.fail(QObject::tr("Загрузчик Android завершился с кодом %1.").arg(code));
        else if (!diagnostics.firstFrameSeen())
            diagnostics.fail(QObject::tr("Android-приложение завершилось, не показав первый кадр."));
        else if (diagnostics.error().isEmpty())
            QCoreApplication::quit();
    });
    storage.watchLauncher(process);
    stopWithHost(process);
}

/** Supervise the launcher even before it opens a broker surface or launch log. */
void launchGuest(const Options &options, HostDiagnostics &diagnostics, HostStorage &storage,
                 HostOpenUri &links, CameraGrant *grant = nullptr)
{
    if (options.binary.isEmpty() || options.guestArgs.isEmpty()) {
        diagnostics.fail(QObject::tr("Не найден APK для запуска. В пакете должен быть один файл APK в каталоге apps/."));
        return;
    }
    diagnostics.note(QObject::tr("Запуск Android-загрузчика и чтение APK"));
    const QString bootstrapLog = QDir(hostCachePath()).filePath(QStringLiteral("qthost-launcher.log"));
    QDir().mkpath(hostCachePath());
    diagnostics.addLog(QObject::tr("Загрузчик до открытия журнала ART"), bootstrapLog, 0, true);
    diagnostics.addLog(QObject::tr("Приложение и ART"), options.launchLog, QFileInfo(options.launchLog).size(), true);
    QStringList arguments;
    arguments << QStringLiteral("--cli") << QStringLiteral("launch")
              << options.guestArgs;
    const QStringList command = commandLine(options.binary, arguments);
    qWarning("qthost: launching guest: %s",
             qPrintable(command.join(QLatin1Char(' '))));
    int camera = -1, web = -1;
    auto env = QProcessEnvironment::systemEnvironment();
    env.remove(QStringLiteral("PENGUDROID_AURORA_WEBVIEW_FD"));
#ifdef PENGUDROID_AURORA_WEBVIEW
    if (!options.browser || (web = options.browser->guestFd()) < 0) {
        diagnostics.fail(QObject::tr("Не удалось создать канал Aurora WebView."));
        return;
    }
    env.insert(QStringLiteral("PENGUDROID_AURORA_WEBVIEW_FD"), QString::number(web));
    QStringList version;
    for (int i = 4; i <= 7; ++i)
        version << QString::number(cef_version_info(i));
    env.insert(QStringLiteral("PENGUDROID_AURORA_CHROME_VERSION"), version.join(QLatin1Char('.')));
#endif
    if (grant && qGuiApp->applicationState() == Qt::ApplicationActive
            && !qgetenv("PENGUDROID_CAMERA2_DISCOVERY_MODES").isEmpty()) {
        camera = grant->open();
        if (camera >= 0) {
            env.insert(QStringLiteral("PENGUDROID_CAMERA2_PREVIEW_FD"), QString::number(camera));
            env.remove(QStringLiteral("PENGUDROID_CAMERA2_PHOTO"));
            env.remove(QStringLiteral("PENGUDROID_CAMERA2_VIDEO"));
            if (options.cameraPhoto)
                env.insert(QStringLiteral("PENGUDROID_CAMERA2_PHOTO"), QStringLiteral("1"));
            if (options.cameraVideo && options.microphone)
                env.insert(QStringLiteral("PENGUDROID_CAMERA2_VIDEO"), QStringLiteral("1"));
        } else qWarning("camera2-preview: preview unavailable; falling back to discovery");
    }
    auto *guest = new RuntimeGuest(camera, web);
    guest->setProcessEnvironment(env);
    guest->setProcessChannelMode(QProcess::MergedChannels);
    guest->setStandardOutputFile(bootstrapLog);
    monitorGuest(guest, diagnostics, storage, camera >= 0 ? grant : nullptr);
    links.attach(guest);
    guest->start(command.first(), command.mid(1));
    if (camera >= 0 || web >= 0) {
        const bool started = guest->waitForStarted(3000);
        if (camera >= 0) {
            close(camera);
            if (!started) grant->revoke();
            else qInfo("camera2-preview: passed foreground preview grant to runtime launcher");
        }
#ifdef PENGUDROID_AURORA_WEBVIEW
        options.browser->closePeer();
#endif
    }
}

/** Wire the link's signals into the surface item (called once both exist). */
void wireSurface(HostLink *link, AndroidSurfaceItem *surface, HostDiagnostics &diagnostics, bool supervised)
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
    QObject::connect(surface, &AndroidSurfaceItem::hasFrameChanged, &diagnostics, [surface, &diagnostics]() {
        if (surface->hasFrame())
            diagnostics.firstFrame();
    });
    QObject::connect(link, &HostLink::statusReceived, surface,
                     [surface, &diagnostics](quint32 id, bool isError, const QString &text) {
                         surface->applyStatus(id, isError, text);
                         diagnostics.updateStatus(text, isError);
                     });
    QObject::connect(link, &HostLink::surfaceClosed, surface,
                     [surface, &diagnostics, supervised](quint32 id) {
                         surface->forgetSurface(id);
                         // A supervised launch reports its exit code. Losing
                         // its last surface must not hide a fatal error page.
                         if (!supervised && !surface->hasFrame() && diagnostics.error().isEmpty())
                             QTimer::singleShot(250, &diagnostics, [surface, &diagnostics]() {
                                 if (!surface->hasFrame() && diagnostics.error().isEmpty())
                                     QCoreApplication::quit();
                             });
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
    QObject::connect(link, &HostLink::linkBroken, surface, [surface, link, &diagnostics, supervised]() {
        surface->dismissTextMenu();
        // A normal supervised exit may close the socket just before the
        // QProcess result arrives. Give the exit handler priority.
        QTimer::singleShot(supervised ? 750 : 0, &diagnostics, [link, &diagnostics]() {
            if (!link->isConnected() && diagnostics.error().isEmpty())
                diagnostics.fail(QObject::tr("Соединение Qt-хоста с демоном PenguDroid потеряно."));
        });
    });
    QObject::connect(surface, &AndroidSurfaceItem::selfTestMessage,
                     [surface](const QString &message) {
                         surface->applyStatus(1, false, message);
                     });
}

void connectHost(HostLink &link, HostDiagnostics &diagnostics, const QString &path,
                 const std::function<void()> &connected)
{
    auto *timer = new QTimer(&diagnostics);
    QElapsedTimer elapsed;
    elapsed.start();
    QObject::connect(timer, &QTimer::timeout, &diagnostics, [&, timer, elapsed, path, connected] {
        if (!diagnostics.error().isEmpty()) {
            timer->stop();
            timer->deleteLater();
        } else if (link.connectToDaemon(path, 0)) {
            timer->stop();
            timer->deleteLater();
            connected();
        } else if (elapsed.elapsed() >= 15000) {
            timer->stop();
            timer->deleteLater();
            diagnostics.fail(QObject::tr("За 15 секунд не удалось подключиться к демону PenguDroid.\nСокет: %1\nПричина: %2")
                             .arg(path, link.connectionError()));
        }
    });
    timer->start(80);
}

} // namespace

Q_DECL_EXPORT int main(int argc, char *argv[])
{
#ifdef PENGUDROID_AURORA_WEBVIEW
    const bool worker = argc == 2 && QByteArray(argv[1]) == "--pengudroid-web-engine";
    bool subprocess = false;
    for (int i = 1; i < argc; ++i)
        if (QByteArray(argv[i]).startsWith("--type=")) subprocess = true;
    if (worker || subprocess) {
        if (worker) {
            struct ucred owner{};
            socklen_t len = sizeof(owner);
            if (getsockopt(STDIN_FILENO, SOL_SOCKET, SO_PEERCRED, &owner, &len) != 0 ||
                    owner.uid != getuid() || owner.pid != getppid() ||
                    fcntl(STDIN_FILENO, F_SETFD, FD_CLOEXEC) != 0) return 1;
        }
        if (!prepareWebViewStorage(organizationName(), applicationName())) return 1;
        Aurora::WebView::WebEngineContext::StartProcess(argc, argv);
        if (!worker) return 1;
        QCoreApplication::setAttribute(Qt::AA_ShareOpenGLContexts);
        qInstallMessageHandler(logMessage);
        QGuiApplication app(argc, argv);
        app.setOrganizationName(organizationName());
        app.setApplicationName(applicationName());
        app.setQuitOnLastWindowClosed(false);
        AuroraWebView engine;
        if (!engine.start(STDIN_FILENO)) {
            qWarning("aurora-webview: offscreen engine initialization failed");
            return 1;
        }
        return app.exec();
    }
#endif
    QElapsedTimer startup;
    startup.start();
    const QString uiLog = hostCachePath() + QStringLiteral("/ui.log");
    const qint64 uiStart = QFileInfo(uiLog).size();
    qInstallMessageHandler(logMessage);
    QStringList rawArguments;
    for (int index = 1; index < argc; ++index)
        rawArguments.append(QString::fromLocal8Bit(argv[index]));
    QScopedPointer<QGuiApplication> application(
        Aurora::Application::application(argc, argv));
    application->setOrganizationName(organizationName());
    application->setApplicationName(applicationName());
    application->setApplicationDisplayName(applicationLabel());
    application->setApplicationVersion(QStringLiteral(PENGUDROID_VERSION));
    Options options = parseOptions(rawArguments, argc > 0 ? argv[0] : "");
    const QString data = QDir(packagedDataPath()).exists() ? packagedDataPath()
                         : QStringLiteral("/usr/share/") + packageName();
    HostDiagnostics diagnostics(packageName(), application->applicationVersion(), data,
                                HostDiagnostics::installedRpmVersion(QStringLiteral("/opt/app/") + packageName()));
    QStringList storageCommand;
    // Only the standard per-APK prefix is known to be private to this app.
    if (options.launchGuest && !options.binary.isEmpty() && !options.guestArgs.isEmpty()
            && !options.guestArgs.contains(QStringLiteral("--prefix"))) {
        storageCommand = commandLine(options.binary, {QStringLiteral("--cli"), QStringLiteral("__app-storage"),
                                                       options.guestArgs.first()});
    }
    HostStorage storage(storageCommand);
    diagnostics.addLog(QObject::tr("Интерфейс Qt-хоста"), uiLog, uiStart);
    diagnostics.note(QObject::tr("Подготовка интерфейса Qt-хоста"));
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
    QObject::connect(&link, &HostLink::linkBroken, &link, [&grant] { grant.revoke(); });
    QObject::connect(qApp, &QCoreApplication::aboutToQuit, &link, [&grant] { grant.revoke(); });

    CameraProbe probe;
    QScopedPointer<QQuickView> view(Aurora::Application::createView());
#ifdef PENGUDROID_AURORA_WEBVIEW
    options.browser = new WebEngineHost(view.data());
#endif
    HostOpenUri links(data, options.launchGuest && !options.selfTest ? view.data() : nullptr);
    view->rootContext()->setContextProperty(QStringLiteral("cameraProbe"), &probe);
    view->rootContext()->setContextProperty(QStringLiteral("hostLink"), &link);
    view->rootContext()->setContextProperty(QStringLiteral("hostDiagnostics"), &diagnostics);
    view->rootContext()->setContextProperty(QStringLiteral("hostStorage"), &storage);
    QObject::connect(&diagnostics, &HostDiagnostics::infoRequested, view.data(), [&view]() {
        view->raise();
        view->requestActivate();
    });
    view->rootContext()->setContextProperty(QStringLiteral("hostDisplayName"), application->applicationDisplayName());
    view->rootContext()->setContextProperty(QStringLiteral("hostOrientation"),
            desktopEntry(QStringLiteral("X-Aurora-Application/Orientation"), QStringLiteral("Portrait")));
    view->rootContext()->setContextProperty(QStringLiteral("hostIconSource"), applicationIcon());
    view->rootContext()->setContextProperty(QStringLiteral("hostVersion"), application->applicationVersion());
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
        if (options.cameraDiscovery)
            diagnostics.note(QObject::tr("Проверка доступных режимов камеры"));
        prepareCameraDiscovery(options);
        // Only the explicit preview, photo and video profiles can grant Camera2 access.
        const bool previewConfigured = options.cameraPreview
                && !qgetenv("PENGUDROID_CAMERA2_DISCOVERY_MODES").isEmpty();
        if (options.startDaemon) {
            diagnostics.note(QObject::tr("Запуск демона PenguDroid"));
            ensureDaemon(options, diagnostics);
        }
        if (diagnostics.error().isEmpty())
            diagnostics.note(QObject::tr("Ожидание соединения с демоном PenguDroid"));
        connectHost(link, diagnostics, options.socketPath,
                   [&link, &options, &view, &surface, &startup, &grant, &calls, &probe, &diagnostics, &storage, &links, previewConfigured]() {
            diagnostics.note(QObject::tr("Демон подключён; подготовка окна Android"));
            qInfo("startup qt: daemon connected at %lld ms", static_cast<long long>(startup.elapsed()));
            if (options.calls)
                calls.start();
            surface = qobject_cast<AndroidSurfaceItem *>(
                view->rootObject()->findChild<QQuickItem *>(QStringLiteral("androidSurface")));
            if (surface) {
                surface->startStartupTiming();
                if (QFile::exists(hostCachePath() + QStringLiteral("/guest-frame-profile")))
                    surface->startFrameProfile();
                wireSurface(&link, surface, diagnostics, options.launchGuest);
            } else {
                diagnostics.fail(QObject::tr("Не удалось создать поверхность Android в интерфейсе Qt-хоста."));
                return;
            }
            if (!options.launchGuest)
                return;
            // The daemon doesn't own the Qt window. Supply the actual output
            // period as a hint, not a profile override or a free-running timer.
            if (QScreen *screen = view->screen()) {
                const qreal hz = screen->refreshRate();
                if (hz >= 24 && hz <= 240) {
                    const auto period = qRound64(1.0e9 / hz);
                    qputenv("PENGUDROID_QT_FRAME_INTERVAL_NS", QByteArray::number(period));
                    qInfo("guest display: %.2f Hz, %lld ns", double(hz), period);
                }
            }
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
                launchGuest(options, diagnostics, storage, links);
                return;
            }

            const auto updateCamera = [surface, &grant]() {
                grant.setForeground(surface->isVisible()
                                    && qGuiApp->applicationState() == Qt::ApplicationActive);
            };
            QObject::connect(surface, &QQuickItem::visibleChanged, surface, updateCamera);
            QObject::connect(qGuiApp, &QGuiApplication::applicationStateChanged, surface, updateCamera);
            QObject::connect(surface, &QObject::destroyed, &grant, [&grant] { grant.revoke(); });
            const auto launch = [&options, &grant, &diagnostics, &storage, &links, surface]() {
                launchGuest(options, diagnostics, storage, links, surface->isVisible() ? &grant : nullptr);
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
