/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#ifndef QTHOST_HOSTSTORAGE_H
#define QTHOST_HOSTSTORAGE_H

#include <QPointer>
#include <QProcess>
#include <QTimer>
#include <QVariantMap>

// The runtime resolves the APK and its private storage. QML never supplies a
// path or package name, and a reset must wait for the supervised guest to exit.
class HostStorage : public QObject
{
    Q_OBJECT
    Q_PROPERTY(QString androidId READ androidId NOTIFY changed)
    Q_PROPERTY(qint64 appBytes READ appBytes NOTIFY usageChanged)
    Q_PROPERTY(qint64 dataBytes READ dataBytes NOTIFY usageChanged)
    Q_PROPERTY(qint64 cacheBytes READ cacheBytes NOTIFY usageChanged)
    Q_PROPERTY(bool measuring READ measuring NOTIFY usageChanged)
    Q_PROPERTY(QVariantMap launchSettings READ launchSettings NOTIFY changed)
    Q_PROPERTY(bool invalidSettings READ invalidSettings NOTIFY changed)
    Q_PROPERTY(bool restartRequired READ restartRequired NOTIFY changed)
    Q_PROPERTY(bool ready READ ready NOTIFY changed)
    Q_PROPERTY(bool busy READ busy NOTIFY changed)
    Q_PROPERTY(QString message READ message NOTIFY changed)
    Q_PROPERTY(bool failed READ failed NOTIFY changed)
public:
    explicit HostStorage(const QStringList &command, QObject *parent = nullptr);
    ~HostStorage() override;

    QString androidId() const { return m_androidId; }
    qint64 appBytes() const { return m_appBytes; }
    qint64 dataBytes() const { return m_dataBytes; }
    qint64 cacheBytes() const { return m_cacheBytes; }
    bool measuring() const { return m_scan.state() != QProcess::NotRunning; }
    QVariantMap launchSettings() const { return m_launchSettings; }
    bool invalidSettings() const { return m_invalidSettings; }
    bool restartRequired() const { return m_restartRequired; }
    bool ready() const { return m_launchAttempted && !m_package.isEmpty() && !busy(); }
    bool busy() const { return m_action != Idle; }
    bool resetting() const { return m_action == Stopping || m_action == ClearData; }
    QString message() const { return m_message; }
    bool failed() const { return m_failed; }

    void watchLauncher(QProcess *launcher);
    Q_INVOKABLE qint64 guestMemoryBytes() const;
    Q_INVOKABLE void refresh();
    Q_INVOKABLE void saveSettings(const QVariantMap &values);
    Q_INVOKABLE void clearCache();
    Q_INVOKABLE void clearData();

signals:
    void changed();
    void usageChanged();
    void settingsSaved();

private:
    enum Action { Idle, Info, SaveSettings, ClearCache, Stopping, ClearData };
    void start(Action action, const QString &settings = QString());
    void finish(bool success);
    void measure();
    void finishMeasurement(bool success);

    const QStringList m_command;
    QProcess m_helper, m_scan;
    qint64 m_appBytes = -1, m_dataBytes = -1, m_cacheBytes = -1;
    bool m_rescan = false;
    QPointer<QProcess> m_launcher;
    QTimer m_stopTimeout;
    QString m_androidId, m_package, m_message;
    QVariantMap m_launchSettings;
    bool m_invalidSettings = false, m_restartRequired = false;
    Action m_action = Idle;
    bool m_failed = false;
    bool m_launchAttempted = false;
};

#endif
