#include "auroracalls.h"
#include "hostlink.h"

#include <QDataStream>
#include <QDBusConnection>
#include <QDBusConnectionInterface>
#include <QDBusMessage>
#include <QDBusPendingCallWatcher>
#include <QDBusPendingReply>
#include <QDBusServiceWatcher>
#include <QDBusMetaType>
#include <QDebug>
#include <QTimer>

namespace {
const QString voicecall = QStringLiteral("org.nemomobile.voicecall");
const QString servicePath = QStringLiteral("/ru/auroraos/call/service");
const QString managerPath = QStringLiteral("/io/github/denizomer10/pengudroid/calls");
const QString callInterface = QStringLiteral("ru.auroraos.Call.Call1");
enum Status : uint { Disconnected = 1, Dialing, Ringing, Rejecting, Accepting, Active, Held };
enum Action : quint8 { Answer = 1, End, Hold, Resume };
}

AuroraCall::AuroraCall(AuroraCalls *manager, qint32 pid, quint32 id, bool incoming, const QString &path)
    : QObject(manager), m_manager(manager), m_pid(pid), m_id(id), m_incoming(incoming), m_path(path)
{
}

QString AuroraCall::localName() const { return m_manager->label(); }

QVariantMap AuroraCall::properties() const
{
    return {{QStringLiteral("Status"), status()}, {QStringLiteral("Incoming"), incoming()},
            {QStringLiteral("Holdable"), holdable()}, {QStringLiteral("RemoteName"), remoteName()},
            {QStringLiteral("LocalName"), localName()}};
}

void AuroraCall::update(uint status, bool holdable, const QString &name)
{
    QVariantMap changed;
    if (m_holdable != holdable) {
        m_holdable = holdable;
        changed.insert(QStringLiteral("Holdable"), holdable);
    }
    if (m_name != name) {
        m_name = name;
        changed.insert(QStringLiteral("RemoteName"), name);
    }
    const bool statusChanged = m_status != status;
    m_status = status;
    if (statusChanged)
        changed.insert(QStringLiteral("Status"), status);
    if (!changed.isEmpty()) {
        auto message = QDBusMessage::createSignal(m_path, QStringLiteral("org.freedesktop.DBus.Properties"),
                                                  QStringLiteral("PropertiesChanged"));
        message << callInterface << changed << QStringList();
        QDBusConnection::sessionBus().send(message);
    }
    if (statusChanged)
        emit StatusChanged(status);
}

bool AuroraCall::fromVoicecall() const
{
    return calledFromDBus() && m_manager->isVoicecall(message().service());
}

void AuroraCall::Accept()
{
    if (fromVoicecall() && m_incoming && m_status == Ringing && m_manager->action(m_pid, m_id, Answer))
        update(Accepting, m_holdable, m_name);
}

void AuroraCall::Reject(uint /*reason*/)
{
    if (fromVoicecall() && m_status != Disconnected && m_status != Rejecting
            && m_manager->action(m_pid, m_id, End))
        update(Rejecting, m_holdable, m_name);
}

void AuroraCall::SetHold(bool hold)
{
    if (fromVoicecall() && m_holdable && (hold ? m_status == Active : m_status == Held))
        m_manager->action(m_pid, m_id, hold ? Hold : Resume);
}

AuroraCalls::AuroraCalls(HostLink *link, const QString &label) : m_link(link), m_label(label)
{
}

AuroraCalls::~AuroraCalls()
{
    if (m_exported)
        QDBusConnection::sessionBus().unregisterObject(managerPath, QDBusConnection::UnregisterTree);
}

void AuroraCalls::start()
{
    if (m_exported)
        return;
    qDBusRegisterMetaType<CallInterfaces>();
    qDBusRegisterMetaType<CallObjects>();
    auto bus = QDBusConnection::sessionBus();
    m_exported = bus.registerObject(managerPath, this,
            QDBusConnection::ExportScriptableSlots | QDBusConnection::ExportScriptableSignals);
    if (!m_exported) {
        qWarning("Aurora Call API: could not export call manager");
        return;
    }
    connect(m_link, &HostLink::telecomUpdateReceived, this, &AuroraCalls::receive);
    connect(m_link, &HostLink::linkBroken, this, [this] {
        for (const QString &path : m_calls.keys())
            remove(path);
    });
    auto *watcher = new QDBusServiceWatcher(voicecall, bus, QDBusServiceWatcher::WatchForOwnerChange, this);
    connect(watcher, &QDBusServiceWatcher::serviceOwnerChanged, this,
            [this](const QString &, const QString &, const QString &owner) { registerManager(owner); });
    if (auto *interface = bus.interface())
        registerManager(interface->serviceOwner(voicecall).value());
}

