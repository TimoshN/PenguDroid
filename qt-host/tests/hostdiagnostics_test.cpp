/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#include "../src/hostdiagnostics.h"

#include <QDir>
#include <QFile>
#include <QCoreApplication>
#include <QEventLoop>
#include <QStandardPaths>
#include <QTemporaryDir>
#include <QTimer>

#define VERIFY(result) do { if (!(result)) qFatal("Assertion failed: %s (%d)", #result, __LINE__); } while (false)
#define COMPARE(actual, expected) VERIFY((actual) == (expected))

namespace {
bool put(const QString &path, const QByteArray &bytes, QIODevice::OpenMode mode = QIODevice::Truncate)
{
    QFile file(path);
    return file.open(QIODevice::WriteOnly | mode) && file.write(bytes) == bytes.size();
}
}

static void readsMetadataAndAppliesStages()
{
    QTemporaryDir root;
    VERIFY(root.isValid());
    const QString installed = QDir(root.path()).filePath(QStringLiteral("1.9-3.qt"));
    VERIFY(QDir().mkpath(installed));
    VERIFY(QFile::link(installed, QDir(root.path()).filePath(QStringLiteral("current"))));
    COMPARE(HostDiagnostics::installedRpmVersion(root.path()), QStringLiteral("1.9-3.qt"));
    VERIFY(put(QDir(root.path()).filePath(QStringLiteral("pengudroid-app.json")),
        "{\"apkPackage\":\"org.example.guest\",\"apkVersion\":\"2.5 Beta\",\"apkVersionCode\":\"25\",\"rpmVersion\":\"2.5-1\",\"aotPairs\":2}"));
    HostDiagnostics host(QStringLiteral("org.example.Guest"), QStringLiteral("0.3.1"), root.path(),
                         HostDiagnostics::installedRpmVersion(root.path()));
    COMPARE(host.rpmVersion(), QStringLiteral("1.9-3.qt"));
    COMPARE(host.apkVersion(), QStringLiteral("2.5 Beta"));
    COMPARE(host.apkVersionCode(), QStringLiteral("25"));
    COMPARE(host.aotPairs(), 2);
    const QString log = QDir(root.path()).filePath(QStringLiteral("launch.log"));
    host.addLog(QStringLiteral("Guest"), log, 0, true);
    VERIFY(put(log, "pengudroid launch stage: 1/25 LOCATING RUNTIME (at 4 ms)\n"
                     "pengudroid startup step: Looking for libart.so\n"));
    QEventLoop wait;
    QTimer::singleShot(350, &wait, &QEventLoop::quit);
    wait.exec();
    COMPARE(host.stage(), 1);
    VERIFY(host.startupDetails().contains(QStringLiteral("Looking for libart.so")));
    host.updateStatus(QStringLiteral("3/25 WINDOW READY"), true); // legacy daemon's progress bit
    host.updateStatus(QStringLiteral("2/25 BROKER READY")); // log/socket can arrive out of order
    COMPARE(host.stage(), 3);
    VERIFY(host.error().isEmpty());
    host.firstFrame();
    VERIFY(host.firstFrameSeen());
    const auto frameAt = host.elapsedMs();
    VERIFY(put(log, "Segmentation fault in the guest\n", QIODevice::Append));
    host.updateStatus(QStringLiteral("ART CRASH: SIGSEGV (11)"), true);
    COMPARE(host.error(), QStringLiteral("ART CRASH: SIGSEGV (11)"));
    VERIFY(host.errorDetails().contains(QStringLiteral("Segmentation fault")));
    COMPARE(host.elapsedMs(), frameAt);

    HostDiagnostics failed(QStringLiteral("org.example.Guest"), QStringLiteral("0.3.1"), root.path(), {});
    failed.fail(QStringLiteral("Could not find APK"));
    const auto failedAt = failed.elapsedMs();
    QTimer::singleShot(20, &wait, &QEventLoop::quit);
    wait.exec();
    VERIFY(!failed.firstFrameSeen());
    COMPARE(failed.elapsedMs(), failedAt);
}

