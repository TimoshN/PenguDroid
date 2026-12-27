/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#include "aot.h"
#include "zipreader.h"

#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QProcess>
#include <QRegularExpression>
#include <QSet>
#include <QThread>
#include <signal.h>
#include <sys/prctl.h>
#include <unistd.h>

namespace Packager {

QString aotIsa()
{
    return deviceArch() == QLatin1String("armv7hl") ? QStringLiteral("arm") : QStringLiteral("arm64");
}

int maxAotJobs()
{
    return qBound(1, QThread::idealThreadCount(), 8);
}

int defaultAotJobs()
{
    // One ART heap, parallel method compilation. More than four threads
    // showed diminishing returns on the eight-core ARMv7 device.
    return qMin(4, maxAotJobs());
}

bool isAppDex(const QString &name)
{
    static const QRegularExpression pattern(QStringLiteral("\\Aclasses[0-9]*\\.dex\\z"));
    return pattern.match(name).hasMatch();
}

bool hasDex2oat(const Template &tpl)
{
    const QDir tools(tpl.root + QStringLiteral("/aot"));
    return QFileInfo(tools, QStringLiteral("ld-android.so")).isExecutable()
        && QFileInfo(tools, QStringLiteral("dex2oat")).size() > 0
        && QFileInfo(tools, QStringLiteral("lib/libart.so")).size() > 0
        && QFileInfo(tools, QStringLiteral("boot.txt")).size() > 0;
}

namespace {

// The GUI cancels a build by killing the worker. Do not leave a compiler
// consuming memory or writing into a directory reused by the next build.
class CompilerProcess final : public QProcess
{
    const pid_t worker = getpid();

