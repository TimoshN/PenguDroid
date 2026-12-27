/*
 * Qt host diagnostics: metadata, startup stages, and user-initiated log export.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef QTHOST_HOSTDIAGNOSTICS_H
#define QTHOST_HOSTDIAGNOSTICS_H

#include <QByteArray>
#include <QElapsedTimer>
#include <QObject>
#include <QStringList>
#include <QTimer>
#include <QVariantMap>
#include <QVector>

class HostDiagnostics : public QObject
{
    Q_OBJECT
    Q_PROPERTY(QString packageId READ packageId CONSTANT)
    Q_PROPERTY(QString runtimeVersion READ runtimeVersion CONSTANT)
    Q_PROPERTY(int aotPairs READ aotPairs CONSTANT)
    Q_PROPERTY(QString rpmVersion READ rpmVersion CONSTANT)
    Q_PROPERTY(QString apkId READ apkId NOTIFY changed)
    Q_PROPERTY(QString apkVersion READ apkVersion NOTIFY changed)
    Q_PROPERTY(QString apkVersionCode READ apkVersionCode NOTIFY changed)
    Q_PROPERTY(QVariantMap launchProfile READ launchProfile NOTIFY launchProfileChanged)
    Q_PROPERTY(QString status READ status NOTIFY changed)
    Q_PROPERTY(int stage READ stage NOTIFY changed)
    Q_PROPERTY(int stageCount READ stageCount NOTIFY changed)
    Q_PROPERTY(qint64 elapsedMs READ elapsedMs NOTIFY changed)
    Q_PROPERTY(qint64 stageElapsedMs READ stageElapsedMs NOTIFY changed)
    Q_PROPERTY(bool firstFrameSeen READ firstFrameSeen NOTIFY changed)
    Q_PROPERTY(QString startupDetails READ startupDetails NOTIFY changed)
    Q_PROPERTY(QString error READ error NOTIFY changed)
    Q_PROPERTY(QString errorDetails READ errorDetails NOTIFY changed)
    Q_PROPERTY(QString savedPath READ savedPath NOTIFY exportChanged)
    Q_PROPERTY(QString saveError READ saveError NOTIFY exportChanged)
public:
    HostDiagnostics(const QString &packageId, const QString &runtimeVersion, const QString &dataDir,
                    const QString &installedVersion, QObject *parent = nullptr);

    QString packageId() const { return m_packageId; }
    QString runtimeVersion() const { return m_runtimeVersion; }
    int aotPairs() const { return m_aotPairs; }
    QString rpmVersion() const { return m_rpmVersion; }
    QString apkId() const { return m_apkId; }
    QString apkVersion() const { return m_apkVersion; }
    QString apkVersionCode() const { return m_apkVersionCode; }
    QVariantMap launchProfile() const { return m_launchProfile; }
    QString status() const { return m_status; }
    int stage() const { return m_stage; }
    int stageCount() const { return m_stageCount; }
    qint64 elapsedMs() const {
        return firstFrameSeen() ? m_frameAt : (m_failedAt >= 0 ? m_failedAt : m_clock.elapsed());
    }
    qint64 stageElapsedMs() const { return elapsedMs() - m_stageAt; }
    QString startupDetails() const { return m_details.mid(qMax(0, m_details.size() - 7)).join(QLatin1Char('\n')); }
    QString error() const { return m_error; }
    QString errorDetails() const { return m_errorDetails; }
    QString savedPath() const { return m_savedPath; }
    QString saveError() const { return m_saveError; }
    bool firstFrameSeen() const { return m_frameAt >= 0; }

    /** Read this file from the beginning of the current application session. */
    void addLog(const QString &label, const QString &path, qint64 start = 0, bool progressSource = false);
    void note(const QString &text);
    void updateStatus(const QString &text, bool isError = false);
    void firstFrame();
    void fail(const QString &reason);
    static QString installedRpmVersion(const QString &packageDir);

    Q_INVOKABLE void requestInfo();
    Q_INVOKABLE QString logPreview() const;
    Q_INVOKABLE void saveLogs();
    Q_INVOKABLE void closeApplication();

signals:
    void changed();
    void launchProfileChanged();
    void exportChanged();
    void infoRequested();

private:
    struct Log {
        QString label;
        QString path;
        qint64 start;
        qint64 readPosition;
        bool progressSource;
        QByteArray partial;
    };
    void pollLogs();
    void handleLine(const QString &line);
    void addDetail(const QString &text);
    QString recentLogs(qint64 maxBytes, int maxLines) const;

    int m_aotPairs = -1; // Older templates do not describe the shipped AOT files.
    QString m_packageId, m_runtimeVersion, m_rpmVersion, m_apkId, m_apkVersion, m_apkVersionCode;
    QString m_status, m_error, m_errorDetails, m_savedPath, m_saveError;
    QVariantMap m_launchProfile;
    QStringList m_details;
    QVector<Log> m_logs;
    QElapsedTimer m_clock;
    QTimer m_poll;
    bool m_polling = false;
    int m_stage = 0, m_stageCount = 0;
    qint64 m_stageAt = 0, m_frameAt = -1, m_failedAt = -1;
};

#endif // QTHOST_HOSTDIAGNOSTICS_H
