/*
 * The daemon link: framed messages with SCM_RIGHTS fd passing, the Qt-side
 * twin of crates/pengudroid-daemon/src/qthost.rs.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef QTHOST_HOSTLINK_H
#define QTHOST_HOSTLINK_H

#include "qthostprotocol.h"

#include <QObject>
#include <QString>

class QSocketNotifier;

class HostLink : public QObject
{
    Q_OBJECT
public:
    explicit HostLink(QObject *parent = nullptr);

    /** Blocking (with timeout) connect used during startup. */
    bool connectToDaemon(const QString &socketPath, int timeoutMs);
    bool isConnected() const { return m_fd >= 0; }

    void sendReady();
    void sendTouch(quint32 surface, int phase, quint32 slot, float x, float y);
    void sendKey(quint32 surface, quint32 keycode, bool pressed);
    void sendText(quint32 surface, int kind, const QString &text);
    void sendGeometry(quint32 surface, quint32 width, quint32 height);
    void sendVsync();
    void sendCloseRequest(quint32 surface);
    void sendVisibility(quint32 surface, bool visible);

signals:
    void daemonHello(int protocolVersion);
    void statusReceived(quint32 surface, bool isError, const QString &text);
    void frameReceived();
    void surfaceClosed(quint32 surface);
    void linkBroken();

private:
    void readReady();
    bool sendFrame(const QByteArray &body, const QList<int> &fds);
    void handleBody(const QByteArray &body, QList<int> *fds);

    /** Parsed frame awaiting pickup by the surface item. */
    GuestFrame m_pendingFrame;
    bool m_hasPendingFrame = false;

    int m_fd = -1;
    QByteArray m_readBuffer;
    QSocketNotifier *m_notifier = nullptr;

public:
    /** Take the most recent undelivered frame (transfer of fd ownership). */
    bool takePendingFrame(GuestFrame *out);
};

#endif // QTHOST_HOSTLINK_H
