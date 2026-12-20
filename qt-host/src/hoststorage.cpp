/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#include "hoststorage.h"

#include <QCoreApplication>
#include <QFile>
#include <QJsonDocument>
#include <QJsonObject>

using ProcessFinished = void (QProcess::*)(int, QProcess::ExitStatus);

HostStorage::HostStorage(const QStringList &command, QObject *parent)
    : QObject(parent), m_command(command)
{
    connect(&m_helper, static_cast<ProcessFinished>(&QProcess::finished), this,
            [this](int code, QProcess::ExitStatus status) {
        finish(status == QProcess::NormalExit && code == 0);
    });
    connect(&m_helper, &QProcess::errorOccurred, this, [this](QProcess::ProcessError error) {
        if (error == QProcess::FailedToStart)
            finish(false);
    });
    connect(&m_scan, static_cast<ProcessFinished>(&QProcess::finished), this,
            [this](int code, QProcess::ExitStatus status) {
        finishMeasurement(status == QProcess::NormalExit && code == 0);
    });
    connect(&m_scan, &QProcess::errorOccurred, this, [this](QProcess::ProcessError error) {
        if (error == QProcess::FailedToStart)
            finishMeasurement(false);
    });
    m_stopTimeout.setSingleShot(true);
    connect(&m_stopTimeout, &QTimer::timeout, this, [this]() { finish(false); });
}

HostStorage::~HostStorage()
{
    // QProcess may emit finished while tearing down an in-flight helper.
    m_helper.disconnect(this);
    m_scan.disconnect(this);
    if (measuring()) {
        m_scan.kill();
        m_scan.waitForFinished(1000);
    }
}

void HostStorage::watchLauncher(QProcess *launcher)
{
    m_launcher = launcher;
    m_launchAttempted = true;
    connect(launcher, static_cast<ProcessFinished>(&QProcess::finished), this, [this]() {
        if (m_action == Stopping) {
            m_stopTimeout.stop();
            start(ClearData);
        }
    });
    emit changed();
}

qint64 HostStorage::guestMemoryBytes() const
{
    if (!m_launcher || m_launcher->state() != QProcess::Running)
        return -1;

    // ART is the supervised launcher's child, not the launcher or Qt UI.
    // Read only this instance's children; other hosts can run the same APK.
    const qint64 pid = m_launcher->processId();
    QFile children(QStringLiteral("/proc/%1/task/%1/children").arg(pid));
    if (!children.open(QIODevice::ReadOnly))
        return -1;
    qint64 total = 0;
    const auto pids = children.readAll().simplified().split(' ');
    for (const auto &child : pids) {
        if (child.toLongLong() <= 0)
            continue;
        QFile status(QStringLiteral("/proc/%1/status").arg(QString::fromLatin1(child)));
        if (!status.open(QIODevice::ReadOnly))
            continue;
        for (const auto &line : status.readAll().split('\n')) {
            if (line.startsWith("VmRSS:")) {
                total += line.simplified().split(' ').value(1).toLongLong() * 1024;
                break;
            }
        }
    }
    return total > 0 ? total : -1;
}

void HostStorage::measure()
{
    // Do not block the storage controls while scanning large game directories.
    if (measuring()) {
        m_rescan = true;
        return;
    }
    m_scan.start(m_command.first(), m_command.mid(1) << QStringLiteral("usage") << m_package);
    emit usageChanged();
}

void HostStorage::finishMeasurement(bool success)
{
    if (m_rescan) {
        m_rescan = false;
        measure();
        return;
    }
    const auto fields = m_scan.readAllStandardOutput().simplified().split(' ');
    bool appOk, dataOk, cacheOk;
    const auto app = fields.value(0).toLongLong(&appOk);
    const auto data = fields.value(1).toLongLong(&dataOk);
    const auto cache = fields.value(2).toLongLong(&cacheOk);
    success = success && fields.size() == 3 && appOk && dataOk && cacheOk
            && app >= 0 && data >= 0 && cache >= 0;
    m_appBytes = success ? app : -1;
    m_dataBytes = success ? data : -1;
    m_cacheBytes = success ? cache : -1;
    emit usageChanged();
}

