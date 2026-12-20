// SPDX-License-Identifier: Apache-2.0
#pragma once

#include <QObject>
#include <QString>

class QWindow;

// Keep one pending selection until MainPage and the worker are both ready.
// A second activation replaces the selection, never an in-flight build.
class PackageOpen final : public QObject
{
    Q_OBJECT
    Q_PROPERTY(bool pending READ pending NOTIFY pendingChanged)

public:
    explicit PackageOpen(QWindow *window);
    ~PackageOpen() override;
    bool pending() const { return m_pending; }
    void request(const QString &source);
    Q_INVOKABLE QString takePath();
    static QString localPath(const QString &source);

signals:
    void pendingChanged();

protected:
    bool eventFilter(QObject *watched, QEvent *event) override;

private:
    void activate();
    QWindow *m_window;
    QString m_source;
    bool m_pending = false;
};
