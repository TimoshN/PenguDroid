/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#include "../src/hoststorage.h"

#include <QCoreApplication>
#include <QFile>
#include <QTemporaryDir>

#define VERIFY(result) do { if (!(result)) qFatal("Assertion failed: %s (%d)", #result, __LINE__); } while (false)

static void waitForResult(HostStorage &storage)
{
    QEventLoop loop;
    QObject::connect(&storage, &HostStorage::changed, &loop, [&]() {
        if (!storage.busy())
            loop.quit();
    });
    QTimer::singleShot(3000, &loop, &QEventLoop::quit);
    if (storage.busy())
        loop.exec();
    VERIFY(!storage.busy());
}

static void waitForUsage(HostStorage &storage)
{
    QEventLoop loop;
    QObject::connect(&storage, &HostStorage::usageChanged, &loop, [&]() {
        if (!storage.measuring())
            loop.quit();
    });
    QTimer::singleShot(3000, &loop, &QEventLoop::quit);
    if (storage.measuring())
        loop.exec();
    VERIFY(!storage.measuring());
}

int main(int argc, char **argv)
{
    QCoreApplication app(argc, argv);
    QTemporaryDir root;
    VERIFY(root.isValid());
    const QString marker = root.path() + QStringLiteral("/reset");
    HostStorage storage({"/bin/sh", "-c", R"(
        case "$1" in
            info) printf 'org.example\n0123456789abcdef\n{"execution":"auto"}\n' ;;
            save-settings) test "$2" = org.example || exit 1
                           test "$3" = '{"heapMb":768}' || exit 1
                           printf '%s\n' "$3" ;;
            usage) test "$2" = org.example || exit 1
                   if test -f "$0.cache"; then echo '5368709120 6144 0'; else echo '5368709120 6144 1024'; fi ;;
            clear-cache) test "$2" = org.example && touch "$0.cache" ;;
            clear-data) test "$2" = org.example && touch "$0" ;;
            *) exit 1 ;;
        esac
    )", marker});
    QProcess guest;
    VERIFY(storage.guestMemoryBytes() < 0);
    guest.start("/bin/sh", {"-c", R"(
        trap 'kill "$child"; wait; exit' TERM
        sleep 30 & child=$!
        echo ready
        wait
    )"});
    VERIFY(guest.waitForReadyRead(3000));
    storage.watchLauncher(&guest);
    VERIFY(!storage.ready());
    VERIFY(storage.guestMemoryBytes() > 0);
    storage.refresh();
    waitForResult(storage);
    VERIFY(storage.ready() && storage.androidId() == QStringLiteral("0123456789abcdef"));
    waitForUsage(storage);
    VERIFY(storage.appBytes() == 5368709120LL && storage.dataBytes() == 6144 && storage.cacheBytes() == 1024);
    VERIFY(storage.launchSettings().value("execution") == QStringLiteral("auto"));
    VERIFY(!storage.restartRequired() && !storage.invalidSettings());
    int saves = 0;
    QObject::connect(&storage, &HostStorage::settingsSaved, [&]() { ++saves; });
    storage.saveSettings({{"heapMb", 1}});
    waitForResult(storage);
    VERIFY(storage.failed() && saves == 0 && !storage.restartRequired());
    VERIFY(storage.launchSettings().value("execution") == QStringLiteral("auto"));
    storage.saveSettings({{"heapMb", 768}});
    waitForResult(storage);
    VERIFY(!storage.failed() && storage.restartRequired() && saves == 1);
    VERIFY(storage.launchSettings().value("heapMb").toInt() == 768);
    VERIFY(guest.state() == QProcess::Running);
    storage.clearCache();
    VERIFY(storage.busy() && !storage.ready());
    storage.clearData(); // ignored while clearing cache
    waitForResult(storage);
    VERIFY(!storage.failed() && guest.state() == QProcess::Running);
    waitForUsage(storage);
    VERIFY(storage.cacheBytes() == 0 && storage.dataBytes() == 6144);
    VERIFY(!QFile::exists(marker));

    HostStorage missing({"/nonexistent/pengudroid"});
    missing.refresh();
    waitForResult(missing);
    VERIFY(missing.failed() && !missing.ready());

    storage.clearData();
    VERIFY(storage.resetting());
    VERIFY(!QFile::exists(marker));
    QTimer::singleShot(3000, &app, []() { QCoreApplication::exit(1); });
    VERIFY(app.exec() == 0);
    VERIFY(guest.state() == QProcess::NotRunning && QFile::exists(marker));
    VERIFY(storage.guestMemoryBytes() < 0);
    qInfo("App identity, disk usage, guest RSS, cache clear and supervised reset verified.");
    return 0;
}
