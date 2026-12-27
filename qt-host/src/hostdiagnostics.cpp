/*
 * Qt host diagnostics. See hostdiagnostics.h.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "hostdiagnostics.h"

#include <QCoreApplication>
#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QJsonDocument>
#include <QJsonObject>
#include <QRegularExpression>
#include <QSaveFile>
#include <QScopedValueRollback>
#include <QStandardPaths>

namespace {
constexpr qint64 kPollBytes = 128 * 1024;
constexpr char kProfilePrefix[] = "pengudroid launch profile: ";
constexpr qint64 kErrorTail = 8 * 1024;
constexpr qint64 kPreviewTail = 16 * 1024;

QString cleanLine(const QString &line)
{
    return line.left(1200).trimmed();
}
} // namespace

HostDiagnostics::HostDiagnostics(const QString &packageId, const QString &runtimeVersion,
                                 const QString &dataDir, const QString &installedVersion, QObject *parent)
    : QObject(parent), m_packageId(packageId), m_runtimeVersion(runtimeVersion), m_rpmVersion(installedVersion)
{
    QFile metadata(QDir(dataDir).filePath(QStringLiteral("pengudroid-app.json")));
    if (metadata.open(QIODevice::ReadOnly)) {
        const auto info = QJsonDocument::fromJson(metadata.read(16 * 1024)).object();
        m_aotPairs = info.value(QStringLiteral("aotPairs")).toInt(-1);
        m_apkId = info.value(QStringLiteral("apkPackage")).toString();
        m_apkVersion = info.value(QStringLiteral("apkVersion")).toString();
        m_apkVersionCode = info.value(QStringLiteral("apkVersionCode")).toString();
        if (m_rpmVersion.isEmpty())
            m_rpmVersion = info.value(QStringLiteral("rpmVersion")).toString();
    }
    m_clock.start();
    m_poll.setInterval(250);
    connect(&m_poll, &QTimer::timeout, this, &HostDiagnostics::pollLogs);
    m_poll.start();
}

QString HostDiagnostics::installedRpmVersion(const QString &packageDir)
{
    // Real APM installs point current at <version>-<release>. Do not display
    // a local build directory or the literal "current" as a package version.
    static const QRegularExpression version(QStringLiteral("^[0-9][A-Za-z0-9.+~_]*-[A-Za-z0-9.+~_-]+$"));
    const QString current = QFileInfo(QDir(packageDir).filePath(QStringLiteral("current"))).symLinkTarget();
    const QString executable = QFile::symLinkTarget(QStringLiteral("/proc/self/exe"));
    QDir bin = QFileInfo(executable).absoluteDir();
    const QString fromBinary = !executable.isEmpty() && bin.dirName() == QLatin1String("bin") && bin.cdUp()
            ? bin.absolutePath() : QString();
    for (const QString &target : {current, fromBinary}) {
        if (target.isEmpty())
            continue;
        const QFileInfo dir(target);
        if (dir.absolutePath() == QDir(packageDir).absolutePath() && version.match(dir.fileName()).hasMatch())
            return dir.fileName();
    }
    return {};
}

void HostDiagnostics::addLog(const QString &label, const QString &path, qint64 start, bool progressSource)
{
    if (path.isEmpty())
        return;
    for (const auto &log : m_logs)
        if (log.path == path)
            return;
    m_logs.append(Log{label, path, start, start, progressSource, {}});
}

void HostDiagnostics::addDetail(const QString &text)
{
    const QString detail = cleanLine(text);
    if (detail.isEmpty())
        return;
    m_details.append(QStringLiteral("%1 ms  %2").arg(m_clock.elapsed()).arg(detail));
    if (m_details.size() > 96)
        m_details.removeFirst();
}

void HostDiagnostics::note(const QString &text)
{
    if (m_stage == 0)
        m_status = text;
    addDetail(text);
    emit changed();
}

void HostDiagnostics::updateStatus(const QString &text, bool isError)
{
    static const QRegularExpression milestone(QStringLiteral("^([0-9]{1,3})/([0-9]{1,3})\\s+(.+)$"));
    const auto match = milestone.match(text);
    const int stage = match.captured(1).toInt();
    const int total = match.captured(2).toInt();
    // Older daemons marked every SetSurfaceStatus message as an error,
    // including the numbered progress messages. Accept both wire behaviours.
    if (stage > 0 && stage <= total) {
        if (stage <= m_stage || firstFrameSeen() || !m_error.isEmpty())
            return;
        m_stage = stage;
        m_stageCount = total;
        m_stageAt = m_clock.elapsed();
        m_status = match.captured(3);
        addDetail(text);
        emit changed();
    } else if (isError || text.startsWith(QLatin1String("GUEST EXITED:"))) {
        fail(text);
    } else if (m_stage == 0 && !firstFrameSeen() && m_error.isEmpty()) {
        note(text);
    }
}

void HostDiagnostics::handleLine(const QString &line)
{
    static const QLatin1String stage("pengudroid launch stage: ");
    static const QLatin1String step("pengudroid startup step: ");
    static const QLatin1String detail("pengudroid startup detail: ");
    static const QLatin1String abortMessage("[pengudroid:log] FATAL abort: abort message:");
    static const QRegularExpression artExit(QStringLiteral(
        "^pengudroid launch: ART exited; closing the application \\(status ([0-9]+)\\)$"));
    if (line.startsWith(abortMessage)) {
        // Bionic writes this before running any abort handler. That handler
        // can hang, so neither the launcher exit nor a broker update is assured.
        const QString message = cleanLine(line.mid(abortMessage.size()));
        fail(message.isEmpty() ? tr("Аварийное завершение Android (abort).")
                              : tr("Аварийное завершение Android: %1").arg(message));
    } else if (m_launchProfile.isEmpty() && line.startsWith(QLatin1String(kProfilePrefix))) {
        // Accept only the first complete, typed snapshot from this launch.
        static const QRegularExpression profile(QStringLiteral(
            "^abi=(?<abi>[a-zA-Z0-9_-]+) xint=(?<xint>true|false) jit=(?<jit>true|false) "
            "aot=(?<aot>[0-9]+|error|off) heap=(?<heap>[0-9]+[kKmMgG]?|unknown) "
            "warmup=(?<warmup>[0-9]+|default) threshold=(?<threshold>[0-9]+|default) "
            "codec2=(?<codec2>off|default|software|streamcamera) "
            "graphics=(?<graphics>dmabuf|shm|auto|ring|gralloc) webview=(?<webview>off|software|auto|aurora)$"));
        const auto match = profile.match(line.mid(sizeof(kProfilePrefix) - 1));
        if (match.hasMatch()) {
            for (const auto &name : profile.namedCaptureGroups().mid(1))
                m_launchProfile.insert(name, match.captured(name));
            emit launchProfileChanged();
        }
    } else if (line.startsWith(stage)) {
        const QString text = line.mid(stage.size());
        const int time = text.lastIndexOf(QStringLiteral(" (at "));
        updateStatus(time >= 0 ? text.left(time) : text);
    } else if (line.startsWith(step)) {
        addDetail(line.mid(step.size()));
    } else if (line.startsWith(detail)) {
        const QString text = line.mid(detail.size());
        const int duration = text.indexOf(QStringLiteral(" (at "));
        addDetail(duration >= 0 ? text.left(duration) : text);
    } else if (line.startsWith(QLatin1String("  package : "))) {
        m_apkId = cleanLine(line.mid(12));
    } else if (line.startsWith(QLatin1String("  version : "))) {
        m_apkVersion = cleanLine(line.mid(12));
    } else if (line.startsWith(QLatin1String("  version code : "))) {
        m_apkVersionCode = cleanLine(line.mid(17));
    } else if (line.startsWith(QLatin1String("pengudroid launch: ART exited;"))) {
        const auto match = artExit.match(line);
        const int status = match.captured(1).toInt();
        if (status != 0 && status != 137 && status != 143)
            fail(tr("Среда Android аварийно завершилась (код %1).").arg(status));
    }
}

void HostDiagnostics::pollLogs()
{
    if (m_polling)
        return;
    QScopedValueRollback<bool> polling(m_polling, true);
    for (auto &log : m_logs) {
        if (!log.progressSource)
            continue;
        QFile file(log.path);
        if (!file.open(QIODevice::ReadOnly))
            continue;
        const qint64 size = file.size();
        if (size < log.readPosition) { // log was reset since the last poll
            log.readPosition = log.start = 0;
            log.partial.clear();
        }
        if (size == log.readPosition)
            continue;
        const bool skip = size - log.readPosition > kPollBytes;
        // A verbose ART startup can push the one-time profile out of the
        // tail before the next poll. Search the beginning of that burst too.
        if (skip && m_launchProfile.isEmpty() && file.seek(log.readPosition)) {
            const QByteArray head = log.partial + file.read(kPollBytes);
            const int start = head.indexOf(kProfilePrefix);
            if (start >= 0 && (start == 0 || head.at(start - 1) == '\n')) {
                const int end = head.indexOf('\n', start);
                if (end > start)
                    handleLine(QString::fromUtf8(head.constData() + start, end - start));
            }
        }
        if (!file.seek(skip ? size - kPollBytes : log.readPosition))
            continue;
        QByteArray bytes = (skip ? QByteArray() : log.partial) + file.read(kPollBytes);
        log.readPosition = file.pos();
        if (skip)
            bytes.remove(0, bytes.indexOf('\n') + 1);
        int offset = 0;
        while (true) {
            const int end = bytes.indexOf('\n', offset);
            if (end < 0)
                break;
            handleLine(QString::fromUtf8(bytes.constData() + offset, end - offset));
            offset = end + 1;
        }
        log.partial = bytes.mid(offset, 2048);
    }
    emit changed();
}

QString HostDiagnostics::recentLogs(qint64 maxBytes, int maxLines) const
{
    QStringList sections;
    for (const auto &log : m_logs) {
        QFile file(log.path);
        if (!file.open(QIODevice::ReadOnly))
            continue;
        const qint64 end = file.size();
        const qint64 start = end < log.start ? 0 : log.start;
        const qint64 from = qMax(start, end - maxBytes);
        if (from >= end || !file.seek(from))
            continue;
        QByteArray bytes = file.read(end - from);
        if (from > start) {
            // Skip the leading partial line when a complete line follows it.
            const int newline = bytes.indexOf('\n');
            if (newline >= 0 && newline < bytes.size() - 1)
                bytes.remove(0, newline + 1);
        }
        const auto text = QString::fromUtf8(bytes).trimmed();
        if (text.isEmpty())
            continue;
        const auto lines = text.split(QLatin1Char('\n'));
        const int omitted = qMax(0, lines.size() - maxLines);
        const QString marker = from > start || omitted > 0 ? QStringLiteral("…\n") : QString();
        sections << QStringLiteral("[%1]\n%2%3").arg(log.label, marker, lines.mid(omitted).join(QLatin1Char('\n')));
    }
    return sections.join(QStringLiteral("\n\n"));
}

void HostDiagnostics::firstFrame()
{
    if (firstFrameSeen() || !m_error.isEmpty())
        return;
    pollLogs();
    if (!m_error.isEmpty())
        return;
    addDetail(tr("Первый кадр приложения получен"));
    m_frameAt = m_clock.elapsed();
    // Native aborts can also report to the log before the process exits
    // during normal use. Poll less frequently once the startup UI is gone.
    m_poll.setInterval(1000);
    emit changed();
}

void HostDiagnostics::fail(const QString &reason)
{
    m_poll.stop();
    pollLogs();
    if (m_error.isEmpty()) {
        m_error = reason;
        m_failedAt = m_clock.elapsed();
        qWarning("Guest failed: %s", qPrintable(reason));
    } else if (reason != m_error) {
        addDetail(reason);
    }
    m_errorDetails = recentLogs(kErrorTail, 12);
    emit changed();
}

void HostDiagnostics::requestInfo()
{
    emit infoRequested();
}

QString HostDiagnostics::logPreview() const
{
    return recentLogs(kPreviewTail, 100);
}

void HostDiagnostics::saveLogs()
{
    m_savedPath.clear();
    m_saveError.clear();
    const QString documents = QStandardPaths::writableLocation(QStandardPaths::DocumentsLocation);
    const QString out = QDir(documents).absoluteFilePath(QStringLiteral("PenguDroid"));
    if (documents.isEmpty() || !QDir().mkpath(out)) {
        m_saveError = tr("Не удалось открыть «Документы». Проверьте разрешение на доступ к документам.");
        emit exportChanged();
        return;
    }
    const auto now = QDateTime::currentDateTime();
    const QString path = QDir(out).filePath(m_packageId + QLatin1Char('-')
                         + now.toString(QStringLiteral("yyyyMMdd-HHmmss-zzz")) + QStringLiteral(".log"));
    QSaveFile output(path);
    auto write = [&output](const QByteArray &bytes) { return output.write(bytes) == bytes.size(); };
    bool ok = output.open(QIODevice::WriteOnly);
    if (ok) {
        const auto header = QStringLiteral("PenguDroid %1 | %2\nAurora: %3 %4\nAPK: %5 %6 (%7)\n\n")
                                .arg(m_runtimeVersion, now.toString(Qt::ISODate), m_packageId, m_rpmVersion,
                                     m_apkId, m_apkVersion, m_apkVersionCode);
        ok = write(header.toUtf8());
        if (ok && !m_error.isEmpty())
            ok = write((m_error + QLatin1Char('\n')).toUtf8());
        if (ok && !m_details.isEmpty())
            ok = write((m_details.join(QLatin1Char('\n')) + QLatin1Char('\n')).toUtf8());
        for (const auto &log : m_logs) {
            QFile input(log.path);
            if (!ok || !input.open(QIODevice::ReadOnly))
                continue;
            if (!input.seek(input.size() < log.start ? 0 : log.start)) {
                ok = false;
                m_saveError = input.errorString();
                break;
            }
            // Take a snapshot, not an unbounded copy of a live log.
            qint64 remaining = input.size() - input.pos();
            ok = write(QStringLiteral("\n=== %1 ===\n").arg(log.label).toUtf8());
            while (ok && remaining > 0) {
                const QByteArray bytes = input.read(qMin(remaining, qint64(128 * 1024)));
                if (bytes.isEmpty()) {
                    ok = false;
                    m_saveError = tr("Не удалось прочитать журнал «%1». ").arg(log.label) + input.errorString();
                    break;
                }
                ok = write(bytes);
                remaining -= bytes.size();
            }
        }
    }
    if (ok && output.commit()) {
        m_savedPath = path;
    } else {
        if (m_saveError.isEmpty())
            m_saveError = tr("Не удалось сохранить журнал: %1").arg(output.errorString());
        if (output.isOpen())
            output.cancelWriting();
    }
    emit exportChanged();
}

void HostDiagnostics::closeApplication()
{
    QCoreApplication::quit();
}
