// SPDX-License-Identifier: Apache-2.0
// A harmless probe of the Aurora RuntimeManager worker boundary. No guest code.
#include <QCoreApplication>
#include <QDBusConnection>
#include <QDBusMessage>
#include <QDBusPendingCallWatcher>
#include <QDBusUnixFileDescriptor>
#include <QDBusVirtualObject>
#include <QDir>
#include <QFile>
#include <QJsonDocument>
#include <QJsonObject>
#include <QProcess>
#include <QProcessEnvironment>
#include <QSaveFile>
#include <QTemporaryDir>
#include <QTimer>
#include <QUuid>
#include <RuntimeManager/Error>
#include <RuntimeManager/IntentsInvoker>
#include <RuntimeManager/RuntimeDispatcher>
#include <RuntimeManager/Task>
#include <RuntimeManager/TaskMessaging>

#include <cerrno>
#include <fcntl.h>
#include <sys/socket.h>
#include <unistd.h>

namespace {
using namespace RuntimeManager;
const auto appId = QStringLiteral("io.github.denizomer10.PenguDroidIsolationProbe");
const auto companionId = QStringLiteral("io.github.denizomer10.PenguDroidIsolationCompanion");
const auto taskName = QStringLiteral("IsolationWorker");
const auto probeIntent = QStringLiteral("X-PenguDroidIsolationProbe");
const auto rpcMethod = QStringLiteral("RunBinderProbe");
const auto rpcObject = QStringLiteral("/io/github/denizomer10/PenguDroidIsolationCompanion");

QString packageData(const QString &id)
{
    return QStringLiteral("/opt/app/") + id + QStringLiteral("/current/data");
}

QString rpcLibrary(const QString &base)
{
    return base + QStringLiteral("/lib/libpengudroid_probe_rpc.so");
}

bool hasRpc(const QString &base)
{
    return QFile::exists(rpcLibrary(base));
}

QString widgetApk(const QString &base)
{
    return base + QStringLiteral("/widget-fixture/telegram.apk");
}

QString probeDirectory()
{
    return QDir::homePath() + QStringLiteral("/.local/share/io.github.denizomer10/PenguDroidIsolationProbe");
}

QString canaryPath()
{
    return probeDirectory() + QStringLiteral("/foreground-canary");
}

bool writeFile(const QString &path, const QByteArray &contents)
{
    QSaveFile file(path);
    if (!file.open(QIODevice::WriteOnly))
        return false;
    if (!file.setPermissions(QFile::ReadOwner | QFile::WriteOwner)
        || file.write(contents) != contents.size())
        return false;
    return file.commit();
}

int canaryError()
{
    const int fd = open(QFile::encodeName(canaryPath()).constData(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0)
        return errno;
    close(fd);
    return 0;
}

int socketError(int domain)
{
    const int fd = socket(domain, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0)
        return errno;
    close(fd);
    return 0;
}

QString namespaceId(const char *path)
{
    char buf[64];
    const auto len = readlink(path, buf, sizeof(buf));
    return len > 0 && len < static_cast<ssize_t>(sizeof(buf))
        ? QString::fromLatin1(buf, static_cast<int>(len)) : QString();
}

QJsonObject facts()
{
    QJsonObject result{
        {QStringLiteral("uid"), int(getuid())},
        {QStringLiteral("euid"), int(geteuid())},
        {QStringLiteral("pid"), int(getpid())},
        {QStringLiteral("pid_namespace"), namespaceId("/proc/self/ns/pid")},
        {QStringLiteral("mount_namespace"), namespaceId("/proc/self/ns/mnt")},
        {QStringLiteral("net_namespace"), namespaceId("/proc/self/ns/net")},
        {QStringLiteral("canary_open_errno"), canaryError()},
        {QStringLiteral("inet_socket_errno"), socketError(AF_INET)},
        {QStringLiteral("inet6_socket_errno"), socketError(AF_INET6)},
        {QStringLiteral("unix_socket_errno"), socketError(AF_UNIX)},
    };
    QFile status(QStringLiteral("/proc/self/status"));
    if (status.open(QIODevice::ReadOnly)) {
        while (!status.atEnd()) {
            const auto line = status.readLine();
            for (const auto *key : {"NoNewPrivs", "Seccomp", "CapEff"}) {
                const auto prefix = QByteArray(key) + ':';
                if (line.startsWith(prefix)) {
                    result.insert(QString::fromLatin1(key), QString::fromLatin1(line.mid(prefix.size()).trimmed()));
                    break;
                }
            }
        }
    }
    return result;
}

int runWorker(QCoreApplication &app, RuntimeDispatcher &dispatcher)
{
    const auto fd = dispatcher.localServerSocket();
    if (fd < 0)
        return 2;
    TaskMessaging channel(fd);
    QTimer::singleShot(10000, &app, [&app] { app.exit(3); });
    QObject::connect(&channel, &TaskMessaging::messageReceived, &app, [&app, &channel](const QJsonObject &request) {
        const auto challenge = request.value(QStringLiteral("challenge")).toString();
        if (request.value(QStringLiteral("op")).toString() != QLatin1String("probe") || challenge.size() != 38)
            return;
        auto report = facts();
        report.insert(QStringLiteral("challenge"), challenge);
        report.insert(QStringLiteral("task_id"), RuntimeDispatcher::instance()->taskId());
        if (!channel.sendMessage(report)) {
            app.exit(4);
            return;
        }
        // TaskMessaging writes asynchronously. Leave time to flush the reply.
        QTimer::singleShot(300, &app, &QCoreApplication::quit);
    });
    return app.exec();
}

bool fileDenied(int error)
{
    return error == ENOENT || error == EACCES || error == EPERM;
}

bool inetDenied(int error)
{
    return error == EACCES || error == EPERM || error == EAFNOSUPPORT || error == EOPNOTSUPP;
}

class ArtProcess final : public QProcess {
public:
    ~ArtProcess() override { closeBootstrap(); }

    bool setBootstrap(int socket)
    {
        bootstrap = fcntl(socket, F_DUPFD_CLOEXEC, 64);
        return bootstrap >= 0;
    }

    int bootstrapFd() const { return bootstrap; }
    void closeBootstrap()
    {
        if (bootstrap >= 0) {
            ::close(bootstrap);
            bootstrap = -1;
        }
    }

protected:
    void setupChildProcess() override
    {
        // Runs between fork and exec. Keep only the explicitly supplied
        // bootstrap endpoint across exec; its other copies stay CLOEXEC.
        if (bootstrap >= 0 && fcntl(bootstrap, F_SETFD, 0) < 0)
            _exit(125);
    }

private:
    int bootstrap = -1;
};

QJsonObject runArt(const QString &base, const QJsonObject &preflight,
                   int socket = -1, bool server = false, bool widget = false)
{
    const bool rpc = socket >= 0;
    // Only the test client runs under the foreground identity. The ART
    // server must satisfy the same preflight as the previous smoke test.
    if ((!rpc || server)
        && (!fileDenied(preflight.value(QStringLiteral("canary_open_errno")).toInt(-1))
            || !inetDenied(preflight.value(QStringLiteral("inet_socket_errno")).toInt(-1))
            || !inetDenied(preflight.value(QStringLiteral("inet6_socket_errno")).toInt(-1))))
        return {{QStringLiteral("error"), QStringLiteral("companion preflight did not deny files and Internet")}};
    QTemporaryDir scratch(QDir::tempPath() + QStringLiteral("/pd-art-isolation.XXXXXX"));
    if (!scratch.isValid())
        return {{QStringLiteral("error"), QStringLiteral("cannot create private scratch directory")}};

    const auto runtime = base + QStringLiteral("/runtime-bin/pengudroid");
    const auto libs = base + QStringLiteral("/lib");
    const auto loader = QStringLiteral("/lib/ld-linux-aarch64.so.1");
    QProcessEnvironment environment;
    environment.insert(QStringLiteral("HOME"), QDir::homePath());
    environment.insert(QStringLiteral("TMPDIR"), scratch.path());
    environment.insert(QStringLiteral("XDG_CACHE_HOME"), scratch.path() + QStringLiteral("/cache"));
    environment.insert(QStringLiteral("XDG_DATA_HOME"), scratch.path() + QStringLiteral("/data"));
    environment.insert(QStringLiteral("PENGUDROID_SELF_EXE"), runtime);
    environment.insert(QStringLiteral("PENGUDROID_SPAWN_LOADER"), loader);
    environment.insert(QStringLiteral("PENGUDROID_SHIM"), libs + QStringLiteral("/libpengudroid_shim.so"));
    environment.insert(QStringLiteral("PENGUDROID_ART_LIBS"), libs);
    environment.insert(QStringLiteral("PENGUDROID_SOCKET"), scratch.path() + QStringLiteral("/no-daemon.sock"));
    environment.insert(QStringLiteral("PENGUDROID_PROBE_CANARY"), canaryPath());
    environment.insert(QStringLiteral("PENGUDROID_NO_CODEC2_SERVICE"), QStringLiteral("1"));
    environment.insert(QStringLiteral("PENGUDROID_EGL_ONLY"), QStringLiteral("1"));

    ArtProcess process;
    QStringList args{runtime, QStringLiteral("--cli"), QStringLiteral("art-test"),
                     QStringLiteral("--sysroot"), base + QStringLiteral("/runtime/android17-arm64"),
                     QStringLiteral("--xmx"), QStringLiteral("96m"),
                     QStringLiteral("--vm-option"), QStringLiteral("-Xint"),
                     QStringLiteral("--classpath"), base + QStringLiteral("/art-isolation-probe.jar")};
    if (rpc) {
        if (!process.setBootstrap(socket))
            return {{QStringLiteral("error"), QStringLiteral("cannot duplicate Binder bootstrap socket")}};
        environment.insert(QStringLiteral("PENGUDROID_PROBE_RPC_FD"), QString::number(process.bootstrapFd()));
        const auto side = server ? QStringLiteral("server") : QStringLiteral("client");
        environment.insert(QStringLiteral("PENGUDROID_PROBE_RPC_ROLE"), widget ? QStringLiteral("widget-") + side : side);
        environment.insert(QStringLiteral("PENGUDROID_PROBE_RPC_LIBRARY"), rpcLibrary(base));
        if (widget && server) {
            // Do not register glibc's optional rseq area on threads created after
            // onBind: Telegram's stock seccomp denies rseq. Keep the filter intact.
            environment.insert(QStringLiteral("GLIBC_TUNABLES"), QStringLiteral("glibc.pthread.rseq=0"));
            environment.insert(QStringLiteral("PENGUDROID_PROBE_WIDGET_APK"), widgetApk(base));
            environment.insert(QStringLiteral("PENGUDROID_APK"), widgetApk(base));
            environment.insert(QStringLiteral("PENGUDROID_PROBE_WIDGET_LIBS"), base + QStringLiteral("/widget-fixture/lib"));
        }
        args << QStringLiteral("--register-natives") << QStringLiteral("libandroid_runtime.so");
    }
    args << QStringLiteral("--main") << (rpc ? QStringLiteral("BinderIsolationProbe") : QStringLiteral("ArtIsolationProbe"));
    process.setProcessEnvironment(environment);
    process.setWorkingDirectory(scratch.path());
    process.setStandardInputFile(QProcess::nullDevice());
    process.setProcessChannelMode(QProcess::MergedChannels);
    process.start(loader, args);
    if (!process.waitForStarted(2500))
        return {{QStringLiteral("error"), process.errorString()}};
    process.closeBootstrap();
    const bool finished = process.waitForFinished(25000);
    if (!finished) {
        process.kill();
        process.waitForFinished(1000);
    }
    const auto output = process.readAll();
    const auto lines = output.split('\n');
    bool markers = false;
    if (!rpc)
        markers = lines.contains(QByteArrayLiteral("ART_ISOLATION_OK"));
    else if (widget)
        markers = server ? lines.contains(QByteArrayLiteral("ART_ISOLATION_OK"))
                && lines.contains(QByteArrayLiteral("WIDGET_FILTER_READY"))
                && lines.contains(QByteArrayLiteral("WIDGET_STREAM_LOCAL_DESCRIPTOR_OK"))
                && lines.contains(QByteArrayLiteral("WIDGET_STREAM_CALLBACK_ACK"))
            : lines.contains(QByteArrayLiteral("WIDGET_STREAM_CALLBACK_RECEIVED"))
                && lines.contains(QByteArrayLiteral("WIDGET_STREAM_DESCRIPTOR=org.telegram.utils.twidget.IWidgetEngine"));
    else
        markers = server ? lines.contains(QByteArrayLiteral("ART_ISOLATION_OK"))
                && lines.contains(QByteArrayLiteral("BINDER_SERVER_RECEIVED_PIPE_AND_CALLED_BACK"))
                && lines.contains(QByteArrayLiteral("BINDER_SERVER_STOPPED"))
            : lines.contains(QByteArrayLiteral("BINDER_REPLY_CALLBACK_FD_OK"))
                && lines.contains(QByteArrayLiteral("BINDER_DEATH_OK"));
    return {{QStringLiteral("ok"), finished && process.exitStatus() == QProcess::NormalExit
                && process.exitCode() == 0 && markers},
            {QStringLiteral("exit_code"), process.exitCode()},
            {QStringLiteral("timeout"), !finished},
            {QStringLiteral("log_tail"), QString::fromUtf8(output.right(12000))}};
}

bool isController(const QDBusConnection &bus, const QString &sender)
{
    if (!sender.startsWith(QLatin1Char(':')))
        return false;
    auto query = QDBusMessage::createMethodCall(QStringLiteral("ru.omp.am"), QStringLiteral("/ru/omp/am"),
                                                QStringLiteral("ru.omp.am.Identify"), QStringLiteral("IdentifyByBusName"));
    query << sender;
    const auto reply = bus.call(query, QDBus::Block, 2500);
    if (reply.type() != QDBusMessage::ReplyMessage || reply.arguments().size() != 2
        || reply.arguments().at(1).toString().isEmpty())
        return false;
    const auto executable = reply.arguments().at(0).toString();
    const auto components = executable.split(QLatin1Char('/'));
    // The executable path, not its basename or the Linux UID, identifies
    // the signed test controller on Aurora. Both packages have the same UID.
    return executable == QStringLiteral("/usr/bin/") + appId
        || (components.size() == 7 && components.at(0).isEmpty()
            && components.at(1) == QLatin1String("opt") && components.at(2) == QLatin1String("app")
            && components.at(3) == appId && !components.at(4).isEmpty()
            && components.at(5) == QLatin1String("bin") && components.at(6) == appId);
}

bool isUnixStream(int fd)
{
    sockaddr_storage peer{};
    socklen_t len = sizeof(peer);
    if (getpeername(fd, reinterpret_cast<sockaddr *>(&peer), &len) != 0 || peer.ss_family != AF_UNIX)
        return false;
    int type = 0;
    len = sizeof(type);
    return getsockopt(fd, SOL_SOCKET, SO_TYPE, &type, &len) == 0 && type == SOCK_STREAM;
}

class BinderBootstrap final : public QDBusVirtualObject {
public:
    BinderBootstrap(const QString &base, QCoreApplication &app) : base(base), app(app) {}

    void arm(const QString &token, const QJsonObject &facts)
    {
        challenge = token;
        preflight = facts;
    }

    QString introspect(const QString &path) const override
    {
        if (path != rpcObject)
            return {};
        return QStringLiteral("<interface name=\"%1\"><method name=\"%2\">"
                              "<arg direction=\"in\" type=\"h\"/><arg direction=\"in\" type=\"s\"/>"
                              "<arg direction=\"out\" type=\"ay\"/></method></interface>").arg(companionId, rpcMethod);
    }

    bool handleMessage(const QDBusMessage &message, const QDBusConnection &bus) override
    {
        if (message.path() != rpcObject || message.interface() != companionId || message.member() != rpcMethod)
            return false;
        const auto args = message.arguments();
        if (challenge.isEmpty() || args.size() != 2 || args.at(1).toString() != challenge
            || !isController(bus, message.service())) {
            bus.send(message.createErrorReply(QDBusError::AccessDenied, QStringLiteral("unauthorized Binder probe")));
            return true;
        }
        const auto socket = args.at(0).value<QDBusUnixFileDescriptor>();
        if (!socket.isValid() || !isUnixStream(socket.fileDescriptor())) {
            bus.send(message.createErrorReply(QDBusError::InvalidArgs, QStringLiteral("expected a connected Unix stream socket")));
            return true;
        }
        const auto token = challenge;
        challenge.clear();
        auto result = runArt(base, preflight, socket.fileDescriptor(), true, QFile::exists(widgetApk(base)));
        result.insert(QStringLiteral("challenge"), token);
        result.insert(QStringLiteral("authenticated_controller"), true);
        bus.send(message.createReply(QJsonDocument(result).toJson(QJsonDocument::Compact)));
        QTimer::singleShot(300, &app, &QCoreApplication::quit);
        return true;
    }

private:
    QString base;
    QCoreApplication &app;
    QString challenge;
    QJsonObject preflight;
};

int runCompanion(QCoreApplication &app, RuntimeDispatcher &dispatcher)
{
    // The intent carries only a challenge; D-Bus passes the separate Unix
    // socket after verifying the caller through Application Management.
    bool started = false;
    const auto base = packageData(companionId);
    const bool rpc = hasRpc(base);
    BinderBootstrap bootstrap(base, app);
    auto bus = QDBusConnection::sessionBus();
    if (rpc && (!bus.registerService(companionId) || !bus.registerVirtualObject(rpcObject, &bootstrap)))
        return 2;
    dispatcher.registerIntent(probeIntent, [&](const QJsonObject &request, const RuntimeDispatcher::HandlerCb &reply) {
        const auto challenge = request.value(QStringLiteral("challenge")).toString();
        if (started || challenge.size() != 38) {
            reply({});
            return;
        }
        started = true;
        auto report = facts();
        if (rpc) {
            bootstrap.arm(challenge, report);
            report.insert(QStringLiteral("binder_ready"), true);
            report.insert(QStringLiteral("widget_ready"), QFile::exists(widgetApk(base)));
        } else if (QFile::exists(base + QStringLiteral("/art-isolation-probe.jar"))) {
            report.insert(QStringLiteral("art"), runArt(base, report));
        }
        report.insert(QStringLiteral("challenge"), challenge);
        report.insert(QStringLiteral("app_id"), companionId);
        reply(report);
        if (!rpc)
            QTimer::singleShot(300, &app, &QCoreApplication::quit);
    });
    const auto error = dispatcher.startService();
    if (error)
        return 2;
    QTimer::singleShot(35000, &app, [&app] { app.exit(3); });
    const int result = app.exec();
    if (rpc) {
        bus.unregisterObject(rpcObject);
        bus.unregisterService(companionId);
    }
    return result;
}

int runController(QCoreApplication &app)
{
    if (!QDir().mkpath(probeDirectory()))
        return 2;
    const auto output = probeDirectory() + QStringLiteral("/probe-report.json");
    QFile::remove(output);
    if (!writeFile(canaryPath(), QByteArrayLiteral("Synthetic PenguDroid isolation probe; not application data.\n")))
        return 2;
    const auto parent = facts();
    if (parent.value(QStringLiteral("canary_open_errno")).toInt(-1) != 0)
        return 2;

    Task task(taskName);
    task.withIpcSocket().withMaximumRunningTime(20);
    IntentsInvoker companion;
    const auto workerChallenge = QUuid::createUuid().toString();
    const auto companionChallenge = QUuid::createUuid().toString();
    const auto base = packageData(appId);
    const bool rpc = hasRpc(base);
    TaskMessaging *channel = nullptr;
    QJsonObject report{{QStringLiteral("schema"), 2}, {QStringLiteral("foreground"), parent}};
    bool complete = false;
    auto finish = [&] {
        if (complete || !report.contains(QStringLiteral("worker")) || !report.contains(QStringLiteral("companion"))
            || (rpc && !report.contains(QStringLiteral("binder"))))
            return;
        complete = true;
        const bool saved = writeFile(output, QJsonDocument(report).toJson());
        QFile::remove(canaryPath());
        const bool error = report.value(QStringLiteral("worker")).toObject().contains(QStringLiteral("error"))
            || report.value(QStringLiteral("companion")).toObject().contains(QStringLiteral("error"))
            || (rpc && !report.value(QStringLiteral("binder")).toObject().value(QStringLiteral("ok")).toBool());
        app.exit(saved ? (error ? 3 : 0) : 5);
    };
    auto record = [&](const QString &role, const QJsonObject &observation) {
        if (!report.contains(role))
            report.insert(role, observation);
        finish();
    };
    auto attach = [&] {
        const auto path = task.socketPath();
        if (channel || path.isEmpty() || complete || task.state() != Task::Running)
            return;
        channel = new TaskMessaging(path, &app);
        auto send = [&] {
            if (channel->state() == TaskMessaging::Connected && !complete)
                channel->sendMessage({{QStringLiteral("op"), QStringLiteral("probe")},
                                      {QStringLiteral("challenge"), workerChallenge}});
        };
        QObject::connect(channel, &TaskMessaging::stateChanged, &app, [send](TaskMessaging::State) { send(); });
        QObject::connect(channel, &TaskMessaging::messageReceived, &app, [&](QJsonObject reply) {
            if (reply.take(QStringLiteral("challenge")).toString() == workerChallenge)
                record(QStringLiteral("worker"), reply);
        });
        send();
    };
    QObject::connect(&task, &Task::stateChanged, &app, [&](Task::State) { attach(); });
    auto exerciseBinder = [&](bool widget) {
        int pair[2];
        if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, pair) != 0) {
            record(QStringLiteral("binder"), {{QStringLiteral("error"), QStringLiteral("cannot create bootstrap socketpair")}});
            return;
        }
        auto bus = QDBusConnection::sessionBus();
        QDBusPendingCallWatcher *watcher = nullptr;
        {
            QDBusUnixFileDescriptor endpoint;
            endpoint.giveFileDescriptor(pair[1]);
            auto method = QDBusMessage::createMethodCall(companionId, rpcObject, companionId, rpcMethod);
            method << QVariant::fromValue(endpoint) << companionChallenge;
            watcher = new QDBusPendingCallWatcher(bus.asyncCall(method, 32500), &app);
        }
        auto *client = new QJsonObject;
        QObject::connect(watcher, &QDBusPendingCallWatcher::finished, &app, [&, client](QDBusPendingCallWatcher *call) {
            const auto response = call->reply();
            call->deleteLater();
            QJsonObject result{{QStringLiteral("client"), *client}};
            if (response.type() == QDBusMessage::ErrorMessage) {
                result.insert(QStringLiteral("error"), response.errorName() + QStringLiteral(": ") + response.errorMessage());
            } else {
                auto server = QJsonDocument::fromJson(response.arguments().value(0).toByteArray()).object();
                const bool token = server.take(QStringLiteral("challenge")).toString() == companionChallenge;
                result.insert(QStringLiteral("server"), server);
                result.insert(QStringLiteral("ok"), token && client->value(QStringLiteral("ok")).toBool()
                              && server.value(QStringLiteral("ok")).toBool()
                              && server.value(QStringLiteral("authenticated_controller")).toBool());
            }
            record(QStringLiteral("binder"), result);
        });
        QObject::connect(watcher, &QObject::destroyed, &app, [client] { delete client; });
        *client = runArt(base, parent, pair[0], false, widget);
        close(pair[0]);
    };
    QObject::connect(&companion, &IntentsInvoker::replyReceived, &app, [&](QJsonObject reply, const Error &error) {
        const bool valid = !error && reply.take(QStringLiteral("challenge")).toString() == companionChallenge
            && reply.value(QStringLiteral("app_id")).toString() == companionId;
        if (valid)
            record(QStringLiteral("companion"), reply);
        else
            record(QStringLiteral("companion"), {{QStringLiteral("error"), error ? error.message() : QStringLiteral("unexpected probe reply")}});
        if (rpc) {
            if (valid && reply.value(QStringLiteral("binder_ready")).toBool())
                exerciseBinder(reply.value(QStringLiteral("widget_ready")).toBool());
            else
                record(QStringLiteral("binder"), {{QStringLiteral("error"), QStringLiteral("companion Binder endpoint not ready")}});
        }
    });
    QTimer::singleShot(0, &app, [&] {
        task.start([&](const Error &error) {
            if (error)
                record(QStringLiteral("worker"), {{QStringLiteral("error"), error.message()}});
            else
                attach();
        });
        companion.invoke(probeIntent, {{QStringLiteral("preferredHandler"), companionId},
                                       {QStringLiteral("onlyPreferred"), true}},
                         {{QStringLiteral("challenge"), companionChallenge}});
    });
    QTimer::singleShot(40000, &app, [&] {
        record(QStringLiteral("worker"), {{QStringLiteral("error"), QStringLiteral("worker did not answer over RuntimeManager IPC")},
                                          {QStringLiteral("task_state"), int(task.state())},
                                          {QStringLiteral("socket_available"), !task.socketPath().isEmpty()}});
        record(QStringLiteral("companion"), {{QStringLiteral("error"), QStringLiteral("companion intent did not answer")}});
        if (rpc)
            record(QStringLiteral("binder"), {{QStringLiteral("error"), QStringLiteral("Binder probe timed out")}});
    });
    return app.exec();
}
} // namespace

int main(int argc, char **argv)
{
    QCoreApplication app(argc, argv);
    auto *dispatcher = RuntimeDispatcher::instance();
    if (dispatcher->applicationId() == companionId && dispatcher->taskId().isEmpty())
        return runCompanion(app, *dispatcher);
    if (dispatcher->applicationId() == appId)
        return dispatcher->taskId() == taskName ? runWorker(app, *dispatcher) : runController(app);
    return 1;
}
