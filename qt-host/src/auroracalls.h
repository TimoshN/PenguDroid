/* Aurora Call API projection of a running Android guest's VoIP calls. */
#ifndef QTHOST_AURORACALLS_H
#define QTHOST_AURORACALLS_H

#include <QDBusContext>
#include <QDBusObjectPath>
#include <QMap>
#include <QObject>
#include <QVariantMap>

class HostLink;
class QDBusServiceWatcher;
using CallInterfaces = QMap<QString, QVariantMap>;
using CallObjects = QMap<QDBusObjectPath, CallInterfaces>;

class AuroraCalls;
class AuroraCall : public QObject, protected QDBusContext
{
    Q_OBJECT
    Q_CLASSINFO("D-Bus Interface", "ru.auroraos.Call.Call1")
    Q_PROPERTY(uint Status READ status SCRIPTABLE true)
    Q_PROPERTY(bool Incoming READ incoming SCRIPTABLE true)
    Q_PROPERTY(bool Holdable READ holdable SCRIPTABLE true)
    Q_PROPERTY(QString RemoteName READ remoteName SCRIPTABLE true)
    Q_PROPERTY(QString LocalName READ localName SCRIPTABLE true)
public:
    AuroraCall(AuroraCalls *manager, qint32 pid, quint32 id, bool incoming, const QString &path);
    uint status() const { return m_status; }
    bool incoming() const { return m_incoming; }
    bool holdable() const { return m_holdable; }
    QString remoteName() const { return m_name; }
    QString localName() const;
    QVariantMap properties() const;
    void update(uint status, bool holdable, const QString &name);

public slots:
    Q_SCRIPTABLE Q_NOREPLY void Accept();
    Q_SCRIPTABLE Q_NOREPLY void Reject(uint reason);
    Q_SCRIPTABLE Q_NOREPLY void SetHold(bool hold);

signals:
    Q_SCRIPTABLE void StatusChanged(uint status);

private:
    bool fromVoicecall() const;
    AuroraCalls *m_manager;
    const qint32 m_pid;
    const quint32 m_id;
    const bool m_incoming;
    const QString m_path;
    QString m_name;
    uint m_status = 0;
    bool m_holdable = false;
};

class AuroraCalls : public QObject, protected QDBusContext
{
    Q_OBJECT
    Q_CLASSINFO("D-Bus Interface", "org.freedesktop.DBus.ObjectManager")
public:
    AuroraCalls(HostLink *link, const QString &label);
    ~AuroraCalls() override;
    void start();
    void receive(const QByteArray &packet);
    bool isVoicecall(const QString &sender) const { return !m_owner.isEmpty() && sender == m_owner; }
    QString label() const { return m_label; }
    bool action(qint32 pid, quint32 id, quint8 value);

public slots:
    Q_SCRIPTABLE CallObjects GetManagedObjects();

signals:
    Q_SCRIPTABLE void InterfacesAdded(const QDBusObjectPath &path, const CallInterfaces &interfaces);
    Q_SCRIPTABLE void InterfacesRemoved(const QDBusObjectPath &path, const QStringList &interfaces);

private:
    void registerManager(const QString &owner);
    void remove(const QString &path);
    HostLink *m_link;
    const QString m_label;
    QString m_owner;
    bool m_registered = false;
    bool m_exported = false;
    QMap<QString, AuroraCall *> m_calls;
};

Q_DECLARE_METATYPE(CallInterfaces)
Q_DECLARE_METATYPE(CallObjects)

#endif
