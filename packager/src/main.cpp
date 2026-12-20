/*
 * PenguDroid Packager: a Silica application that turns an Android APK into a
 * signed Aurora OS RPM carrying the PenguDroid runtime.
 *
 * The same executable doubles as the `--tool` worker; the GUI runs it as a
 * child process so the heavy packaging work cannot stall or crash the UI.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "packageopen.h"
#include "packager.h"
#include "packagerbackend.h"
#include "tool.h"

#include <QByteArray>
#include <QDateTime>
#include <QFile>
#include <QGuiApplication>
#include <QTextStream>
#include <QQmlContext>
#include <QQuickView>
#include <QScopedPointer>
#include <QString>
#include <QDir>
#include <QUrl>

#include <auroraapp.h>

namespace {

// Qt and QML diagnostics of the application are only visible in the journal,
// which is unreadable without developer mode; keep a copy next to the
// packager's working files.
void logMessage(QtMsgType type, const QMessageLogContext &, const QString &message)
{
    static QFile log(Packager::defaultWorkDir() + QStringLiteral("/ui.log"));
    static bool tried = false;
    if (!log.isOpen()) {
        if (tried)
            return;
        tried = true;
        QDir().mkpath(Packager::defaultWorkDir());
        if (log.open(QIODevice::WriteOnly | QIODevice::Append | QIODevice::Text))
            log.write("\n=== " + QDateTime::currentDateTime().toString(Qt::ISODate).toUtf8() + " ===\n");
    }
    if (!log.isOpen())
        return;
    static const char *const labels[] = {"debug", "warning", "critical", "fatal", "info"};
    const int index = type >= 0 && type <= 4 ? type : 0;
    log.write(QByteArray(labels[index]) + ": " + message.toUtf8() + '\n');
    log.flush();
}

} // namespace

Q_DECL_EXPORT int main(int argc, char *argv[])
{
    if (argc > 1 && QByteArray(argv[1]) == QByteArrayLiteral("--tool"))
        return Tool::run(argc - 1, argv + 1);

    qInstallMessageHandler(logMessage);
    qWarning("PenguDroid Packager UI %s started, work dir %s", Packager::kVersion,
             qPrintable(Packager::defaultWorkDir()));

    QScopedPointer<QGuiApplication> application(Aurora::Application::application(argc, argv));
    application->setOrganizationName(QStringLiteral("io.github.denizomer10"));
    application->setApplicationName(QStringLiteral("PenguDroidPackager"));

    PackagerBackend backend;
    QScopedPointer<QQuickView> view(Aurora::Application::createView());
    PackageOpen packageOpen(view.data());
    view->rootContext()->setContextProperty(QStringLiteral("packager"), &backend);
    view->rootContext()->setContextProperty(QStringLiteral("packageOpen"), &packageOpen);
    view->setSource(QUrl(QStringLiteral("qrc:/qml/packager.qml")));
    view->show();
    // Older launchers expand Exec's %u instead of invoking OpenURI.
    const QStringList args = application->arguments();
    if (args.size() == 2 && !args.at(1).startsWith(QLatin1Char('-'))
            && args.at(1) != QLatin1String("%u"))
        packageOpen.request(args.at(1));
    return application->exec();
}