void AuroraCalls::registerManager(const QString &owner)
{
    m_owner = owner;
    m_registered = false;
    m_link->sendTelecomReady(false);
    if (owner.isEmpty())
        return;
    // Use the well-known destination permitted by Sailjail. Validate incoming
    // controls against the unique owner before forwarding them to Android.
    auto message = QDBusMessage::createMethodCall(voicecall, servicePath,
                   QStringLiteral("ru.auroraos.Call.Service1"), QStringLiteral("RegisterCallManager"));
    message << QVariant::fromValue(QDBusObjectPath(managerPath));
    auto *pending = new QDBusPendingCallWatcher(QDBusConnection::sessionBus().asyncCall(message, 1500), this);
    connect(pending, &QDBusPendingCallWatcher::finished, this, [this, owner](QDBusPendingCallWatcher *done) {
        const QDBusPendingReply<> reply = *done;
        done->deleteLater();
        if (owner != m_owner)
            return;
        if (reply.isError()) {
            qWarning("Aurora Call API unavailable (%s)", qPrintable(reply.error().name()));
            return;
        }
        m_registered = true;
        m_link->sendTelecomReady(true);
        qInfo("Aurora Call API registered");
    });
}

CallObjects AuroraCalls::GetManagedObjects()
{
    if (!calledFromDBus() || !isVoicecall(message().service()))
        return {};
    CallObjects objects;
    for (auto it = m_calls.cbegin(); it != m_calls.cend(); ++it) {
        if (it.value()->status() != Disconnected)
            objects.insert(QDBusObjectPath(it.key()), {{callInterface, it.value()->properties()}});
    }
    return objects;
}

bool AuroraCalls::action(qint32 pid, quint32 id, quint8 value)
{
    return m_registered && m_link->sendTelecomAction(pid, id, value);
}

void AuroraCalls::receive(const QByteArray &packet)
{
    QDataStream stream(packet);
    stream.setByteOrder(QDataStream::LittleEndian);
    qint32 pid = 0;
    quint32 id = 0, length = 0;
    quint8 status = 0, incoming = 0, holdable = 0;
    stream >> pid >> id >> status >> incoming >> holdable >> length;
    if (stream.status() != QDataStream::Ok || pid <= 0 || !id || status < Disconnected || status > Held
            || incoming > 1 || holdable > 1 || length > 512 || (status == Ringing && !incoming))
        return;
    QByteArray bytes(int(length), '\0');
    if (!bytes.isEmpty() && stream.readRawData(bytes.data(), bytes.size()) != bytes.size())
        return;
    const QString name = QString::fromUtf8(bytes);
    if (!stream.atEnd() || name.contains(QChar(0)) || name.toUtf8() != bytes)
        return;
    const QString path = managerPath + QStringLiteral("/p%1/c%2").arg(pid).arg(id);
    auto *call = m_calls.value(path);
    if (status == Disconnected) {
        if (call) {
            call->update(status, call->holdable(), call->remoteName());
            QTimer::singleShot(200, this, [this, path] { remove(path); });
        }
        return;
    }
    if (call) {
        if (call->status() != Disconnected && call->incoming() == bool(incoming))
            call->update(status, holdable, name.isEmpty() ? m_label : name);
        return;
    }
    if (!m_registered || m_calls.size() >= 16)
        return;
    call = new AuroraCall(this, pid, id, incoming, path);
    call->update(status, holdable, name.isEmpty() ? m_label : name);
    if (!QDBusConnection::sessionBus().registerObject(path, call, QDBusConnection::ExportScriptableSlots
            | QDBusConnection::ExportScriptableSignals | QDBusConnection::ExportScriptableProperties)) {
        delete call;
        return;
    }
    m_calls.insert(path, call);
    emit InterfacesAdded(QDBusObjectPath(path), {{callInterface, call->properties()}});
}

void AuroraCalls::remove(const QString &path)
{
    if (auto *call = m_calls.take(path)) {
        emit InterfacesRemoved(QDBusObjectPath(path), {callInterface});
        QDBusConnection::sessionBus().unregisterObject(path);
        call->deleteLater();
    }
}
