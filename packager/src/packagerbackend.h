/*
 * Bridge between the Silica QML UI and the `--tool` child process.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef PENGUDROID_PACKAGER_PACKAGERBACKEND_H
#define PENGUDROID_PACKAGER_PACKAGERBACKEND_H

#include <QObject>
#include <QProcess>
#include <QStringList>
#include <QVariantMap>

class PackagerBackend : public QObject
{
    Q_OBJECT
    Q_PROPERTY(bool busy READ busy NOTIFY busyChanged)
    Q_PROPERTY(bool building READ building NOTIFY busyChanged)
    Q_PROPERTY(QString stage READ stage NOTIFY stageChanged)
    Q_PROPERTY(QString statusText READ statusText NOTIFY statusTextChanged)
    Q_PROPERTY(double progress READ progress NOTIFY progressChanged)
    Q_PROPERTY(QString logText READ logText NOTIFY logChanged)
    Q_PROPERTY(QString lastError READ lastError NOTIFY lastErrorChanged)
    Q_PROPERTY(QVariantMap analysis READ analysis NOTIFY analysisChanged)
    Q_PROPERTY(QVariantMap result READ result NOTIFY resultChanged)
    Q_PROPERTY(QVariantMap templateInfo READ templateInfo NOTIFY templateInfoChanged)
    Q_PROPERTY(QString outputDir READ outputDir NOTIFY outputDirChanged)
    Q_PROPERTY(bool signingAvailable READ signingAvailable CONSTANT)
    Q_PROPERTY(bool templateReady READ templateReady CONSTANT)

public:
    explicit PackagerBackend(QObject *parent = nullptr);
    ~PackagerBackend() override;

    bool busy() const { return m_busy; }
    bool building() const { return m_busy && m_building; }
    QString stage() const { return m_stage; }
    QString statusText() const { return m_status; }
    double progress() const { return m_progress; }
    QString logText() const { return m_log.join(QLatin1Char('\n')); }
    QString lastError() const { return m_lastError; }
    QVariantMap analysis() const { return m_analysis; }
    QVariantMap result() const { return m_result; }
    QVariantMap templateInfo() const { return m_templateInfo; }
    QString outputDir() const { return m_outputDir; }
    bool signingAvailable() const;
    bool templateReady() const;

    /** Reads an APK and fills `analysis`. */
    Q_INVOKABLE void analyze(const QString &apkPath);
    /** Starts a build; `config` follows the `--tool build --config` JSON. */
    Q_INVOKABLE void build(const QVariantMap &config);
    /** Kills the running child process. */
    Q_INVOKABLE void cancel();
    /** Clears the log and the last result. */
    Q_INVOKABLE void reset();
    Q_INVOKABLE QString joinPath(const QString &dir, const QString &name) const;
    Q_INVOKABLE QString fileSizeText(double bytes) const;

signals:
    void busyChanged();
    void stageChanged();
    void statusTextChanged();
    void progressChanged();
    void logChanged();
    void lastErrorChanged();
    void analysisChanged();
    void resultChanged();
    void outputDirChanged();
    void templateInfoChanged();
    void analysisReady();
    void buildFinished();
    void failed(const QString &message);

private slots:
    void readOutput();
    void processFinished(int exitCode, QProcess::ExitStatus status);

private:
    void checkAotLoader(const QString &tools);
    void setBusy(bool busy);
    void setStatus(const QString &stage, const QString &text);
    void appendLog(const QString &line);
    void start(const QStringList &args);
    void handleObject(const QVariantMap &object);

    QProcess *m_process = nullptr;
    QByteArray m_buffer;
    bool m_busy = false;
    bool m_building = false;
    QString m_stage;
    QString m_status;
    double m_progress = -1;
    QStringList m_log;
    QString m_lastError;
    QVariantMap m_analysis;
    QVariantMap m_result;
    QVariantMap m_templateInfo;
    QString m_outputDir;
    QString m_binary;
};

#endif // PENGUDROID_PACKAGER_PACKAGERBACKEND_H
