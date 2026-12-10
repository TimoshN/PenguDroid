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
#include <QTextStream>
#include <QTimer>
#include <QUrl>
#include <QtQml>

#include <auroraapp.h>

namespace {

void logMessage(QtMsgType type, const QMessageLogContext &, const QString &message)
{
    static const char *const labels[] = { "debug", "warning", "critical", "fatal", "info" };
    fprintf(stderr, "qthost: %s: %s\n",
            labels[type >= 0 && type <= 4 ? type : 0], message.toLocal8Bit().constData());
    fflush(stderr);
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

Options parseOptions(const QStringList &arguments)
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
        const QString ownPath = QCoreApplication::applicationDirPath();
        const QString ownName = QFileInfo(QCoreApplication::applicationFilePath()).fileName();
        // "<package>.qthost" -> the multi-call binary "<package>" next to us.
        const QString sibling = ownPath + QLatin1Char('/')
                                + ownName.section(QLatin1Char('.'), 0, -2);
        if (QFile::exists(sibling)) {
            options.binary = sibling;
        } else if (QFile::exists(ownPath + QStringLiteral("/pengudroid"))) {
            options.binary = ownPath + QStringLiteral("/pengudroid");
        }
    }
    return options;
}

/** Start the daemon with the Qt-host mode environment. */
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
    qputenv("PENGUDROID_SOCKET", options.daemonSocketPath.toLocal8Bit());

    QStringList arguments;
    arguments << QStringLiteral("--cli") << QStringLiteral("daemon")
              << QStringLiteral("--socket") << options.daemonSocketPath;
    const qint64 started = QDateTime::currentMSecsSinceEpoch();
    if (QProcess::execute(options.binary, arguments) != 0) {
        // "already running" also exits non-zero; the connection probe below
        // is the real verdict.
        qWarning("qthost: pengudroid daemon command exited non-zero");
    }
    qWarning("qthost: daemon startup took %lld ms",
             QDateTime::currentMSecsSinceEpoch() - started);
    return true;
}

/** Launch the guest (detached) once the link is up. */
void launchGuest(const Options &options)
{
    if (options.binary.isEmpty() || options.guestArgs.isEmpty())
        return;
    QStringList arguments;
    arguments << QStringLiteral("--cli") << QStringLiteral("launch")
              << options.guestArgs;
    qWarning("qthost: launching guest: %s %s",
             qPrintable(options.binary), qPrintable(arguments.join(QLatin1Char(' '))));
    QProcess::startDetached(options.binary, arguments);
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
                         // The guest window is gone; closing the host window
                         // matches what Lipstick does for native apps.
                         QTimer::singleShot(250, []() { qApp->quit(); });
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
    const Options options = parseOptions(rawArguments);

    QScopedPointer<QGuiApplication> application(
        Aurora::Application::application(argc, argv));
    application->setOrganizationName(QStringLiteral("io.github.denizomer10"));
    application->setApplicationName(QStringLiteral("PenguDroidQtHost"));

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
            if (surface)
                wireSurface(&link, surface);
            if (options.launchGuest)
                launchGuest(options);
        });
    }

    view->show();
    return application->exec();
}
