/*
 * PenguDroid Qt host: a Silica application that owns the visible window for
 * an Android guest and displays its frames as EGL-image textures, replacing
 * the daemon's own Wayland presentation (PENGUDROID_QT_HOST=1).
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "androidsurface.h"
#include "hostlink.h"

#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QGuiApplication>
#include <QProcess>
#include <QQuickView>
#include <QScopedPointer>
#include <QStandardPaths>
#include <QTextStream>
#include <QTimer>
#include <QUrl>
#include <QtQml>

#include <auroraapp.h>

namespace {
/** The Sailjail sandbox names the per-application data and cache
 *  directories after the running executable (~/.cache/<organization>/
 *  <name>). The same name is used for the Qt application name, so the logs
 *  and the guest data land where the platform already expects them for this
 *  package. */
QString applicationName()
{
    // Resolved before QCoreApplication exists: Qt warnings are logged during
    // startup too. /proc/self/exe is the /usr/bin/<package> path even when the
    // process was started through a loader or a wrapper.
    static const QString name = [] {
        const QFileInfo self(QFile::symLinkTarget(QStringLiteral("/proc/self/exe")));
        QString own = self.fileName();
        // The Sailjail ApplicationName is the last dot-separated section of
        // the package name (io.github.denizomer10.MaxNext -> MaxNext): the
        // whitelisted data/cache directories are named after exactly that.
        const int dot = own.lastIndexOf(QLatin1Char('.'));
        if (dot >= 0)
            own = own.mid(dot + 1);
        return own.isEmpty() || own == QStringLiteral("exe")
            ? QStringLiteral("PenguDroidQtHost") : own;
    }();
    return name;
}

QString hostCachePath()
{
    const QString cache = QString::fromLocal8Bit(qgetenv("XDG_CACHE_HOME"));
    if (!cache.isEmpty())
        return cache;
    return QDir::homePath() + QStringLiteral("/.cache/io.github.denizomer10/")
           + applicationName() + QStringLiteral("/cache");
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
    options.socketPath = runtime + QStringLiteral("/pengudroid-qt-host.sock");
    options.daemonSocketPath = runtime + QStringLiteral("/pengudroid/qt-host-daemon.sock");

    int index = 0;
    while (index < arguments.size()) {
        const QString argument = arguments.at(index);
        if (argument == QStringLiteral("--selftest")) {
            options.selfTest = true;
            options.startDaemon = false;
            options.launchGuest = false;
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
        if (QFile::exists(shareRuntime)) {
            options.binary = shareRuntime;
        } else {
            const QString sibling = QCoreApplication::applicationDirPath()
                                    + QLatin1Char('/') + ownName;
            if (QFile::exists(sibling))
                options.binary = sibling;
        }
    }
    if (options.guestArgs.isEmpty() && !options.selfTest) {
        // Keep the installed desktop Exec a bare package name. Apart from
        // being the normal Silica launcher form, this avoids Sailjail's
        // command-template matcher having to interpret a second executable
        // path as an application argument. Callers can still pass explicit
        // guest arguments after the options.
        options.guestArgs = QStringList()
            << QStringLiteral("MaxNext.apk")
            << QStringLiteral("--backend") << QStringLiteral("art")
            << QStringLiteral("--log") << applicationName() + QStringLiteral(".launch.log");
    }
    return options;
}

/** Runs a program that ships without the executable bit (the regular
 *  security profile only allows /usr/bin/<package> to be executable) through
 *  the dynamic loader, which maps it regardless of the file mode. Same
 *  approach as the packager's template binary. */
QStringList commandLine(const QString &program, const QStringList &args)
{
    if (QFileInfo(program).isExecutable())
        return QStringList() << program << args;
    QString loader = QStringLiteral("/lib/ld-linux-aarch64.so.1");
    if (!QFileInfo::exists(loader))
        loader = QStringLiteral("/lib/ld-linux-armhf.so.3");
    return QStringList() << loader << program << args;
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
        const QString loader = QStringLiteral("/lib/ld-linux-aarch64.so.1");
        if (QFile::exists(loader))
            qputenv("PENGUDROID_SPAWN_LOADER", loader.toLocal8Bit());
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

/** Launch the guest (detached) once the link is up. */
void launchGuest(const Options &options)
{
    if (options.binary.isEmpty() || options.guestArgs.isEmpty())
        return;
    QStringList arguments;
    arguments << QStringLiteral("--cli") << QStringLiteral("launch")
              << options.guestArgs;
    const QStringList command = commandLine(options.binary, arguments);
    qWarning("qthost: launching guest: %s",
             qPrintable(command.join(QLatin1Char(' '))));
    QProcess::startDetached(command.first(), command.mid(1));
}

/** Wire the link's signals into the surface item (called once both exist). */
void wireSurface(HostLink *link, AndroidSurfaceItem *surface)
{
    surface->setLink(link);
    QObject::connect(link, &HostLink::frameReceived, [link, surface]() {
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
                     [surface](quint32, const QString &, const QString &mime) {
                         surface->requestFilePick(mime);
                     });
    QObject::connect(link, &HostLink::linkBroken, surface, [surface]() {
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
    qInstallMessageHandler(logMessage);
    QStringList rawArguments;
    for (int index = 1; index < argc; ++index)
        rawArguments.append(QString::fromLocal8Bit(argv[index]));
    const Options options = parseOptions(rawArguments, argc > 0 ? argv[0] : "");

    QScopedPointer<QGuiApplication> application(
        Aurora::Application::application(argc, argv));
    application->setOrganizationName(QStringLiteral("io.github.denizomer10"));
    application->setApplicationName(applicationName());

    qmlRegisterType<AndroidSurfaceItem>("PenguDroid.QtHost", 1, 0, "AndroidSurface");

    HostLink link;
    AndroidSurfaceItem *surface = nullptr;

    QScopedPointer<QQuickView> view(Aurora::Application::createView());
    view->rootContext()->setContextProperty(QStringLiteral("hostLink"), &link);
    view->setSource(QUrl(QStringLiteral("qrc:/qml/qthost.qml")));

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
        QTimer::singleShot(0, [&link, &options, &view, &surface]() {
            if (!link.connectToDaemon(options.socketPath, 15000)) {
                qWarning("qthost: cannot connect to %s",
                         qPrintable(options.socketPath));
                return;
            }
            surface = qobject_cast<AndroidSurfaceItem *>(
                view->rootObject()->findChild<QQuickItem *>(QStringLiteral("androidSurface")));
            if (surface) {
                if (QFile::exists(hostCachePath() + QStringLiteral("/guest-frame-profile")))
                    surface->startFrameProfile();
                wireSurface(&link, surface);
            }
            if (options.launchGuest)
                launchGuest(options);
        });
    }

    view->show();
    return application->exec();
}
