// SPDX-License-Identifier: Apache-2.0
#pragma once

#include <QLocalSocket>
#include <QSet>
#include <QTimer>
#include <sys/types.h>

// The ART endpoint belongs to the window. Only the disposable browser process
// initializes CEF. CEF cannot be shut down and reinitialized in the same process.
class WebEngineHost final : public QObject {
public:
    explicit WebEngineHost(QObject *parent);
    ~WebEngineHost() override;
    int guestFd() const { return peer; }
    void closePeer();
private:
    bool launch();
    void stop();
    void reap();
    void shutdown();
    void readGuest();
    void readEngine();
    void focus();
    void idle();
    void lost();
    int peer = -1;
    pid_t pid = -1;
    bool stopping = false, closing = false;
    QLocalSocket guest, engine;
    QTimer expiry, watchdog;
    QSet<int> pages, cookies;
    QByteArray commands, responses, deferred;
};