    void setupChildProcess() override
    {
        if (prctl(PR_SET_PDEATHSIG, SIGKILL) < 0 || getppid() != worker)
            _exit(125);
    }
};

// Only the ordered boot JARs need real paths. Keep the rest of template.tar in place.
bool prepareBoot(const Template &tpl, const QString &tools, const QString &scratch,
                 QStringList *paths, QStringList *locations, QString *error)
{
    QFile list(tools + QStringLiteral("/boot.txt"));
    if (!list.open(QIODevice::ReadOnly)) {
        *error = list.errorString();
        return false;
    }
    while (!list.atEnd()) {
        const QString name = QString::fromUtf8(list.readLine()).trimmed();
        if (!name.startsWith(QLatin1String("system/")) || !name.endsWith(QLatin1String(".jar"))
                || name != QDir::cleanPath(name) || name.contains(QLatin1Char(':'))) {
            *error = QStringLiteral("invalid dex2oat boot path: %1").arg(name);
            return false;
        }
        const FileSource source = tpl.member(tpl.runtimePrefix() + QLatin1Char('/') + name);
        QFile input(source.path), output(scratch + QLatin1Char('/') + name);
        if (source.size <= 0 || !input.open(QIODevice::ReadOnly) || !input.seek(source.offset)
                || !QDir().mkpath(QFileInfo(output).absolutePath()) || !output.open(QIODevice::WriteOnly)) {
            *error = QStringLiteral("cannot stage boot JAR %1").arg(name);
            return false;
        }
        for (qint64 left = source.size; left > 0;) {
            const QByteArray chunk = input.read(qMin<qint64>(left, 256 * 1024));
            if (chunk.isEmpty() || output.write(chunk) != chunk.size()) {
                *error = QStringLiteral("cannot copy boot JAR %1").arg(name);
                return false;
            }
            left -= chunk.size();
        }
        if (!output.flush()) {
            *error = output.errorString();
            return false;
        }
        paths->append(output.fileName());
        locations->append(name.startsWith(QLatin1String("system/apex/")) ? name.mid(6) : QLatin1Char('/') + name);
    }
    if (paths->size() != 52) {
        *error = QStringLiteral("incomplete Android 17 boot class path");
        return false;
    }
    return true;
}

} // namespace

bool compileDex(const Template &tpl, const QList<Apk::ZipReader *> &apks, const QString &scratch,
                int requestedJobs, QList<AotPair> *pairs, const ProgressCallback &progress, QString *error)
{
    const QString tools = QDir(tpl.root).absoluteFilePath(QStringLiteral("aot"));
    const QString dexDir = QStringLiteral("code_cache/pengudroid-dex-v2/");
    const QString data = scratch + QStringLiteral("/data");
    if (scratch.contains(QLatin1Char(':')) || !QDir().mkpath(data)
            || !QDir().mkpath(scratch + QLatin1Char('/') + dexDir)) {
        *error = QStringLiteral("invalid dex2oat work directory: %1").arg(scratch);
        return false;
    }
    // Match apk::prepare_dex_cache: selected APK order, then ZIP central directory order.
    QSet<QString> seen;
    bool otherDex = false;
    for (int i = 0; i < apks.size(); ++i) {
        for (const Apk::ZipEntry &entry : apks[i]->entries()) {
            if (!isAppDex(entry.name)) {
                otherDex |= entry.name.endsWith(QLatin1String(".dex"));
                continue;
            }
            const QString stem = QStringLiteral("%1-").arg(i, 3, 10, QLatin1Char('0')) + entry.name.left(entry.name.size() - 4);
            // A preceding nonstandard DEX would change the PCL context at launch.
            if (otherDex || seen.contains(stem) || !entry.uncompressedSize || entry.uncompressedSize > 512ULL * 1024 * 1024) {
                *error = QStringLiteral("unsupported DEX layout for AOT: %1").arg(entry.name);
                return false;
            }
            seen.insert(stem);
            QFile out(scratch + QLatin1Char('/') + dexDir + stem + QStringLiteral(".dex"));
            quint64 written = 0;
            if (!out.open(QIODevice::WriteOnly) || !apks[i]->copyEntry(entry, &out, &written, error)
                    || !out.flush() || !out.setPermissions(QFile::ReadOwner)) {
                if (error->isEmpty())
                    *error = out.errorString();
                return false;
            }
            pairs->append({i, stem});
        }
    }
    if (pairs->isEmpty()) {
        *error = QStringLiteral("no classes*.dex to compile");
        return false;
    }
    progress(QStringLiteral("dex2oat"), QStringLiteral("Preparing ART boot class path"), 0, pairs->size());
    QStringList boot, locations;
    if (!prepareBoot(tpl, tools, scratch, &boot, &locations, error))
        return false;
    const QString system = scratch + QStringLiteral("/system");
    QProcessEnvironment env;
    env.insert(QStringLiteral("LD_LIBRARY_PATH"), tools + QStringLiteral("/lib"));
    env.insert(QStringLiteral("ANDROID_ROOT"), system);
    env.insert(QStringLiteral("ANDROID_DATA"), data);
    for (const QString &module : {QStringLiteral("art"), QStringLiteral("runtime"),
                                  QStringLiteral("i18n"), QStringLiteral("tzdata")})
        env.insert(QStringLiteral("ANDROID_%1_ROOT").arg(module.toUpper()), system + QStringLiteral("/apex/com.android.") + module);

    int jobs = requestedJobs ? qMin(requestedJobs, maxAotJobs()) : defaultAotJobs();
    QStringList context;
    int done = 0;
    for (const AotPair &pair : *pairs) {
        const QString dex = dexDir + pair.stem + QStringLiteral(".dex");
        const QString base = scratch + QLatin1Char('/') + pair.stem;
        // Same imageless CC profile and hosted system PCL parent as tools/aot-compile-apk.sh.
        const QStringList args = {
            tools + "/dex2oat", "--instruction-set=" + aotIsa(), "--instruction-set-variant=generic",
            "--compiler-filter=speed", "--copy-dex-files=false", "--no-generate-build-id",
            "--avoid-storing-invocation", "--dex-file=" + scratch + '/' + dex, "--dex-location=" + dex,
            "--boot-image=/apex/com.android.art/javalib/" + aotIsa() + "/boot.art",
            "--oat-file=" + base + ".odex", "--output-vdex=" + base + ".vdex",
            "--class-loader-context=PCL[" + context.join(':') + "];PCL[]", "--classpath-dir=" + scratch,
            "--android-root=" + system, "--runtime-arg", "-Xbootclasspath:" + boot.join(':'),
            "--runtime-arg", "-Xbootclasspath-locations:" + locations.join(':'),
            "--runtime-arg", "-Xms512m", "--runtime-arg", "-Xmx768m"
        };
        for (;;) {
            const QString threads = QStringLiteral("-j%1").arg(jobs);
            progress(QStringLiteral("dex2oat"), pair.stem + QLatin1Char(' ') + threads, done, pairs->size());
            CompilerProcess compiler;
            compiler.setProcessEnvironment(env);
            compiler.setWorkingDirectory(scratch);
            compiler.setProcessChannelMode(QProcess::MergedChannels);
            compiler.start(tools + QStringLiteral("/ld-android.so"), QStringList(args) << threads);
            const bool finished = compiler.waitForStarted() && compiler.waitForFinished(-1);
            if (finished && compiler.exitStatus() == QProcess::NormalExit && compiler.exitCode() == 0)
                break;
            // Some ARM32 ART builds crash on large DEX with multiple threads.
            // In auto mode retry this DEX once, then stay serial for this APK.
            if (finished && !requestedJobs && jobs > 1 && compiler.exitStatus() == QProcess::CrashExit) {
                jobs = 1;
                QFile::remove(base + QStringLiteral(".odex"));
                QFile::remove(base + QStringLiteral(".vdex"));
                continue;
            }
            *error = QStringLiteral("dex2oat failed for %1 %2 (exit %3): %4")
                .arg(pair.stem, threads).arg(compiler.exitCode()).arg(!finished
                    ? compiler.errorString() : QString::fromUtf8(compiler.readAll().right(4096)));
            return false;
        }
        QFile oat(base + QStringLiteral(".odex")), vdex(base + QStringLiteral(".vdex"));
        if (!oat.open(QIODevice::ReadOnly) || !vdex.open(QIODevice::ReadOnly)
                || oat.read(4) != "\177ELF" || vdex.read(4) != "vdex") {
            *error = QStringLiteral("missing or invalid dex2oat output for %1").arg(pair.stem);
            return false;
        }
        context.append(dex);
        progress(QStringLiteral("dex2oat"), pair.stem, ++done, pairs->size());
    }
    return true;
}

} // namespace Packager