static void readsOnlyCurrentLaunchProfile()
{
    QTemporaryDir root;
    VERIFY(root.isValid());
    const QString log = QDir(root.path()).filePath(QStringLiteral("launch.log"));
    const QByteArray stale("pengudroid launch profile: abi=armeabi-v7a xint=true jit=false aot=0 heap=128m "
                           "warmup=default threshold=default codec2=off graphics=shm webview=off\n");
    const QByteArray profile("pengudroid launch profile: abi=arm64-v8a xint=false jit=true aot=4 heap=512m "
                             "warmup=512 threshold=4096 codec2=streamcamera graphics=ring webview=software\n");
    VERIFY(put(log, stale + "pengudroid launch profile: invalid\n" + profile));
    HostDiagnostics host({}, {}, root.path(), {});
    host.addLog(QStringLiteral("Guest"), log, stale.size(), true);
    host.firstFrame();
    const auto values = host.launchProfile();
    COMPARE(values.value("abi").toString(), QStringLiteral("arm64-v8a"));
    COMPARE(values.value("xint").toString(), QStringLiteral("false"));
    COMPARE(values.value("jit").toString(), QStringLiteral("true"));
    COMPARE(values.value("aot").toInt(), 4);
    COMPARE(values.value("heap").toString(), QStringLiteral("512m"));
    COMPARE(values.value("warmup").toInt(), 512);
    COMPARE(values.value("threshold").toInt(), 4096);
    COMPARE(values.value("codec2").toString(), QStringLiteral("streamcamera"));
    COMPARE(values.value("graphics").toString(), QStringLiteral("ring"));
    COMPARE(values.value("webview").toString(), QStringLiteral("software"));

    VERIFY(put(log, QByteArray(profile).replace("webview=software", "webview=aurora")));
    HostDiagnostics browser({}, {}, root.path(), {});
    browser.addLog(QStringLiteral("Guest"), log, 0, true);
    browser.firstFrame();
    COMPARE(browser.launchProfile().value("webview").toString(), QStringLiteral("aurora"));

    VERIFY(put(log, stale + QByteArray(150 * 1024, 'x') + '\n' + profile));
    HostDiagnostics burst({}, {}, root.path(), {});
    burst.addLog(QStringLiteral("Guest"), log, 0, true);
    burst.firstFrame();
    COMPARE(burst.launchProfile().value("xint").toString(), QStringLiteral("true"));
    COMPARE(burst.launchProfile().value("jit").toString(), QStringLiteral("false"));
}

static void reportsAnAbortBeforeTheProcessExits()
{
    QTemporaryDir root;
    VERIFY(root.isValid());
    const QString log = QDir(root.path()).filePath(QStringLiteral("launch.log"));
    const QByteArray stale("[pengudroid:log] FATAL abort: abort message: previous session\n");
    VERIFY(put(log, stale));
    HostDiagnostics host({}, {}, root.path(), {});
    host.addLog(QStringLiteral("Guest"), log, stale.size(), true);
    VERIFY(put(log, "pengudroid launch stage: 24/25 CREATING ACTIVITY (at 4 ms)\n"
                    "[pengudroid:log] WARN Example: abort not requested\n"
                    "[pengudroid:log] FATAL abort: abort message: Poco::", QIODevice::Append));
    QEventLoop wait;
    QTimer::singleShot(350, &wait, &QEventLoop::quit);
    wait.exec();
    COMPARE(host.stage(), 24);
    VERIFY(host.error().isEmpty());
    VERIFY(put(log, "SystemException\n", QIODevice::Append));
    QTimer::singleShot(350, &wait, &QEventLoop::quit);
    wait.exec();
    VERIFY(host.error().contains(QStringLiteral("Poco::SystemException")));
    VERIFY(host.errorDetails().contains(QStringLiteral("FATAL abort")));
    VERIFY(!host.errorDetails().contains(QStringLiteral("previous session")));
    host.firstFrame();
    VERIFY(!host.firstFrameSeen());
}

