// SPDX-License-Identifier: Apache-2.0
#pragma once

#include <QByteArray>
#include <QPointer>
#include <QProcess>
#include <QStringList>
#include <QWindow>

// RuntimeManager may activate the host before the guest process has started.
// Keep callbacks in memory only, and never put them in the command line.
class HostOpenUri final : public QObject {
public:
    HostOpenUri(const QString &dataDir, QWindow *window);
    ~HostOpenUri() override;
    void attach(QProcess *guest);

private:
    void activate();
    void flush();
    void receive(const QString &uri);
    QPointer<QWindow> m_window;
    QPointer<QProcess> m_guest;
    QStringList m_targets;
    QByteArray m_pending;
    bool m_registered = false;
};
