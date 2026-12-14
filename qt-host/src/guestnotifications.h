/* Local Android notifications, displayed by Aurora's Lipstick service. */
#ifndef QTHOST_GUESTNOTIFICATIONS_H
#define QTHOST_GUESTNOTIFICATIONS_H

#include <QByteArray>
#include <QMap>
#include <QObject>
#include <QQueue>
#include <QString>

class GuestNotifications : public QObject
{
    Q_OBJECT
public:
    GuestNotifications(const QString &appName, const QString &icon, QObject *parent = nullptr);
    void receive(const QByteArray &packet);

private slots:
    void closed(quint32 id, quint32 reason);

private:
    struct Update {
        quint8 operation = 0;
        QByteArray owner;
        QByteArray key;
        QString title;
        QString body;
        quint8 visibility = 0;
        bool silent = false;
    };

    void drain();
    void closeNotification(quint32 id);

    const QString m_appName;
    const QString m_icon;
    QMap<QByteArray, quint32> m_active;
    QQueue<Update> m_pending;
    bool m_publishing = false;
};

#endif