void HostStorage::refresh()
{
    if (!busy() && !m_command.isEmpty())
        start(Info);
}

void HostStorage::saveSettings(const QVariantMap &values)
{
    if (ready()) {
        const auto json = QJsonDocument(QJsonObject::fromVariantMap(values)).toJson(QJsonDocument::Compact);
        start(SaveSettings, QString::fromUtf8(json));
    }
}

void HostStorage::clearCache()
{
    if (ready())
        start(ClearCache);
}

void HostStorage::clearData()
{
    if (!ready())
        return;
    if (!m_launcher || m_launcher->state() == QProcess::NotRunning) {
        start(ClearData);
        return;
    }
    m_action = Stopping;
    m_message = tr("Остановка приложения…");
    m_failed = false;
    emit changed();
    // SIGTERM lets the launcher kill and reap ART. Never force-kill just
    // the launcher and assume the app has stopped writing to its databases.
    m_stopTimeout.start(10000);
    m_launcher->terminate();
}

void HostStorage::start(Action action, const QString &settings)
{
    m_action = action;
    m_failed = false;
    QStringList args = m_command.mid(1);
    if (action == Info) {
        args << QStringLiteral("info");
        m_message.clear();
    } else if (action == SaveSettings) {
        args << QStringLiteral("save-settings") << m_package << settings;
        m_message = tr("Сохранение настроек…");
    } else if (action == ClearCache) {
        args << QStringLiteral("clear-cache") << m_package;
        m_message = tr("Очистка кэша…");
    } else {
        args << QStringLiteral("clear-data") << m_package;
        m_message = tr("Очистка данных…");
    }
    emit changed();
    m_helper.start(m_command.first(), args);
}

void HostStorage::finish(bool success)
{
    if (m_action == Info) {
        // Read the package, ID and preferences over the private pipe. In particular,
        // never include this output in the session logs or log export.
        const auto lines = m_helper.readAllStandardOutput().split('\n');
        success = success && lines.size() == 4 && !lines.first().isEmpty() && lines.last().isEmpty();
        const auto settings = QJsonDocument::fromJson(lines.value(2));
        m_invalidSettings = success && !settings.isObject();
        m_launchSettings = settings.object().toVariantMap();
        m_package = success ? QString::fromLatin1(lines.first()) : QString();
        m_androidId = success ? QString::fromLatin1(lines.at(1)) : QString();
        if (!success)
            m_message = tr("Не удалось прочитать сведения о хранилище.");
    } else if (m_action == SaveSettings) {
        const auto settings = QJsonDocument::fromJson(m_helper.readAllStandardOutput());
        success = success && settings.isObject();
        if (success) {
            m_launchSettings = settings.object().toVariantMap();
            m_invalidSettings = false;
            m_restartRequired = true;
            m_message.clear();
        } else {
            m_message = tr("Не удалось сохранить настройки. Проверьте значения и доступ к файлу.");
        }
    } else if (m_action == ClearCache) {
        m_message = success ? tr("Кэш очищен.") : tr("Не удалось полностью очистить кэш.");
    } else if (m_action == Stopping) {
        m_message = tr("Не удалось остановить приложение. Данные не удалены.");
    } else if (m_action == ClearData) {
        if (success) {
            QCoreApplication::quit();
            return;
        }
        m_message = tr("Не удалось полностью очистить данные. Повторите попытку.");
    }
    const bool saved = m_action == SaveSettings && success;
    if (!m_package.isEmpty() && m_action != Stopping && m_action != SaveSettings)
        measure();
    m_action = Idle;
    m_failed = !success;
    emit changed();
    if (saved)
        emit settingsSaved();
}
