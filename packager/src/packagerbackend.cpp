/*
 * Bridge between the Silica QML UI and the `--tool` child process.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "packagerbackend.h"
#include "packager.h"

#include <QCoreApplication>
#include <QDir>
#include <QJsonDocument>
#include <QJsonObject>
#include <QDebug>
#include <QRegularExpression>
#include <QSysInfo>
#include <QUrl>

namespace {

const int kMaxLogLines = 400;

QVariantMap toMap(const QJsonObject &object)
{
    return object.toVariantMap();
}

} // namespace

PackagerBackend::PackagerBackend(QObject *parent)
    : QObject(parent)
    , m_binary(QCoreApplication::applicationFilePath())
{
    using namespace Packager;
    const Template tpl = Template::discover(defaultTemplateRoot());
    m_templateInfo = toMap(tpl.toJson());
    if (m_templateInfo.value(QStringLiteral("aotAvailable")).toBool())
        checkAotLoader(tpl.root + QStringLiteral("/aot"));
    m_outputDir = defaultOutputDir();
    QDir().mkpath(m_outputDir);
}

void PackagerBackend::checkAotLoader(const QString &tools)
{
    // Test the installed loader under the UI's actual Sailjail policy. --help
    // returns too early; --list resolves dex2oat's DSOs without compiling.
    m_templateInfo.insert(QStringLiteral("aotAvailable"), false);
    m_templateInfo.insert(QStringLiteral("aotChecking"), true);
    auto *probe = new QProcess(this);
    QProcessEnvironment env;
    env.insert(QStringLiteral("LD_LIBRARY_PATH"), tools + QStringLiteral("/lib"));
    probe->setProcessEnvironment(env);
    const auto complete = [this, probe](bool ok) {
        const QString detail = probe->error() == QProcess::FailedToStart
            ? probe->errorString() : QString::fromUtf8(probe->readAllStandardError().right(1024)).trimmed();
        if (ok)
            qInfo("AOT loader: dex2oat dependencies resolved in app sandbox");
        else
            qWarning("AOT loader failed (exit %d): %s", probe->exitCode(), qPrintable(detail));
        m_templateInfo.insert(QStringLiteral("aotChecking"), false);
        m_templateInfo.insert(QStringLiteral("aotAvailable"), ok);
        m_templateInfo.insert(QStringLiteral("aotLoaderFailed"), !ok);
        emit templateInfoChanged();
        probe->deleteLater();
    };
    connect(probe, &QProcess::errorOccurred, this, [complete](QProcess::ProcessError error) {
        if (error == QProcess::FailedToStart)
            complete(false);
    });
    connect(probe, static_cast<void (QProcess::*)(int, QProcess::ExitStatus)>(&QProcess::finished),
            this, [complete](int code, QProcess::ExitStatus status) {
        complete(status == QProcess::NormalExit && code == 0);
    });
    probe->start(tools + QStringLiteral("/ld-android.so"),
                 {QStringLiteral("--list"), tools + QStringLiteral("/dex2oat")});
}

PackagerBackend::~PackagerBackend()
{
    cancel();
}

bool PackagerBackend::signingAvailable() const
{
    return m_templateInfo.value(QStringLiteral("signToolPresent")).toBool()
           && m_templateInfo.value(QStringLiteral("keyPresent")).toBool()
           && m_templateInfo.value(QStringLiteral("certPresent")).toBool();
}

bool PackagerBackend::templateReady() const
{
    return m_templateInfo.value(QStringLiteral("pengudroidBinaryPresent")).toBool()
           && m_templateInfo.value(QStringLiteral("qtHostPresent")).toBool()
           && m_templateInfo.value(QStringLiteral("libDirPresent")).toBool()
           && m_templateInfo.value(QStringLiteral("runtimePresent")).toBool();
}

void PackagerBackend::setBusy(bool busy)
{
    if (m_busy == busy)
        return;
    m_busy = busy;
    emit busyChanged();
}

void PackagerBackend::setStatus(const QString &stage, const QString &text)
{
    if (m_stage != stage) {
        m_stage = stage;
        emit stageChanged();
    }
    if (m_status != text) {
        m_status = text;
        emit statusTextChanged();
    }
}

void PackagerBackend::appendLog(const QString &line)
{
    m_log.append(line);
    while (m_log.size() > kMaxLogLines)
        m_log.removeFirst();
    emit logChanged();
}

void PackagerBackend::reset()
{
    m_log.clear();
    m_lastError.clear();
    m_analysis = QVariantMap();
    m_result = QVariantMap();
    m_progress = -1;
    m_stage.clear();
    m_status.clear();
    emit logChanged();
    emit lastErrorChanged();
    emit analysisChanged();
    emit resultChanged();
    emit progressChanged();
    emit stageChanged();
    emit statusTextChanged();
}

void PackagerBackend::start(const QStringList &args)
{
    if (m_busy)
        return;
    if (!m_process) {
        m_process = new QProcess(this);
        m_process->setProcessChannelMode(QProcess::MergedChannels);
        connect(m_process, &QProcess::readyRead, this, &PackagerBackend::readOutput);
        connect(m_process, static_cast<void (QProcess::*)(int, QProcess::ExitStatus)>(&QProcess::finished),
                this, &PackagerBackend::processFinished);
        connect(m_process, &QProcess::errorOccurred, this, [this](QProcess::ProcessError error) {
            if (error == QProcess::FailedToStart) {
                setBusy(false);
                m_lastError = tr("Cannot start the packager tool");
                emit lastErrorChanged();
                emit failed(m_lastError);
            }
        });
    }
    m_progress = -1;
    emit progressChanged();
    setStatus(QStringLiteral("start"), tr("Starting"));
    m_building = args.value(0) == QLatin1String("build");
    setBusy(true);
    m_lastError.clear();
    emit lastErrorChanged();
    QStringList full;
    full << QStringLiteral("--tool") << args;
    m_process->start(m_binary, full);
}

void PackagerBackend::analyze(const QString &apkPath)
{
    if (m_busy)
        return;
    m_analysis = QVariantMap();
    emit analysisChanged();
    QDir().mkpath(Packager::defaultWorkDir());
    start({QStringLiteral("analyze"), QStringLiteral("--apk"), apkPath,
           QStringLiteral("--work"), Packager::defaultWorkDir()});
    // start() resets the stage to "start"; the analysis stage must win because
    // processFinished() uses it to tell the two flows apart.
    setStatus(QStringLiteral("analyze"), tr("Reading %1").arg(QDir(apkPath).dirName()));
}

void PackagerBackend::build(const QVariantMap &config)
{
    if (m_busy)
        return;
    m_result = QVariantMap();
    m_lastError.clear();
    emit resultChanged();
    emit lastErrorChanged();
    // Without an explicit outputDir the tool writes below
    // ~/Documents/PenguDroid/<Android manifest package ID>/.
    QVariantMap merged = config;
    if (!merged.contains(QStringLiteral("workDir")) || merged.value(QStringLiteral("workDir")).toString().isEmpty())
        merged.insert(QStringLiteral("workDir"), Packager::defaultWorkDir());
    const QJsonObject json = QJsonObject::fromVariantMap(merged);
    start({QStringLiteral("build"), QStringLiteral("--config"),
           QString::fromUtf8(QJsonDocument(json).toJson(QJsonDocument::Compact))});
}

void PackagerBackend::cancel()
{
    if (m_process && m_process->state() != QProcess::NotRunning) {
        m_process->kill();
        m_process->waitForFinished(3000);
    }
}

void PackagerBackend::readOutput()
{
    m_buffer += m_process->readAll();
    int newline = -1;
    while ((newline = m_buffer.indexOf('\n')) >= 0) {
        const QByteArray line = m_buffer.left(newline).trimmed();
        m_buffer.remove(0, newline + 1);
        if (line.isEmpty())
            continue;
        QJsonParseError error;
        const QJsonDocument doc = QJsonDocument::fromJson(line, &error);
        if (error.error != QJsonParseError::NoError || !doc.isObject()) {
            appendLog(QString::fromUtf8(line));
            continue;
        }
        handleObject(toMap(doc.object()));
    }
}

void PackagerBackend::handleObject(const QVariantMap &object)
{
    const QString event = object.value(QStringLiteral("event")).toString();
    if (event == QLatin1String("progress")) {
        setStatus(object.value(QStringLiteral("stage")).toString(), object.value(QStringLiteral("message")).toString());
        const double total = object.value(QStringLiteral("total")).toDouble();
        const double done = object.value(QStringLiteral("done")).toDouble();
        const double progress = total > 0 ? qBound(0.0, done / total, 1.0) : -1;
        if (!qFuzzyCompare(progress, m_progress)) {
            m_progress = progress;
            emit progressChanged();
        }
    } else if (event == QLatin1String("log") || event == QLatin1String("warning")) {
        appendLog((event == QLatin1String("warning") ? tr("Warning: ") : QString())
                  + object.value(QStringLiteral("message")).toString());
    } else if (event == QLatin1String("analysis")) {
        m_analysis = object;
        emit analysisChanged();
    } else if (event == QLatin1String("result")) {
        m_result = object;
        // Properly encoded URL for Qt.openUrlExternally(): the application
        // name may contain spaces.
        m_result.insert(QStringLiteral("rpmUrl"),
                        QUrl::fromLocalFile(object.value(QStringLiteral("rpmPath")).toString()).toString());
        emit resultChanged();
    } else if (event == QLatin1String("error")) {
        m_lastError = object.value(QStringLiteral("message")).toString();
        if (m_stage == QLatin1String("dex2oat"))
            qWarning("AOT compilation failed: %s", qPrintable(m_lastError));
        appendLog(tr("Error: ") + m_lastError);
        emit lastErrorChanged();
    } else {
        appendLog(QString::fromUtf8(QJsonDocument(QJsonObject::fromVariantMap(object)).toJson(QJsonDocument::Compact)));
    }
}

void PackagerBackend::processFinished(int exitCode, QProcess::ExitStatus status)
{
    if (m_process->bytesAvailable() > 0)
        readOutput();
    setBusy(false);
    const bool killed = status != QProcess::NormalExit;
    if (killed) {
        setStatus(QStringLiteral("cancelled"), tr("Cancelled"));
        m_lastError = tr("Cancelled");
        emit lastErrorChanged();
        emit failed(m_lastError);
        return;
    }
    if (exitCode != 0) {
        if (m_lastError.isEmpty())
            m_lastError = tr("The packager tool exited with code %1").arg(exitCode);
        setStatus(QStringLiteral("failed"), m_lastError);
        emit failed(m_lastError);
        return;
    }
    if (!m_analysis.isEmpty() && m_stage == QLatin1String("analyze")) {
        qWarning("analysis finished: %s", qPrintable(m_analysis.value(QStringLiteral("androidPackage")).toString()));
        emit analysisReady();
    }
    if (!m_result.isEmpty() && m_stage != QLatin1String("analyze"))
        emit buildFinished();
}

QString PackagerBackend::joinPath(const QString &dir, const QString &name) const
{
    return QDir(dir).filePath(name);
}

QString PackagerBackend::fileSizeText(double bytes) const
{
    if (bytes >= 1073741824.0)
        return tr("%1 GB").arg(bytes / 1073741824.0, 0, 'f', 2);
    if (bytes >= 1048576.0)
        return tr("%1 MB").arg(bytes / 1048576.0, 0, 'f', 1);
    return tr("%1 KB").arg(bytes / 1024.0, 0, 'f', 0);
}
