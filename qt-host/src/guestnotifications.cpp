/* Local Android notifications, displayed by Aurora's Lipstick service. */
#include "guestnotifications.h"

#include <QDataStream>
#include <QDBusConnection>
#include <QDBusMessage>
#include <QDBusPendingCallWatcher>
#include <QDBusPendingReply>
#include <QDebug>
#include <QVariantMap>

namespace {
const QString service = QStringLiteral("org.freedesktop.Notifications");
const QString path = QStringLiteral("/org/freedesktop/Notifications");
constexpr int maxActive = 64;
constexpr int maxPending = 128;
constexpr quint8 post = 0, cancel = 1, cancelAll = 2;
constexpr quint8 publicVisibility = 1, secretVisibility = 2;

bool readText(QDataStream &stream, quint32 limit, QString *out)
{
    quint32 length = 0;
    stream >> length;
    if (stream.status() != QDataStream::Ok || length > limit)
        return false;
    QByteArray bytes(int(length), '\0');
    if (length && stream.readRawData(bytes.data(), bytes.size()) != bytes.size())
        return false;
    *out = QString::fromUtf8(bytes);
    return out->toUtf8() == bytes && !out->contains(QChar(0));
}
}

GuestNotifications::GuestNotifications(const QString &appName, const QString &icon, QObject *parent)
    : QObject(parent), m_appName(appName), m_icon(icon)
{
    QDBusConnection::sessionBus().connect(service, path, service, QStringLiteral("NotificationClosed"),
                                          this, SLOT(closed(quint32,quint32)));
}

void GuestNotifications::receive(const QByteArray &packet)
{
    if (m_pending.size() >= maxPending) {
        qWarning("Guest notification queue is full");
        return;
    }
    Update update;
    QDataStream stream(packet);
    stream.setByteOrder(QDataStream::LittleEndian);
    qint32 pid = 0;
    stream >> pid >> update.operation;
    if (pid <= 0 || update.operation > cancelAll)
        return;
    update.owner = packet.left(4);
    if (update.operation != cancelAll) {
        qint32 id;
        quint8 hasTag = 0;
        QString tag;
        stream >> id >> hasTag;
        if (hasTag > 1 || (hasTag && !readText(stream, 1024, &tag)))
            return;
        // Binary key includes the verified PID, Android id, and optional tag.
        // The operation byte is not part of the key.
        update.key = update.owner + packet.mid(5, int(stream.device()->pos()) - 5);
    }
    if (update.operation == post) {
        if (!readText(stream, 512, &update.title) || !readText(stream, 4096, &update.body))
            return;
        quint8 silent = 0;
        stream >> update.visibility >> silent;
        if (update.visibility > secretVisibility || silent > 1)
            return;
        update.silent = silent != 0;
    }
    if (stream.status() != QDataStream::Ok || !stream.atEnd())
        return;
    m_pending.enqueue(update);
    drain();
}

void GuestNotifications::drain()
{
    // Serialize updates until Notify returns the id needed by the next
    // replace/cancel. The D-Bus service never blocks the GUI thread.
    while (!m_publishing && !m_pending.isEmpty()) {
        const Update update = m_pending.dequeue();
        if (update.operation == cancelAll) {
            for (auto it = m_active.begin(); it != m_active.end();) {
                if (it.key().startsWith(update.owner)) {
                    closeNotification(it.value());
                    it = m_active.erase(it);
                } else {
                    ++it;
                }
            }
            continue;
        }
        if (update.operation == cancel) {
            closeNotification(m_active.take(update.key));
            continue;
        }
        const quint32 replaces = m_active.value(update.key);
        if (!replaces && m_active.size() >= maxActive) {
            qWarning("Guest notification limit reached");
            continue;
        }

        QVariantMap hints;
        hints.insert(QStringLiteral("suppress-sound"), update.silent);
        const QString generic = tr("New notification");
        const bool secret = update.visibility == secretVisibility;
        const QString title = secret || update.title.isEmpty() ? generic : update.title;
        // Lipstick does not advertise body-markup. Pass plain text, never
        // guest-supplied icons, app identity or D-Bus actions.
        const QString body = secret ? QString() : update.body;
        if (update.visibility == publicVisibility) {
            hints.insert(QStringLiteral("x-nemo-visibility"), QStringLiteral("public"));
            hints.insert(QStringLiteral("x-nemo-preview-summary"), title);
            hints.insert(QStringLiteral("x-nemo-preview-body"), body);
        } else if (!secret) {
            // Aurora's preview presenter checks device lock and visibility.
            // Keep this a normal private banner, not a public or wake-display one.
            hints.insert(QStringLiteral("x-nemo-visibility"), QStringLiteral("private"));
            hints.insert(QStringLiteral("x-nemo-display-on"), false);
            // A summary-only banner needs no action. The Aurora shell logs
            // both preview fields when a two-field pop-up has no action.
            const QString sender = update.title.simplified();
            const QString excerpt = body.simplified();
            const QString preview = sender.isEmpty()
                ? (excerpt.isEmpty() ? generic : excerpt)
                : (excerpt.isEmpty() ? sender : tr("%1: %2").arg(sender, excerpt));
            hints.insert(QStringLiteral("x-nemo-preview-summary"), preview);
            // An absent preview body falls back to the full event body.
            hints.insert(QStringLiteral("x-nemo-preview-body"), QStringLiteral(""));
        }

        QDBusMessage msg = QDBusMessage::createMethodCall(service, path, service, QStringLiteral("Notify"));
        msg << m_appName << replaces << m_icon << title << body << QStringList() << hints << -1;
        const auto call = QDBusConnection::sessionBus().asyncCall(msg, 1500);
        auto *watcher = new QDBusPendingCallWatcher(call, this);
        m_publishing = true;
        connect(watcher, &QDBusPendingCallWatcher::finished, this, [this, key = update.key](QDBusPendingCallWatcher *done) {
            const QDBusPendingReply<quint32> reply = *done;
            if (reply.isError()) {
                qWarning("Aurora could not publish guest notification (%s)", qPrintable(reply.error().name()));
            } else if (reply.value()) {
                m_active.insert(key, reply.value());
            }
            done->deleteLater();
            m_publishing = false;
            drain();
        });
    }
}

void GuestNotifications::closeNotification(quint32 id)
{
    if (!id)
        return;
    QDBusMessage msg = QDBusMessage::createMethodCall(service, path, service, QStringLiteral("CloseNotification"));
    msg << id;
    QDBusConnection::sessionBus().call(msg, QDBus::NoBlock);
}

void GuestNotifications::closed(quint32 id, quint32 /*reason*/)
{
    for (auto it = m_active.begin(); it != m_active.end(); ++it) {
        if (it.value() == id) {
            m_active.erase(it);
            break;
        }
    }
}
