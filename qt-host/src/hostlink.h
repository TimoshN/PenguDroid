/*
 * The daemon link: framed messages with SCM_RIGHTS fd passing, the Qt-side
 * twin of crates/pengudroid-daemon/src/qthost.rs.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef QTHOST_HOSTLINK_H
#define QTHOST_HOSTLINK_H

#include "qthostprotocol.h"
#include "../../native/compositor/windowcomposition.h"

#include <QObject>
#include <QString>
#include <QUrl>

class QSocketNotifier;

class HostLink : public QObject
{
    Q_OBJECT
    /** Test hook: when non-empty, a guest file request is answered with this
     *  path directly instead of opening the system picker. */
    Q_PROPERTY(QString autoPickPath READ autoPickPath CONSTANT)
    Q_PROPERTY(bool partialWakeLock READ partialWakeLock NOTIFY powerStateChanged)
    Q_PROPERTY(bool keepScreenOn READ keepScreenOn NOTIFY powerStateChanged)
    Q_PROPERTY(bool guestStatusBarHidden READ guestStatusBarHidden NOTIFY guestStatusBarHiddenChanged)
public:
    explicit HostLink(QObject *parent = nullptr);
    ~HostLink();

    QString autoPickPath() const { return m_autoPickPath; }
    bool partialWakeLock() const { return m_powerState & 1; }
    bool keepScreenOn() const { return m_powerState & 2; }
    bool guestStatusBarHidden() const { return m_statusBarSurface != 0; }

    /** Blocking (with timeout) connect used during startup. */
    bool connectToDaemon(const QString &socketPath, int timeoutMs);
    bool isConnected() const { return m_fd >= 0; }
    QString connectionError() const { return m_connectionError; }

    void sendReady();
    void sendDmabufResult(quint32 frame, int result);
    void sendTelecomReady(bool ready);
    bool sendTelecomAction(qint32 pid, quint32 id, quint8 action);
    void sendTouch(quint32 surface, int phase, quint32 slot, float x, float y);
    void sendWheel(quint32 surface, float x, float y, float horizontal, float vertical);
    void sendKey(quint32 surface, quint32 keycode, bool pressed);
    void sendText(quint32 surface, int kind, const QString &text);
    /** A key press from the host keyboard. */
    void sendKey(quint32 surface, int qtKey, const QString &text);
    void sendGeometry(quint32 surface, quint32 width, quint32 height);
    void sendImeGeometry(quint32 surface, quint32 covered, quint32 viewport);
    void sendVsync();
    void sendCloseRequest(quint32 surface);
    void sendVisibility(quint32 surface, bool visible, bool active);
    /** Report the picker's outcome; an empty path means it was cancelled. */
    void sendFilePicked(quint32 surface, const QString &path);
    bool sendTextMenuAction(quint32 surface, quint32 request, int action);

signals:
    void daemonHello(int protocolVersion);
    void statusReceived(quint32 surface, bool isError, const QString &text);
    void frameReceived();
    void surfaceClosed(quint32 surface);
    void windowScene(quint32 activity, const std::vector<WindowComposition::Plane> &planes);
    void surfaceOrder(quint32 surface, qint32 subLayer, quint32 control, quint32 windowRoot);
    void surfaceLayout(quint32 surface, quint32 parent,
                       qint32 x, qint32 y, quint32 width, quint32 height);
    /** The guest asked for a file: `mime` may be empty (any file). */
    void filePickRequested(quint32 surface, const QString &action, const QString &mime);
    /** The daemon wants the on-screen keyboard shown or hidden. */
    void imeVisibilityRequested(quint32 surface, bool visible);
    void openWebUrlRequested(const QUrl &url);
    void notificationReceived(const QByteArray &update);
    void telecomUpdateReceived(const QByteArray &update);
    void textMenuState(quint32 surface, quint32 request, int actions, quint32 toolbar);
    void powerStateChanged();
    void guestStatusBarHiddenChanged();
    void linkBroken();

private:
    void readReady();
    void setPowerState(quint8 flags);
    void setStatusBarSurface(quint32 surface);
    bool sendFrame(const QByteArray &body, const QList<int> &fds);
    void handleBody(const QByteArray &body, QList<int> *fds);
    void publishFrame(const GuestFrame &frame);
    void closeSocket();
    void handleClipboard(quint32 request, int operation, const QByteArray &text);

    /** Parsed frame awaiting pickup by the surface item. */
    GuestFrame m_pendingFrame;
    bool m_hasPendingFrame = false;

    int m_fd = -1;
    quint8 m_powerState = 0;
    quint32 m_statusBarSurface = 0;
    QByteArray m_readBuffer;
    QList<int> m_readFds;
    QSocketNotifier *m_notifier = nullptr;
    QString m_autoPickPath;
    QString m_connectionError;

public:
    /** Take the most recent undelivered frame (transfer of fd ownership). */
    bool takePendingFrame(GuestFrame *out);
};

#endif // QTHOST_HOSTLINK_H
