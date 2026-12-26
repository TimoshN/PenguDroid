// SPDX-License-Identifier: Apache-2.0
#pragma once

#include <QImage>
#include <QLocalSocket>
#include <QSet>
#include <memory>

class QQuickItem;
class BrowserScene;

// Runs only in the short-lived --pengudroid-web-engine helper.
class AuroraWebView final : public QObject {
    Q_OBJECT
public:
    AuroraWebView();
    ~AuroraWebView() override;
    bool start(int fd);
    Q_INVOKABLE void send(const QString &json);
    Q_INVOKABLE void capture(int id, QQuickItem *item);
    Q_INVOKABLE void forget(int id);
    Q_INVOKABLE QString call(int id, const QString &payload);
signals:
    void command(const QString &json);
private:
    void receive();
    std::unique_ptr<BrowserScene> scene;
    QLocalSocket socket;
    QByteArray pending;
    bool trace = false, active = false;
    QSet<int> busy, varied;
    QHash<int, QImage> previous;
    int serial = 0, waiting = 0;
    QString reply;
};