static void reportsArtExitFromTheLogAfterFirstFrame()
{
    QTemporaryDir root;
    VERIFY(root.isValid());
    const QString log = QDir(root.path()).filePath(QStringLiteral("launch.log"));
    HostDiagnostics host({}, {}, root.path(), {});
    host.addLog(QStringLiteral("Guest"), log, 0, true);
    host.firstFrame();
    VERIFY(host.firstFrameSeen());
    VERIFY(put(log, "pengudroid launch: ART exited; closing the application (status 0)\n"
                    "pengudroid launch: ART exited; closing the application (status 139)\n"));
    QEventLoop wait;
    QTimer::singleShot(1200, &wait, &QEventLoop::quit);
    wait.exec();
    VERIFY(host.error().contains(QStringLiteral("139")));
}

static void exportsOnlyCurrentSession()
{
    QTemporaryDir root;
    VERIFY(root.isValid());
    const QString documents = QDir(root.path()).filePath(QStringLiteral("Documents"));
    // Never touch the real user's Documents directory, even if a platform
    // doesn't honour XDG user-dirs settings.
    qputenv("HOME", root.path().toUtf8());
    qputenv("XDG_CONFIG_HOME", root.path().toUtf8());
    VERIFY(put(QDir(root.path()).filePath(QStringLiteral("user-dirs.dirs")), "XDG_DOCUMENTS_DIR=\"$HOME/Documents\"\n"));
    COMPARE(QStandardPaths::writableLocation(QStandardPaths::DocumentsLocation), documents);
    const QByteArray old("old session\n");
    const QString path = QDir(root.path()).filePath(QStringLiteral("ui.log"));
    VERIFY(put(path, old + "new session\n"));
    HostDiagnostics host(QStringLiteral("org.example.Guest"), QStringLiteral("0.3.1"), root.path(), {});
    host.addLog(QStringLiteral("Qt"), path, old.size());
    const QString daemon = QDir(root.path()).filePath(QStringLiteral("daemon.log"));
    host.addLog(QStringLiteral("Daemon"), daemon);
    VERIFY(put(daemon, "first daemon message\n" + QByteArray(20 * 1024, 'x') + "\nlast daemon message\n"));
    const QString preview = host.logPreview();
    VERIFY(!preview.contains(QString::fromUtf8(old)));
    VERIFY(preview.contains(QStringLiteral("[Qt]\nnew session")));
    VERIFY(preview.contains(QStringLiteral("[Daemon]\n…\nlast daemon message")));
    VERIFY(!preview.contains(QStringLiteral("first daemon message")));
    VERIFY(put(daemon, "refreshed\n", QIODevice::Append));
    VERIFY(host.logPreview().endsWith(QStringLiteral("refreshed")));
    host.saveLogs();
    if (!host.saveError().isEmpty())
        qFatal("Log export failed: %s", qPrintable(host.saveError()));
    VERIFY(host.savedPath().startsWith(documents + QStringLiteral("/PenguDroid/org.example.Guest-")));
    VERIFY(host.savedPath().endsWith(QStringLiteral(".log")));
    QFile saved(host.savedPath());
    VERIFY(saved.open(QIODevice::ReadOnly));
    const QByteArray payload = saved.readAll();
    VERIFY(payload.contains("PenguDroid 0.3.1"));
    VERIFY(payload.contains("new session"));
    VERIFY(payload.contains("first daemon message")); // export is not limited to the preview
    VERIFY(payload.contains("refreshed"));
    VERIFY(!payload.contains(old));
}

int main(int argc, char **argv)
{
    QCoreApplication app(argc, argv);
    readsMetadataAndAppliesStages();
    readsOnlyCurrentLaunchProfile();
    reportsAnAbortBeforeTheProcessExits();
    reportsArtExitFromTheLogAfterFirstFrame();
    exportsOnlyCurrentSession();
    qInfo("Metadata, startup stages, fatal error, log preview and export verified.");
    return 0;
}
