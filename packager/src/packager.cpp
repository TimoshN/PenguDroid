/*
 * The packaging pipeline. See packager.h.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "packager.h"
#include "apkinfo.h"
#include "aot.h"
#include "packager-version.h"
#include "releasehistory.h"
#include "rpmwriter.h"
#include "zipreader.h"

#include <QBuffer>
#include <QCoreApplication>
#include <QCryptographicHash>
#include <QDateTime>
#include <QDir>
#include <QDirIterator>
#include <QFile>
#include <QFileInfo>
#include <QImageReader>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLockFile>
#include <QProcess>
#include <QRegularExpression>
#include <QSet>
#include <QStandardPaths>
#include <QSysInfo>
#include <QTemporaryDir>
#include <QVector>

#include <algorithm>
#include <limits>
#include <memory>
#include <vector>

namespace Packager {

using namespace Apk;
using namespace Rpm;

const char *const kVersion = PENGUDROID_PACKAGER_VERSION;
const char *const kPackageName = "io.github.denizomer10.PenguDroidPackager";

namespace {

const int kChunk = 256 * 1024;
const int kIconSizes[] = {86, 108, 128, 172};
const int kIconPreviewSize = 256;
const char *const kWebViewApk = "system/product/app/webview/webview.apk";
const char *const kWebViewApkLibraries[] = {"libwebviewchromium.so", "libcrashpad_handler_trampoline.so"};
const char *const kWebViewPlatformLibraries[] = {"libwebviewchromium_plat_support.so", "libwebviewchromium_loader.so"};
const qint64 kMaxNativeLibrary = 512 << 20;

QString webViewLibPath(const char *library)
{
    return QStringLiteral("webview/lib/") + QLatin1String(library);
}

QString webViewZipPath(const char *library)
{
    return QStringLiteral("lib/") + hostAbi() + QLatin1Char('/') + QLatin1String(library);
}

FileSource looseFile(const QString &path)
{
    const QFileInfo file(path);
    return {path, 0, file.isFile() ? file.size() : -1};
}

QByteArray readPrefix(const FileSource &source, qint64 limit)
{
    QFile file(source.path);
    if (source.size < 0 || !file.open(QIODevice::ReadOnly) || !file.seek(source.offset))
        return {};
    return file.read(qMin(source.size, limit));
}

bool hasFile(const QString &path)
{
    const QFileInfo file(path);
    return file.isFile() && file.size() > 0;
}

/** Forwards writes to a sink while hashing them. */
class HashingSink : public QIODevice
{
    Q_OBJECT
public:
    HashingSink(QIODevice *sink, QCryptographicHash::Algorithm algorithm, QObject *parent = nullptr)
        : QIODevice(parent)
        , m_sink(sink)
        , m_hash(algorithm)
    {
        setOpenMode(QIODevice::WriteOnly | QIODevice::Unbuffered);
    }
    QByteArray result() { return m_hash.result(); }
    qint64 bytesWrittenTotal() const { return m_total; }

protected:
    qint64 readData(char *, qint64) override { return -1; }
    qint64 writeData(const char *data, qint64 len) override
    {
        qint64 written = 0;
        while (written < len) {
            const qint64 n = m_sink->write(data + written, len - written);
            if (n < 0)
                return -1;
            if (n == 0)
                break;
            m_hash.addData(QByteArray(data + written, int(n)));
            written += n;
        }
        m_total += written;
        return written;
    }
    bool isSequential() const override { return true; }

private:
    QIODevice *m_sink;
    QCryptographicHash m_hash;
    qint64 m_total = 0;
};

bool removeDir(const QString &path, QString *error)
{
    if (!QDir(path).exists())
        return true;
    if (!QDir(path).removeRecursively()) {
        *error = QStringLiteral("cannot remove %1").arg(path);
        return false;
    }
    return true;
}

bool writeFile(const QString &path, const QByteArray &bytes, QString *error)
{
    QDir().mkpath(QFileInfo(path).path());
    QFile file(path);
    if (!file.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
        *error = QStringLiteral("cannot write %1: %2").arg(path, file.errorString());
        return false;
    }
    if (file.write(bytes) != bytes.size()) {
        *error = QStringLiteral("cannot write %1: %2").arg(path, file.errorString());
        return false;
    }
    file.close();
    return true;
}

/** All members below a template directory, parents before children. */
struct TreeEntry {
    QString relativePath;
    FileSource source;
    bool isDir;
};

QVector<TreeEntry> templateTree(const Template &tpl, const QString &dir, QString *error)
{
    QVector<TreeEntry> out;
    if (!tpl.archivePath.isEmpty()) {
        const QString prefix = dir + QLatin1Char('/');
        for (auto it = tpl.archiveMembers.lowerBound(prefix); it != tpl.archiveMembers.cend()
                && it.key().startsWith(prefix); ++it) {
            out.append(TreeEntry{it.key().mid(prefix.size()),
                                 {tpl.archivePath, it->offset, it->size}, it->isDir});
        }
        return out;
    }
    const QString root = tpl.root + QStringLiteral("/template/") + dir;
    QDirIterator it(root, QDir::AllEntries | QDir::NoDotAndDotDot | QDir::System, QDirIterator::Subdirectories);
    while (it.hasNext()) {
        it.next();
        QFileInfo info = it.fileInfo();
        if (info.isSymLink()) {
            const QString target = info.canonicalFilePath();
            if (target.isEmpty()) {
                *error = QStringLiteral("dangling symlink %1").arg(info.filePath());
                return {};
            }
            info = QFileInfo(target);
        }
        if (!info.isFile() && !info.isDir()) {
            *error = QStringLiteral("not a regular template file: %1").arg(it.filePath());
            return {};
        }
        out.append(TreeEntry{QDir(root).relativeFilePath(it.filePath()), looseFile(info.absoluteFilePath()), info.isDir()});
    }
    std::sort(out.begin(), out.end(), [](const TreeEntry &a, const TreeEntry &b) {
        return a.relativePath < b.relativePath;
    });
    return out;
}

qint64 treeSize(const QVector<TreeEntry> &entries)
{
    qint64 total = 0;
    for (const TreeEntry &entry : entries)
        if (!entry.isDir)
            total += entry.source.size;
    return total;
}

} // namespace

// ---------------------------------------------------------------------------
// Paths and names
// ---------------------------------------------------------------------------

QString deviceArch()
{
    // The userland architecture decides, not the kernel: armv7hl Aurora images
    // also run on 64-bit kernels, where uname() reports aarch64. The packager
    // itself is built for the userland it runs on, so its build architecture
    // is the right source; the generated packages share it.
    QString cpu = QSysInfo::buildCpuArchitecture();
    if (cpu.isEmpty() || cpu == QLatin1String("unknown"))
        cpu = QSysInfo::currentCpuArchitecture();
    if (cpu == QLatin1String("arm64"))
        return QStringLiteral("aarch64");
    if (cpu == QLatin1String("arm"))
        return QStringLiteral("armv7hl");
    if (cpu == QLatin1String("x86_64"))
        return QStringLiteral("x86_64");
    if (cpu == QLatin1String("i386") || cpu == QLatin1String("i486") || cpu == QLatin1String("i586")
        || cpu == QLatin1String("i686"))
        return QStringLiteral("i486");
    return cpu;
}

QString hostAbi()
{
    const QString arch = deviceArch();
    if (arch == QLatin1String("aarch64"))
        return QStringLiteral("arm64-v8a");
    if (arch == QLatin1String("armv7hl"))
        return QStringLiteral("armeabi-v7a");
    if (arch == QLatin1String("x86_64"))
        return QStringLiteral("x86_64");
    return QStringLiteral("x86");
}

QString defaultOutputDir()
{
    return QStandardPaths::writableLocation(QStandardPaths::DocumentsLocation) + QStringLiteral("/PenguDroid");
}

QString outputDirFor(const QString &androidPackage)
{
    return QDir(defaultOutputDir()).filePath(apkStorageName(androidPackage));
}

QString defaultTemplateRoot()
{
    // Inside the application sandbox the package data lives below /opt/app;
    // outside it (ssh, developer shell) the RPM install path is visible.
    const QString packaged = QStringLiteral("/opt/app/%1/current/data").arg(QLatin1String(kPackageName));
    if (QFileInfo::exists(packaged + QStringLiteral("/template.tar"))
            || QFileInfo::exists(packaged + QStringLiteral("/template")))
        return packaged;
    return QStringLiteral("/usr/share/%1").arg(QLatin1String(kPackageName));
}

QString defaultWorkDir()
{
    // CacheLocation is only defined once the application name is set; the
    // `--tool` child process and ssh runs may not have it.
    QString cache = QStandardPaths::writableLocation(QStandardPaths::CacheLocation);
    if (cache.isEmpty() || !QDir::home().exists())
        cache = QDir::home().filePath(QStringLiteral(".cache/io.github.denizomer10/PenguDroidPackager"));
    return cache + QStringLiteral("/packager");
}

bool validatePackageId(const QString &id, QString *error)
{
    static const QRegularExpression pattern(
        QStringLiteral("\\A[A-Za-z][A-Za-z0-9_]*(?:\\.[A-Za-z][A-Za-z0-9_]*){2,}\\z"));
    if (id.size() > 80) {
        *error = QStringLiteral("Aurora package id cannot exceed 80 characters");
        return false;
    }
    if (!pattern.match(id).hasMatch()) {
        *error = QStringLiteral(
                     "package id must look like ru.example.My_App: Latin letters, digits and underscores, "
                     "at least three dot-separated parts, each starting with a letter");
        return false;
    }
    // Sailjail accepts capitals in ApplicationName, but not in OrganizationName.
    const QString organization = id.left(id.lastIndexOf(QLatin1Char('.')));
    if (organization != organization.toLower()) {
        *error = QStringLiteral("the organization part of an Aurora package ID must be lowercase");
        return false;
    }
    if (id.section(QLatin1Char('.'), -1).compare(QLatin1String("AndroidApp"), Qt::CaseInsensitive) == 0) {
        *error = QStringLiteral("AndroidApp is a reserved placeholder; choose a unique package id");
        return false;
    }
    return true;
}

QString packageIdFromApk(const QString &androidPackage)
{
    if (androidPackage.isEmpty())
        return {};
    // Put APK-backed RPMs in our namespace so an Android manifest cannot
    // accidentally select an unrelated system package as an update target.
    const QString prefix = QStringLiteral("io.github.denizomer10.");
    const QString digestNamespace = QStringLiteral("apkid.");
    static const QRegularExpression manifestPattern(
        QStringLiteral("\\A[A-Za-z][A-Za-z0-9_]*(?:\\.[A-Za-z][A-Za-z0-9_]*)+\\z"));
    if (androidPackage.size() <= 80 - prefix.size() && manifestPattern.match(androidPackage).hasMatch()) {
        QString flat = androidPackage;
        // Put the entire Android ID in ApplicationName: case is then legal.
        // Escape a literal underscore before turning dots into underscores.
        // Segments start with a letter, so a run of underscores consists of
        // pairs for literals and, if odd, one final separator.
        flat.replace(QLatin1Char('_'), QStringLiteral("__"));
        flat.replace(QLatin1Char('.'), QLatin1Char('_'));
        const QString candidate = prefix + flat;
        QString error;
        if (validatePackageId(candidate, &error))
            return candidate;
    }

    // Long or unusual manifest IDs still get a bounded, disjoint fallback.
    // Explicit --package can select a legacy RPM ID for an in-place update.
    const QByteArray hash = QCryptographicHash::hash(androidPackage.toUtf8(), QCryptographicHash::Sha256);
    // 192 bits keeps collision resistance while leaving room for the prefix
    // within Sailjail's 80-character package name limit.
    return prefix + digestNamespace + QLatin1Char('h') + QString::fromLatin1(hash.toHex().left(48));
}

QString sanitizeVersion(const QString &versionName, quint64 versionCode)
{
    QString digits;
    bool lastDot = true;
    for (const QChar c : versionName) {
        if (c.isDigit()) {
            digits.append(c);
            lastDot = false;
        } else if (!lastDot && c != QChar::Null && !digits.isEmpty()) {
            digits.append(QLatin1Char('.'));
            lastDot = true;
        }
    }
    while (digits.endsWith(QLatin1Char('.')))
        digits.chop(1);
    static const QRegularExpression pattern(QStringLiteral("^\\d+(\\.\\d+){0,2}$"));
    if (pattern.match(digits).hasMatch() && digits.size() <= 20)
        return digits;
    return QString::number(versionCode > 0 ? versionCode : 1);
}

QString sanitizeRelease(const QString &release)
{
    QString out;
    for (const QChar c : release)
        if (c.isDigit() || c == QLatin1Char('.') || c == QLatin1Char('_'))
            out.append(c);
    return out.isEmpty() ? QStringLiteral("1") : out;
}

QString orientationFromAndroid(qint32 screenOrientation)
{
    switch (screenOrientation) {
    case 0: // landscape
    case 6: // sensorLandscape
    case 8: // reverseLandscape
    case 10: // userLandscape
        return QStringLiteral("Landscape");
    case 1: // portrait
    case 7: // sensorPortrait
    case 9: // reversePortrait
    case 11: // userPortrait
    case 14: // locked
        return QStringLiteral("Portrait");
    default:
        return QStringLiteral("All");
    }
}

// ---------------------------------------------------------------------------
// Template
// ---------------------------------------------------------------------------

Template Template::discover(const QString &root)
{
    Template t;
    t.root = root;
    t.runtimeName = deviceArch() == QLatin1String("armv7hl") ? QStringLiteral("android17-arm")
                                                              : QStringLiteral("android17-arm64");
    t.pengudroidBinary = root + QStringLiteral("/template/pengudroid");
    t.qtHostBinary = root + QStringLiteral("/template/qt-host");
    t.licenseFile = root + QStringLiteral("/template/LICENSE");
    t.libDir = root + QStringLiteral("/template/lib");
    t.runtimeDir = root + QStringLiteral("/template/") + t.runtimePrefix();
    const QString archive = root + QStringLiteral("/template.tar");
    if (QFileInfo::exists(archive)) {
        t.archivePath = archive;
        indexTemplateArchive(archive, &t.archiveMembers, &t.archiveError);
    }
    t.webViewApk = t.archivePath.isEmpty() ? t.runtimeDir + QLatin1Char('/') + QLatin1String(kWebViewApk)
                                         : root + QStringLiteral("/template/webview/webview.apk");
    t.signTool = root + QStringLiteral("/bin/rpmsign-external");
    t.keyFile = root + QStringLiteral("/keys/regular_key.pem");
    t.certFile = root + QStringLiteral("/keys/regular_cert.pem");
    return t;
}

FileSource Template::member(const QString &relativePath) const
{
    if (archivePath.isEmpty())
        return looseFile(root + QStringLiteral("/template/") + relativePath);
    const auto it = archiveMembers.constFind(relativePath);
    if (it == archiveMembers.cend() || it->isDir)
        return {};
    return {archivePath, it->offset, it->size};
}

bool Template::memberDir(const QString &relativePath) const
{
    if (archivePath.isEmpty())
        return QFileInfo(root + QStringLiteral("/template/") + relativePath).isDir();
    const auto it = archiveMembers.constFind(relativePath);
    return it != archiveMembers.cend() && it->isDir;
}

QString Template::runtimePrefix() const
{
    return QStringLiteral("runtime/") + runtimeName;
}

bool Template::validate(QString *error) const
{
    if (!archiveError.isEmpty()) {
        *error = archiveError;
        return false;
    }
    if (!QFileInfo(pengudroidBinary).isFile()) {
        *error = QStringLiteral("PenguDroid binary %1 is missing").arg(pengudroidBinary);
        return false;
    }
    if (!QFileInfo(licenseFile).isFile()) {
        *error = QStringLiteral("license file %1 is missing").arg(licenseFile);
        return false;
    }
    if (!memberDir(QStringLiteral("lib"))) {
        *error = QStringLiteral("library directory %1 is missing").arg(libDir);
        return false;
    }
    if (member(runtimePrefix() + QStringLiteral("/system/framework/framework.jar")).size <= 0) {
        *error = QStringLiteral("Android runtime %1 is incomplete").arg(runtimeDir);
        return false;
    }
    return true;
}

bool Template::webViewPresent() const
{
    if (!hasFile(webViewApk)
            || !memberDir(runtimePrefix() + QStringLiteral("/system/product/app/webview")))
        return false;
    for (const char *library : kWebViewPlatformLibraries) {
        if (member(webViewLibPath(library)).size <= 0)
            return false;
    }
    ZipReader provider;
    for (const char *library : kWebViewApkLibraries) {
        if (member(webViewLibPath(library)).size > 0) // legacy loose template
            continue;
        QString error;
        if (!provider.isOpen() && !provider.open(webViewApk, &error))
            return false;
        const ZipEntry *entry = provider.entry(webViewZipPath(library));
        if (!entry || !entry->uncompressedSize || entry->uncompressedSize > quint64(kMaxNativeLibrary))
            return false;
    }
    return true;
}

Codec2Profile Template::codec2Profile() const
{
    const auto present = [this](const char *name) {
        return member(QStringLiteral("lib/") + QLatin1String(name)).size > 0;
    };
    for (const char *name : {"libcodec2_hidl@1.0.so", "libcodec2_soft_common.so",
                             "libcodec2_soft_avcdec.so", "libcodec2_soft_aacdec.so"}) {
        if (!present(name))
            return Codec2Profile::Disabled;
    }
    const bool encoders = present("libcodec2_soft_avcenc.so") && present("libcodec2_soft_aacenc.so");
    if (deviceArch() == QLatin1String("armv7hl")) {
        // The ARM32 GSI lacks these factories. Require the source-built
        // bridge, not just DSOs with the same names in a custom template.
        if (!present("libFraunhoferAAC.so")
                || !readPrefix(member(QStringLiteral("lib/libcodec2_soft_avcdec.so")), 128 * 1024)
                       .contains("pengudroid_avc_armv7_bridge_v1"))
            return Codec2Profile::Disabled;
        const QByteArray symbols = readPrefix(member(QStringLiteral("lib/libcodec2_hidl@1.0.so")), 128 * 1024);
        for (const char *symbol : {"pengudroid_codec2_arm32_store", "pengudroid_codec2_arm32_allocate",
                                   "pengudroid_codec2_arm32_import", "PENGUDROID_CODEC2_AAC"}) {
            if (!symbols.contains(symbol))
                return Codec2Profile::Disabled;
        }
        return encoders && symbols.contains("pengudroid_codec2_arm32_recording_ready")
            ? Codec2Profile::Recording : Codec2Profile::Playback;
    }
    return deviceArch() == QLatin1String("aarch64") && encoders && present("libcodec2_soft_opusdec.so")
        ? Codec2Profile::Recording : Codec2Profile::Disabled;
}

QJsonObject Template::toJson() const
{
    QJsonObject out;
    out.insert(QStringLiteral("root"), root);
    out.insert(QStringLiteral("pengudroidBinary"), pengudroidBinary);
    out.insert(QStringLiteral("pengudroidBinaryPresent"), QFileInfo::exists(pengudroidBinary));
    for (const QString &field : {QStringLiteral("version"), QStringLiteral("profile")}) {
        const auto source = looseFile(root + QStringLiteral("/template/") + field);
        out.insert(field == QLatin1String("version") ? QStringLiteral("runtimeVersion") : QStringLiteral("runtimeProfile"),
                   QString::fromUtf8(readPrefix(source, 64)).trimmed());
    }
    out.insert(QStringLiteral("aotAvailable"), hasDex2oat(*this));
    out.insert(QStringLiteral("aotMaxJobs"), maxAotJobs());
    out.insert(QStringLiteral("aotDefaultJobs"), defaultAotJobs());
    out.insert(QStringLiteral("qtHostPresent"), hasFile(qtHostBinary));
    out.insert(QStringLiteral("webViewPresent"), webViewPresent());
    out.insert(QStringLiteral("auroraWebViewPresent"), hasFile(qtHostBinary + QStringLiteral("-aurora")));
    const Codec2Profile profile = codec2Profile();
    out.insert(QStringLiteral("codec2Available"), profile != Codec2Profile::Disabled);
    out.insert(QStringLiteral("recordingAvailable"), profile == Codec2Profile::Recording);
    out.insert(QStringLiteral("libDir"), libDir);
    out.insert(QStringLiteral("libDirPresent"), memberDir(QStringLiteral("lib")));
    out.insert(QStringLiteral("runtimeDir"), runtimeDir);
    out.insert(QStringLiteral("runtimePresent"),
               member(runtimePrefix() + QStringLiteral("/system/framework/framework.jar")).size > 0);
    out.insert(QStringLiteral("archivePath"), archivePath);
    out.insert(QStringLiteral("archiveError"), archiveError);
    out.insert(QStringLiteral("licensePresent"), QFileInfo::exists(licenseFile));
    out.insert(QStringLiteral("signTool"), signTool);
    out.insert(QStringLiteral("signToolPresent"), QFileInfo::exists(signTool));
    out.insert(QStringLiteral("keyPresent"), QFileInfo::exists(keyFile));
    out.insert(QStringLiteral("certPresent"), QFileInfo::exists(certFile));
    out.insert(QStringLiteral("arch"), deviceArch());
    out.insert(QStringLiteral("hostAbi"), hostAbi());
    out.insert(QStringLiteral("version"), QString::fromLatin1(kVersion));
    return out;
}

// ---------------------------------------------------------------------------
// Analyze
// ---------------------------------------------------------------------------

QJsonObject AnalyzeResult::toJson() const
{
    QJsonObject out;
    out.insert(QStringLiteral("ok"), ok);
    out.insert(QStringLiteral("error"), error);
    out.insert(QStringLiteral("path"), path);
    out.insert(QStringLiteral("size"), double(size));
    out.insert(QStringLiteral("androidPackage"), androidPackage);
    out.insert(QStringLiteral("label"), label);
    out.insert(QStringLiteral("versionName"), versionName);
    out.insert(QStringLiteral("versionCode"), QString::number(versionCode));
    out.insert(QStringLiteral("minSdk"), int(minSdk));
    out.insert(QStringLiteral("targetSdk"), int(targetSdk));
    out.insert(QStringLiteral("mainActivity"), mainActivity);
    out.insert(QStringLiteral("orientation"), orientation);
    out.insert(QStringLiteral("abis"), QJsonArray::fromStringList(abis));
    out.insert(QStringLiteral("nativeLibs"), QJsonArray::fromStringList(nativeLibs));
    out.insert(QStringLiteral("nativeLibCount"), nativeLibs.size());
    out.insert(QStringLiteral("hostAbi"), hostAbi);
    out.insert(QStringLiteral("hostAbiPresent"), hostAbiPresent);
    out.insert(QStringLiteral("permissions"), QJsonArray::fromStringList(permissions));
    out.insert(QStringLiteral("suggestedPermissions"), QJsonArray::fromStringList(suggestedPermissions));
    out.insert(QStringLiteral("iconSource"), iconSource);
    out.insert(QStringLiteral("iconPreview"), iconPreview);
    out.insert(QStringLiteral("suggestedPackage"), suggestedPackage);
    out.insert(QStringLiteral("suggestedVersion"), suggestedVersion);
    out.insert(QStringLiteral("suggestedRelease"), suggestedRelease);
    out.insert(QStringLiteral("outputSubdirectory"), apkStorageName(androidPackage));
    out.insert(QStringLiteral("dexCount"), dexCount);
    out.insert(QStringLiteral("entryCount"), entryCount);
    out.insert(QStringLiteral("splitCount"), splitCount);
    return out;
}

namespace {

struct AppApk {
    ZipReader zip;
    Manifest manifest;
    QStringList abis;

    bool open(const QString &path, QString *error)
    {
        if (!zip.open(path, error))
            return false;
        const QByteArray xml = zip.readNamed(QStringLiteral("AndroidManifest.xml"), 16 << 20, error);
        if (xml.isEmpty() || !manifest.parse(xml, error))
            return false;
        for (const ZipEntry &entry : zip.entriesWithPrefix(QStringLiteral("lib/"))) {
            const QStringList parts = entry.name.split(QLatin1Char('/'));
            if (parts.size() == 3 && parts.at(2).endsWith(QLatin1String(".so")) && !abis.contains(parts.at(1)))
                abis.append(parts.at(1));
        }
        return true;
    }
};

// Keep each signed APK intact. Only the packaging worker needs writable ZIP
// scratch; installed applications read the RPM's base and split files in place.
struct AppInput {
    std::unique_ptr<QTemporaryDir> scratch;
    std::unique_ptr<AppApk> base;
    std::vector<std::unique_ptr<AppApk>> splits;
    QStringList abis;
    QStringList permissions;
    bool bundle = false;

    bool open(const QString &path, const QString &workDir, QString *error)
    {
        auto fail = [&](const QString &message) {
            *error = QStringLiteral("%1: %2").arg(QFileInfo(path).fileName(), message);
            return false;
        };
        bundle = path.endsWith(QLatin1String(".xapk"), Qt::CaseInsensitive);
        if (!bundle) {
            base.reset(new AppApk);
            if (!base->open(path, error))
                return false;
            if (!base->manifest.splitName.isEmpty())
                return fail(QStringLiteral("this is a split APK; select the complete XAPK"));
        } else {
            ZipReader wrapper;
            if (!wrapper.open(path, error))
                return false;
            QList<ZipEntry> members;
            QSet<QString> paths;
            for (const ZipEntry &entry : wrapper.entries()) {
                if (entry.isDir())
                    continue;
                if (entry.name.endsWith(QLatin1String(".obb"), Qt::CaseInsensitive))
                    return fail(QStringLiteral("XAPK with separate OBB data is not supported"));
                if (!entry.name.endsWith(QLatin1String(".apk"), Qt::CaseInsensitive))
                    continue;
                if (paths.contains(entry.name) || entry.uncompressedSize == 0
                        || entry.uncompressedSize > std::numeric_limits<quint32>::max())
                    return fail(QStringLiteral("invalid APK member: %1").arg(entry.name));
                paths.insert(entry.name);
                members.append(entry);
            }
            if (members.isEmpty() || members.size() > 256)
                return fail(QStringLiteral("expected between 1 and 256 APK members"));
            scratch.reset(new QTemporaryDir(QDir(workDir).absoluteFilePath(QStringLiteral("xapk-XXXXXX"))));
            if (!scratch->isValid())
                return fail(scratch->errorString());
            QSet<QString> splitNames;
            for (int i = 0; i < members.size(); ++i) {
                const ZipEntry &entry = members.at(i);
                QFile file(scratch->path() + QStringLiteral("/%1.apk").arg(i));
                if (!file.open(QIODevice::WriteOnly))
                    return fail(file.errorString());
                quint64 written = 0;
                if (!wrapper.copyEntry(entry, &file, &written, error))
                    return false;
                if (!file.flush())
                    return fail(file.errorString());
                file.close();
                std::unique_ptr<AppApk> apk(new AppApk);
                if (!apk->open(file.fileName(), error))
                    return fail(QStringLiteral("%1: %2").arg(entry.name, *error));
                const QString split = apk->manifest.splitName;
                if (split.isEmpty()) {
                    if (base)
                        return fail(QStringLiteral("more than one base APK"));
                    base = std::move(apk);
                } else {
                    if (splitNames.contains(split))
                        return fail(QStringLiteral("duplicate split: %1").arg(split));
                    splitNames.insert(split);
                    splits.push_back(std::move(apk));
                }
            }
            if (!base)
                return fail(QStringLiteral("no base APK (all manifests declare a split)"));
            for (const auto &split : splits) {
                if (split->manifest.package != base->manifest.package
                        || split->manifest.versionCode != base->manifest.versionCode)
                    return fail(QStringLiteral("split %1 does not match the base package and version")
                                .arg(split->manifest.splitName));
            }
            std::sort(splits.begin(), splits.end(), [](const auto &left, const auto &right) {
                return left->manifest.splitName < right->manifest.splitName;
            });
        }
        abis = base->abis;
        permissions = base->manifest.permissions;
        for (const auto &split : splits) {
            abis.append(split->abis);
            if (split->abis.isEmpty() || split->abis.contains(hostAbi()))
                permissions.append(split->manifest.permissions);
        }
        abis.removeDuplicates();
        abis.sort();
        permissions.removeDuplicates();
        return true;
    }

    QList<AppApk *> selectedApks(const QString &abi) const
    {
        QList<AppApk *> selected{base.get()};
        for (const auto &split : splits) {
            if (split->abis.isEmpty() || split->abis.contains(abi))
                selected.append(split.get());
        }
        return selected;
    }
};

} // namespace

bool analyze(const QString &apkPath, const QString &workDirIn, AnalyzeResult *result,
             const LogCallback &log, QString *error)
{
    // The GUI passes its work directory explicitly; command line runs fall
    // back to the default one.
    const QString workDir = workDirIn.isEmpty() ? defaultWorkDir() : workDirIn;
    if (!QDir().mkpath(workDir + QStringLiteral("/analyze"))) {
        *error = QStringLiteral("cannot create %1/analyze").arg(workDir);
        return false;
    }
    AppInput input;
    if (!input.open(apkPath, workDir + QStringLiteral("/analyze"), error))
        return false;
    ZipReader &zip = input.base->zip;
    const Manifest &manifest = input.base->manifest;
    AnalyzeResult r;
    r.path = apkPath;
    r.size = QFileInfo(apkPath).size();
    r.splitCount = int(input.splits.size());
    r.hostAbi = hostAbi();
    ResourceTable table;
    table.parse(zip.readNamed(QStringLiteral("resources.arsc"), 256 << 20, nullptr), nullptr);
    r.androidPackage = manifest.package;
    r.label = manifest.resolvedLabel(&table);
    if (r.label.isEmpty())
        r.label = manifest.package;
    r.versionName = manifest.versionName;
    r.versionCode = manifest.versionCode;
    r.minSdk = manifest.minSdk;
    r.targetSdk = manifest.targetSdk;
    r.orientation = QStringLiteral("All");
    if (const ActivityInfo *launcher = manifest.launcherActivity()) {
        r.mainActivity = launcher->name;
        r.orientation = orientationFromAndroid(launcher->screenOrientation);
    }
    const QString nativePrefix = QStringLiteral("lib/") + r.hostAbi + QLatin1Char('/');
    for (AppApk *apk : input.selectedApks(r.hostAbi)) {
        r.entryCount += apk->zip.entries().size();
        for (const ZipEntry &entry : apk->zip.entries())
            if (isAppDex(entry.name))
                ++r.dexCount;
        for (const ZipEntry &entry : apk->zip.entriesWithPrefix(nativePrefix)) {
            const QString name = entry.name.mid(nativePrefix.size());
            if (!name.contains(QLatin1Char('/')) && name.endsWith(QLatin1String(".so")))
                r.nativeLibs.append(name);
        }
    }
    r.nativeLibs.removeDuplicates();
    r.abis = input.abis;
    r.hostAbiPresent = r.abis.isEmpty() || r.abis.contains(r.hostAbi);
    r.permissions = input.permissions;
    r.suggestedPermissions = suggestedPermissions(input.permissions);
    r.suggestedPackage = packageIdFromApk(r.androidPackage);
    r.suggestedVersion = sanitizeVersion(r.versionName, r.versionCode);
    quint64 last = 0;
    if (!readLastRelease(releaseHistoryPath(r.androidPackage), &last, error))
        return false;
    last = qMax(last, highestExistingRelease(r.suggestedPackage, defaultOutputDir(), outputDirFor(r.androidPackage)));
    if (last < std::numeric_limits<quint64>::max())
        r.suggestedRelease = QString::number(last + 1);

    IconRenderer renderer(zip, &table);
    IconSource source;
    QString iconError;
    renderer.select(manifest, &source, &iconError);
    if (!iconError.isEmpty())
        log(iconError);
    r.iconSource = source.toString();
    QByteArray preview;
    QString renderError;
    if (!renderer.render(source, kIconPreviewSize, &preview, &renderError)) {
        *error = QStringLiteral("cannot render the launcher icon: %1").arg(renderError);
        return false;
    }
    const QString previewPath = workDir + QStringLiteral("/analyze/") + apkStorageName(manifest.package)
                                + QStringLiteral("/icon-preview.png");
    if (!writeFile(previewPath, preview, error))
        return false;
    r.iconPreview = previewPath;
    r.ok = true;
    *result = r;
    return true;
}

// ---------------------------------------------------------------------------
// BuildConfig
// ---------------------------------------------------------------------------

QStringList jsonArrayToStringList(const QJsonValue &value)
{
    QStringList out;
    if (value.isArray())
        for (const QJsonValue &v : value.toArray())
            out.append(v.toString());
    return out;
}

BuildConfig BuildConfig::fromJson(const QJsonObject &json)
{
    BuildConfig c;
    auto s = [&](const char *key) { return json.value(QLatin1String(key)).toString(); };
    c.apkPath = s("apkPath");
    c.package = s("package");
    c.displayName = s("displayName");
    c.version = s("version");
    c.release = s("release");
    c.summary = s("summary");
    c.license = s("license");
    c.url = s("url");
    c.categories = jsonArrayToStringList(json.value(QStringLiteral("categories")));
    c.orientation = s("orientation");
    c.iconMode = s("iconMode");
    c.permissions = jsonArrayToStringList(json.value(QStringLiteral("permissions")));
    c.customIconPath = s("customIconPath");
    c.outputDir = s("outputDir");
    c.templateRoot = s("templateRoot");
    c.workDir = s("workDir");
    c.gzipLevel = json.value(QStringLiteral("gzipLevel")).toInt(c.gzipLevel);
    c.standalone = json.value(QStringLiteral("standalone")).toBool(false);
    c.aot = json.value(QStringLiteral("aot")).toBool();
    if (json.contains(QStringLiteral("aotJobs")))
        c.aotJobs = json.value(QStringLiteral("aotJobs")).toInt(-1);
    c.webView = json.value(QStringLiteral("webView")).toBool(true);
    c.auroraWebView = json.value(QStringLiteral("auroraWebView")).toBool(false);
    c.sign = json.value(QStringLiteral("sign")).toBool(true);
    c.verify = json.value(QStringLiteral("verify")).toBool(true);
    c.keyFile = s("keyFile");
    c.certFile = s("certFile");
    return c;
}

QString BuildConfig::applicationName() const
{
    return package.section(QLatin1Char('.'), -1);
}

QString BuildConfig::organizationName() const
{
    const int cut = package.lastIndexOf(QLatin1Char('.'));
    return cut > 0 ? package.left(cut) : QString();
}

QString BuildConfig::apkFileName() const
{
    QString name = applicationName();
    if (!name.isEmpty())
        name[0] = name.at(0).toLower();
    return name + QStringLiteral(".apk");
}

bool BuildConfig::validate(QString *error) const
{
    if (apkPath.isEmpty() || !QFileInfo::exists(apkPath)) {
        *error = QStringLiteral("APK %1 does not exist").arg(apkPath);
        return false;
    }
    if (!validatePackageId(package, error))
        return false;
    static const QRegularExpression versionPattern(QStringLiteral("^\\d+(\\.\\d+){0,2}$"));
    if (version.isEmpty() || version.size() > 20 || !versionPattern.match(version).hasMatch()) {
        *error = QStringLiteral("version must be X, X.Y or X.Y.Z with digits only (1-20 characters)");
        return false;
    }
    if (sanitizeRelease(release).isEmpty()) {
        *error = QStringLiteral("release must contain digits");
        return false;
    }
    if (displayName.trimmed().isEmpty()) {
        *error = QStringLiteral("display name is empty");
        return false;
    }
    if (!orientation.isEmpty() && orientation != QLatin1String("Portrait") && orientation != QLatin1String("Landscape")
        && orientation != QLatin1String("All")) {
        *error = QStringLiteral("orientation must be Portrait, Landscape or All");
        return false;
    }
    static const QRegularExpression permissionName(QStringLiteral("^[A-Za-z][A-Za-z0-9]*$"));
    for (const QString &permission : permissions) {
        if (!permissionName.match(permission.trimmed()).hasMatch()) {
            *error = QStringLiteral("invalid Aurora permission: %1").arg(permission);
            return false;
        }
    }
    if (iconMode != QLatin1String("Scale") && iconMode != QLatin1String("Crop")) {
        *error = QStringLiteral("icon mode must be Scale or Crop");
        return false;
    }
    return true;
}

// ---------------------------------------------------------------------------
// Desktop file
// ---------------------------------------------------------------------------

QString desktopValue(const QString &value)
{
    QString out = value;
    out.replace(QLatin1Char('\n'), QLatin1String("\\n"));
    out.replace(QLatin1Char('\r'), QString());
    return out;
}

QStringList qtLaunchArguments(const QStringList &androidPermissions, const QStringList &auroraPermissions,
                              Codec2Profile profile)
{
    const bool microphone = androidPermissions.contains(QStringLiteral("android.permission.RECORD_AUDIO"))
                         && auroraPermissions.contains(QStringLiteral("Microphone"));
    const bool camera = androidPermissions.contains(QStringLiteral("android.permission.CAMERA"))
                     && auroraPermissions.contains(QStringLiteral("Camera"));
    QStringList flags;
    if (androidPermissions.contains(QStringLiteral("android.permission.MANAGE_OWN_CALLS"))
            && auroraPermissions.contains(QStringLiteral("Call")))
        flags.append(QStringLiteral("--calls"));
    if (profile != Codec2Profile::Disabled)
        flags.append(QStringLiteral("--media-codec2"));
    if (microphone)
        flags.append(QStringLiteral("--microphone"));
    if (androidPermissions.contains(QStringLiteral("android.permission.ACCESS_FINE_LOCATION"))
            && auroraPermissions.contains(QStringLiteral("Location")))
        flags.append(QStringLiteral("--location"));
    if (camera)
        flags.append(profile == Codec2Profile::Recording && microphone
                     ? QStringLiteral("--camera2-video") : QStringLiteral("--camera2-photo"));
    return flags;
}

QString desktopFile(const BuildConfig &config, const QStringList &qtArguments, const QStringList &targets)
{
    QStringList mimeTypes;
    for (const QString &uri : targets) {
        const QString mime = uri.startsWith(QStringLiteral("https://"))
            ? QStringLiteral("x-url-handler/") + uri.mid(8)
            : QStringLiteral("x-scheme-handler/") + uri.section(QLatin1Char(':'), 0, 0);
        if (!mimeTypes.contains(mime))
            mimeTypes.append(mime);
    }
    QStringList permissions;
    for (const QString &permission : config.permissions)
        if (!permission.trimmed().isEmpty())
            permissions.append(permission.trimmed());
    QStringList categories;
    for (const QString &category : config.categories)
        if (!category.trimmed().isEmpty())
            categories.append(category.trimmed());
    QString categoryLine = categories.join(QLatin1Char(';'));
    if (!categoryLine.isEmpty() && !categoryLine.endsWith(QLatin1Char(';')))
        categoryLine += QLatin1Char(';');
    QString summary = config.summary.trimmed().isEmpty() ? config.displayName.trimmed() : config.summary.trimmed();
    QString text;
    text += QStringLiteral("[Desktop Entry]\n");
    text += QStringLiteral("Type=Application\n");
    text += QStringLiteral("X-Nemo-Application-Type=silica-qt5\n");
    text += QStringLiteral("Name=%1\n").arg(desktopValue(config.displayName.trimmed()));
    text += QStringLiteral("GenericName=Android application\n");
    text += QStringLiteral("Comment=%1 through PenguDroid\n").arg(desktopValue(summary));
    if (config.standalone) {
        text += QStringLiteral("Exec=%1 --cli launch %2 --backend art --log %3.launch.log\n")
                    .arg(config.package, config.apkFileName(), config.applicationName());
    } else {
        QStringList command{config.package};
        command.append(qtArguments);
        text += QStringLiteral("Exec=%1\n").arg(command.join(QLatin1Char(' ')));
    }
    text += QStringLiteral("Icon=%1\n").arg(config.package);
    text += QStringLiteral("Terminal=false\n");
    text += QStringLiteral("Categories=%1\n").arg(categoryLine);
    if (!mimeTypes.isEmpty())
        text += QStringLiteral("MimeType=%1;\n").arg(mimeTypes.join(QLatin1Char(';')));
    text += QStringLiteral("X-Nemo-Single-Instance=yes\n");
    text += QStringLiteral("\n[X-Application]\n");
    if (!mimeTypes.isEmpty())
        text += QStringLiteral("Intents=OpenURI;Start\n");
    text += QStringLiteral("Permissions=%1\n").arg(permissions.join(QLatin1Char(';')));
    text += QStringLiteral("OrganizationName=%1\n").arg(config.organizationName());
    text += QStringLiteral("ApplicationName=%1\n").arg(config.applicationName());
    text += QStringLiteral("\n[X-Aurora-Application]\n");
    text += QStringLiteral("Orientation=%1\n").arg(config.orientation.isEmpty() ? QStringLiteral("All") : config.orientation);
    text += QStringLiteral("IconMode=%1\n").arg(config.iconMode);
    return text;
}

// ---------------------------------------------------------------------------
// Process helpers
// ---------------------------------------------------------------------------

QStringList imageReaderFormats()
{
    QStringList out;
    for (const QByteArray &format : QImageReader::supportedImageFormats())
        out.append(QString::fromLatin1(format));
    return out;
}

/** Runs a program that ships without the executable bit (the regular security
 *  profile only allows `/usr/bin/<package>` to be executable) through the
 *  dynamic loader, which maps it regardless of the file mode. */
QStringList commandLine(const QString &program, const QStringList &args)
{
    if (QFileInfo(program).isExecutable())
        return QStringList() << program << args;
    const QString loader = deviceArch() == QLatin1String("armv7hl") ? QStringLiteral("/lib/ld-linux-armhf.so.3")
                                                                    : QStringLiteral("/lib/ld-linux-aarch64.so.1");
    return QStringList() << loader << program << args;
}

bool runProcess(const QString &program, const QStringList &args, const QString &workDir,
                QByteArray *output, QString *error)
{
    QProcess process;
    process.setProcessChannelMode(QProcess::MergedChannels);
    if (!workDir.isEmpty())
        process.setWorkingDirectory(workDir);
    const QStringList command = commandLine(program, args);
    process.start(command.first(), command.mid(1));
    if (!process.waitForStarted(30000)) {
        *error = QStringLiteral("cannot start %1: %2").arg(program, process.errorString());
        return false;
    }
    if (!process.waitForFinished(-1)) {
        *error = QStringLiteral("%1 did not finish: %2").arg(program, process.errorString());
        process.kill();
        return false;
    }
    const QByteArray bytes = process.readAll();
    if (output)
        *output = bytes;
    if (process.exitStatus() != QProcess::NormalExit || process.exitCode() != 0) {
        *error = QStringLiteral("%1 failed (exit %2): %3")
                     .arg(QFileInfo(program).fileName())
                     .arg(process.exitCode())
                     .arg(QString::fromUtf8(bytes).trimmed());
        return false;
    }
    return true;
}

namespace {

bool runRpmSigner(const QString &rpm, const QString &signTool, QStringList args,
                  QByteArray *output, QString *error)
{
    // Some Aurora builds of rpmsign-external lose non-ASCII characters in
    // path arguments (e.g. Documents/PenguDroid/СберБанк). Let QProcess
    // enter the directory and pass only the ASCII RPM filename to the tool.
    const QFileInfo target(rpm);
    args.append(QStringLiteral("./") + target.fileName());
    return runProcess(QFileInfo(signTool).absoluteFilePath(), args, target.absolutePath(), output, error);
}

} // namespace

bool signRpm(const QString &rpm, const QString &signTool, const QString &key, const QString &cert,
             QString *output, QString *error)
{
    if (!QFileInfo::exists(signTool)) {
        *error = QStringLiteral("signing tool %1 is not installed").arg(signTool);
        return false;
    }
    if (!QFileInfo::exists(key) || !QFileInfo::exists(cert)) {
        *error = QStringLiteral("signing key or certificate is missing");
        return false;
    }
    QByteArray bytes;
    if (!runRpmSigner(rpm, signTool,
                      {QStringLiteral("sign"), QStringLiteral("--force"),
                       QStringLiteral("--key"), QFileInfo(key).absoluteFilePath(),
                       QStringLiteral("--cert"), QFileInfo(cert).absoluteFilePath()}, &bytes, error))
        return false;
    if (output)
        *output = QString::fromUtf8(bytes).trimmed();
    return true;
}

bool describeSignature(const QString &rpm, const QString &signTool, QString *output, QString *error)
{
    QByteArray bytes;
    if (!runRpmSigner(rpm, signTool, {QStringLiteral("dump")}, &bytes, error))
        return false;
    if (output)
        *output = QString::fromUtf8(bytes).trimmed();
    return true;
}

// ---------------------------------------------------------------------------
// Build
// ---------------------------------------------------------------------------

QJsonObject BuildResult::toJson() const
{
    QJsonObject out;
    out.insert(QStringLiteral("ok"), ok);
    out.insert(QStringLiteral("error"), error);
    out.insert(QStringLiteral("rpmPath"), rpmPath);
    out.insert(QStringLiteral("outputDir"), outputDir);
    out.insert(QStringLiteral("nevra"), nevra);
    out.insert(QStringLiteral("rpmSize"), double(rpmSize));
    out.insert(QStringLiteral("sha256"), sha256);
    out.insert(QStringLiteral("fileCount"), fileCount);
    out.insert(QStringLiteral("iconSource"), iconSource);
    out.insert(QStringLiteral("signed"), signedOk);
    out.insert(QStringLiteral("signOutput"), signOutput);
    out.insert(QStringLiteral("signature"), signKeyInfo);
    out.insert(QStringLiteral("warnings"), QJsonArray::fromStringList(warnings));
    return out;
}

namespace {

struct StagedLibrary {
    QString name;
    QString path;
};

/** Stages the selected ABI's .so entries, adapting only ELF libraries. */
bool stageNativeLibs(const QList<AppApk *> &apks, const Template &tpl, const QString &workDir,
                     const QString &prefix, const LogCallback &log, QList<StagedLibrary> *out, QString *error)
{
    const QString stageDir = workDir + QStringLiteral("/stage");
    if (!removeDir(stageDir, error))
        return false;
    QDir().mkpath(stageDir + QStringLiteral("/lib"));
    QSet<QString> seen;
    for (AppApk *apk : apks) {
        for (const ZipEntry &entry : apk->zip.entriesWithPrefix(prefix)) {
            const QString name = entry.name.mid(prefix.size());
            if (name.contains(QLatin1Char('/')) || !name.endsWith(QLatin1String(".so")))
                continue;
            if (seen.contains(name)) {
                *error = QStringLiteral("duplicate native library: %1").arg(name);
                return false;
            }
            seen.insert(name);
            QString innerError;
            const QByteArray bytes = apk->zip.readEntry(entry, kMaxNativeLibrary, &innerError);
            if (!innerError.isEmpty()) {
                *error = QStringLiteral("cannot read %1: %2").arg(entry.name, innerError);
                return false;
            }
            const QString output = stageDir + QStringLiteral("/lib/") + name;
            const bool elf = bytes.startsWith("\x7f" "ELF");
            if (elf) {
                const QString input = stageDir + QStringLiteral("/native-input.so");
                if (!writeFile(input, bytes, error))
                    return false;
                if (!runProcess(tpl.pengudroidBinary, {QStringLiteral("de-bionic"), input, output}, stageDir,
                                nullptr, error)) {
                    *error = QStringLiteral("cannot prepare %1: %2").arg(name, *error);
                    return false;
                }
                QFile::remove(input);
            } else {
                // Android extracts .so entries by path, not by ELF magic. Some
                // are app data read from nativeLibraryDir; keep them byte-for-byte.
                if (!writeFile(output, bytes, error))
                    return false;
            }
            out->append({name, output});
            log((elf ? QStringLiteral("prepared %1 (%2 bytes)") : QStringLiteral("copied non-ELF %1 (%2 bytes)"))
                    .arg(name, QString::number(bytes.size())));
        }
    }
    return true;
}

/** Recreate WebView's ABI-specific DSOs only when packaging an app with WebView. */
bool stageWebView(const Template &tpl, const QString &workDir, std::unique_ptr<QTemporaryDir> *scratch,
                  QMap<QString, FileSource> *libraries, QString *error)
{
    for (const char *library : kWebViewPlatformLibraries)
        libraries->insert(QLatin1String(library), tpl.member(webViewLibPath(library)));
    ZipReader provider;
    for (const char *library : kWebViewApkLibraries) {
        const FileSource packaged = tpl.member(webViewLibPath(library));
        const QString name = QLatin1String(library);
        if (packaged.size > 0) {
            libraries->insert(name, packaged);
            continue;
        }
        if (!provider.isOpen() && !provider.open(tpl.webViewApk, error))
            return false;
        const QString member = webViewZipPath(library);
        const ZipEntry *entry = provider.entry(member);
        if (!entry || !entry->uncompressedSize || entry->uncompressedSize > quint64(kMaxNativeLibrary)) {
            *error = QStringLiteral("Invalid or missing WebView library: %1").arg(member);
            return false;
        }
        if (!*scratch) {
            scratch->reset(new QTemporaryDir(QDir(workDir).absoluteFilePath(QStringLiteral("webview-XXXXXX"))));
            if (!(*scratch)->isValid()) {
                *error = QStringLiteral("Cannot create a temporary directory for WebView libraries");
                return false;
            }
        }
        const QString dir = (*scratch)->path();
        QFile input(dir + QStringLiteral("/input.so"));
        if (!input.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
            *error = input.errorString();
            return false;
        }
        quint64 written = 0;
        if (!provider.copyEntry(*entry, &input, &written, error))
            return false;
        if (!input.flush()) {
            *error = input.errorString();
            return false;
        }
        input.close();
        const QString output = dir + QLatin1Char('/') + name;
        if (!runProcess(tpl.pengudroidBinary, {QStringLiteral("de-bionic"), input.fileName(), output}, dir,
                        nullptr, error)) {
            *error = QStringLiteral("Cannot prepare WebView library %1: %2").arg(name, *error);
            return false;
        }
        input.remove();
        const FileSource prepared = looseFile(output);
        if (prepared.size <= 0) {
            *error = QStringLiteral("Missing prepared WebView library: %1").arg(name);
            return false;
        }
        libraries->insert(name, prepared);
    }
    return true;
}

bool hashFile(const QString &path, QByteArray *sha256, QString *error)
{
    QFile file(path);
    if (!file.open(QIODevice::ReadOnly)) {
        *error = file.errorString();
        return false;
    }
    QCryptographicHash hash(QCryptographicHash::Sha256);
    QByteArray buffer(kChunk, '\0');
    while (true) {
        const qint64 n = file.read(buffer.data(), kChunk);
        if (n < 0) {
            *error = file.errorString();
            return false;
        }
        if (n == 0)
            break;
        hash.addData(buffer.constData(), int(n));
    }
    *sha256 = hash.result().toHex();
    return true;
}

} // namespace

bool build(const BuildConfig &config, BuildResult *result, const ProgressCallback &progress,
           const LogCallback &log, QString *error)
{
    QString innerError;
    const Template tpl = Template::discover(config.templateRoot.isEmpty() ? defaultTemplateRoot()
                                                                          : config.templateRoot);
    if (!tpl.validate(&innerError)) {
        *error = innerError;
        return false;
    }
    const bool qtHost = !config.standalone;
    if (config.aotJobs < 0 || config.aotJobs > 8 || (!config.aot && config.aotJobs != 0)) {
        *error = QStringLiteral("aotJobs requires AOT and must be 0 (auto) or 1 to 8");
        return false;
    }
    if (config.aot && (!qtHost || !hasDex2oat(tpl))) {
        *error = QStringLiteral("AOT requires Qt host and a template with dex2oat");
        return false;
    }
    if (config.auroraWebView && (!qtHost || !config.webView)) {
        *error = QStringLiteral("Aurora WebView requires Qt host and enabled WebView");
        return false;
    }
    const QString host = config.auroraWebView ? tpl.qtHostBinary + QStringLiteral("-aurora") : tpl.qtHostBinary;
    const bool includeWebView = qtHost && config.webView && !config.auroraWebView;
    if (config.auroraWebView && !hasFile(host)) {
        *error = QStringLiteral("Missing Aurora WebView host in template");
        return false;
    }
    if (qtHost && (!hasFile(host) || tpl.member(QStringLiteral("lib/libEGL.so")).size <= 0)) {
        *error = QStringLiteral("Qt host template is incomplete; reinstall this Packager or use --standalone");
        return false;
    }
    if (includeWebView && !tpl.webViewPresent()) {
        *error = QStringLiteral("WebView template is incomplete; reinstall this Packager or disable WebView");
        return false;
    }
    BuildConfig cfg = config;
    for (QString &permission : cfg.permissions)
        permission = permission.trimmed();
    cfg.permissions.removeDuplicates();
    cfg.orientation = cfg.orientation.isEmpty() ? QStringLiteral("All") : cfg.orientation;
    if (cfg.workDir.isEmpty())
        cfg.workDir = defaultWorkDir();
    if (!QDir().mkpath(cfg.workDir)) {
        *error = QStringLiteral("cannot create %1").arg(cfg.workDir);
        return false;
    }
    AppInput input;
    if (!input.open(cfg.apkPath, cfg.workDir, error))
        return false;
    ZipReader &zip = input.base->zip;
    const Manifest &manifest = input.base->manifest;
    const QString abi = hostAbi();
    const QList<AppApk *> apks = input.selectedApks(abi);
    if (!input.abis.isEmpty() && !input.abis.contains(abi)) {
        *error = QStringLiteral("%1 requires %2; this Packager targets %3")
                     .arg(input.bundle ? QStringLiteral("XAPK") : QStringLiteral("APK"),
                          input.abis.join(QLatin1Char('/')), abi);
        return false;
    }
    // CLI builds should use the same manifest orientation as the GUI when
    // packaging an XAPK without an explicit override.
    if (input.bundle && config.orientation.isEmpty()) {
        if (const ActivityInfo *launcher = manifest.launcherActivity())
            cfg.orientation = orientationFromAndroid(launcher->screenOrientation);
    }
    ResourceTable table;
    table.parse(zip.readNamed(QStringLiteral("resources.arsc"), 256 << 20, nullptr), nullptr);
    if (cfg.package.isEmpty())
        cfg.package = packageIdFromApk(manifest.package);
    if (cfg.version.isEmpty())
        cfg.version = sanitizeVersion(manifest.versionName, manifest.versionCode);
    if (cfg.displayName.trimmed().isEmpty()) {
        cfg.displayName = manifest.resolvedLabel(&table);
        if (cfg.displayName.isEmpty())
            cfg.displayName = manifest.package;
    }
    if (!cfg.validate(error))
        return false;

    if (cfg.outputDir.isEmpty())
        cfg.outputDir = outputDirFor(manifest.package);
    const QString history = releaseHistoryPath(manifest.package);
    if (history.isEmpty() || !QDir().mkpath(QFileInfo(history).absolutePath())) {
        *error = QStringLiteral("cannot create the release history directory");
        return false;
    }
    // Serialize builds of this APK identity while the release number is in use.
    QLockFile lock(history + QStringLiteral(".lock"));
    lock.setStaleLockTime(0);
    if (!lock.tryLock(0)) {
        *error = QStringLiteral("cannot lock release history for %1 (another build may be running)").arg(manifest.package);
        return false;
    }
    quint64 lastSaved = 0;
    if (!readLastRelease(history, &lastSaved, error))
        return false;
    const quint64 last = qMax(lastSaved, highestExistingRelease(cfg.package, defaultOutputDir(), cfg.outputDir));
    if (cfg.release.trimmed().isEmpty()) {
        if (last == std::numeric_limits<quint64>::max()) {
            *error = QStringLiteral("release counter is exhausted; specify a release number");
            return false;
        }
        cfg.release = QString::number(last + 1);
    } else {
        cfg.release = sanitizeRelease(cfg.release);
    }
    const QString arch = deviceArch();
    const QString workDir = cfg.workDir + QStringLiteral("/") + cfg.package + QLatin1Char('-') + cfg.version;
    if (!removeDir(workDir, error))
        return false;
    QDir().mkpath(workDir);
    if (!QDir().mkpath(cfg.outputDir)) {
        *error = QStringLiteral("cannot create %1").arg(cfg.outputDir);
        return false;
    }

    BuildResult r;
    log(QStringLiteral("APK %1 %2 (%3); RPM release %4").arg(manifest.package, manifest.versionName,
                                                          cfg.apkPath, cfg.release));
    const QStringList qtArgs = qtHost ? qtLaunchArguments(input.permissions, cfg.permissions, tpl.codec2Profile())
                                      : QStringList();
    if (qtHost)
        log(QStringLiteral("Qt host: %1; WebView: %2").arg(qtArgs.join(QLatin1Char(' ')),
                                                           config.auroraWebView ? QStringLiteral("aurora") :
                                                           includeWebView ? QStringLiteral("on") : QStringLiteral("off")));
    if (includeWebView && arch == QLatin1String("armv7hl"))
        r.warnings.append(QStringLiteral("ARMv7 WebView may render some pages without system font text"));

    // 1. Icons.
    progress(QStringLiteral("icons"), QStringLiteral("Rendering icons"), 0, 4);
    QMap<int, QByteArray> icons;
    {
        QImage source;
        if (!cfg.customIconPath.isEmpty()) {
            source = QImage(cfg.customIconPath).convertToFormat(QImage::Format_ARGB32_Premultiplied);
            if (source.isNull()) {
                *error = QStringLiteral("cannot read custom icon %1").arg(cfg.customIconPath);
                return false;
            }
            r.iconSource = QStringLiteral("custom:") + cfg.customIconPath;
        }
        IconRenderer renderer(zip, &table);
        IconSource iconSource;
        QString iconError;
        renderer.select(manifest, &iconSource, &iconError);
        if (source.isNull()) {
            r.iconSource = iconSource.toString();
            if (iconSource.kind == IconSource::None)
                r.warnings.append(QStringLiteral("the APK has no usable launcher icon; a placeholder was used"));
        }
        int done = 0;
        for (int size : kIconSizes) {
            QImage image;
            if (!source.isNull()) {
                // Custom icon: centre-crop to a square, then scale.
                const QImage expanded = source.scaled(size, size, Qt::KeepAspectRatioByExpanding,
                                                      Qt::SmoothTransformation);
                image = expanded.copy((expanded.width() - size) / 2, (expanded.height() - size) / 2, size, size);
            } else {
                image = renderer.renderImage(iconSource, size, &iconError);
            }
            if (image.isNull()) {
                *error = QStringLiteral("cannot render the %1px icon: %2").arg(size).arg(iconError);
                return false;
            }
            if (!IconRenderer::encodePng(image, &icons[size])) {
                *error = QStringLiteral("cannot encode the %1px icon").arg(size);
                return false;
            }
            progress(QStringLiteral("icons"), QStringLiteral("Rendered the %1px icon").arg(size), ++done, 4);
        }
    }

    // 2. Native libraries for this device.
    const QString nativePrefix = QStringLiteral("lib/") + abi + QLatin1Char('/');
    int libCount = 0;
    for (AppApk *apk : apks)
        libCount += apk->zip.entriesWithPrefix(nativePrefix).size();
    progress(QStringLiteral("libraries"), QStringLiteral("Preparing native libraries"), 0, libCount);
    QList<StagedLibrary> staged;
    if (!stageNativeLibs(apks, tpl, workDir, nativePrefix,
                         [&](const QString &message) {
                             log(message);
                             progress(QStringLiteral("libraries"), message, staged.size(), libCount);
                         },
                         &staged, error))
        return false;
    progress(QStringLiteral("libraries"), QStringLiteral("Prepared %1 native libraries").arg(staged.size()),
             libCount, libCount);
    if (staged.isEmpty() && !input.abis.isEmpty())
        r.warnings.append(QStringLiteral("the APK ships no native libraries for %1; it may not run").arg(abi));

    QMap<QString, FileSource> webViewLibraries;
    std::unique_ptr<QTemporaryDir> webViewScratch;
    if (includeWebView) {
        progress(QStringLiteral("libraries"), QStringLiteral("Preparing WebView native libraries"), 0, 0);
        if (!stageWebView(tpl, workDir, &webViewScratch, &webViewLibraries, error))
            return false;
    }

    std::unique_ptr<QTemporaryDir> aotScratch;
    QList<AotPair> pairs;
    if (cfg.aot) {
        aotScratch.reset(new QTemporaryDir(QDir(workDir).absoluteFilePath(QStringLiteral("aot-XXXXXX"))));
        if (!aotScratch->isValid()) {
            *error = QStringLiteral("cannot create dex2oat work directory");
            return false;
        }
        QList<ZipReader *> archives;
        for (AppApk *apk : apks)
            archives.append(&apk->zip);
        if (!compileDex(tpl, archives, aotScratch->path(), cfg.aotJobs, &pairs, progress, error))
            return false;
    }

    // 3. Payload: cpio inside gzip inside a hashing sink.
    QString walkError;
    QVector<TreeEntry> libTree = templateTree(tpl, QStringLiteral("lib"), &walkError);
    if (!walkError.isEmpty()) {
        *error = walkError;
        return false;
    }
    walkError.clear();
    QVector<TreeEntry> runtimeTree = templateTree(tpl, tpl.runtimePrefix(), &walkError);
    if (!walkError.isEmpty()) {
        *error = walkError;
        return false;
    }
    if (qtHost) {
        // Do not load separate copies of the EGL shim under different names.
        libTree.erase(std::remove_if(libTree.begin(), libTree.end(), [](const TreeEntry &entry) {
            return entry.relativePath == QLatin1String("libpengudroid_gleshim.so");
        }), libTree.end());
    }
    // Add the standalone signed APK explicitly, also for legacy templates
    // where it was part of the loose runtime tree.
    runtimeTree.erase(std::remove_if(runtimeTree.begin(), runtimeTree.end(), [](const TreeEntry &entry) {
        return entry.relativePath == QLatin1String(kWebViewApk);
    }), runtimeTree.end());
    const QString dataDir = QStringLiteral("usr/share/") + cfg.package;
    const QString payloadPath = workDir + QStringLiteral("/payload.gz");
    QFile payloadFile(payloadPath);
    if (!payloadFile.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
        *error = QStringLiteral("cannot create %1: %2").arg(payloadPath, payloadFile.errorString());
        return false;
    }
    HashingSink sink(&payloadFile, QCryptographicHash::Sha256);
    GzipEncoder gzip(&sink, qBound(0, cfg.gzipLevel, 9));
    if (!gzip.open(&innerError)) {
        *error = innerError;
        return false;
    }
    CpioWriter cpio(&gzip);
    const QString apkName = cfg.apkFileName();
    const QString apkTarget = dataDir + QStringLiteral("/apps/") + apkName;
    const QString desktopPath = dataDir.left(dataDir.lastIndexOf(QLatin1Char('/'))) + QStringLiteral("/applications/")
                                + cfg.package + QStringLiteral(".desktop");
    qint64 total = QFileInfo(tpl.pengudroidBinary).size() + QFileInfo(tpl.licenseFile).size()
                   + treeSize(libTree) + treeSize(runtimeTree);
    for (AppApk *apk : apks)
        total += QFileInfo(apk->zip.path()).size();
    const QStringList extensions = {QStringLiteral(".odex"), QStringLiteral(".vdex")};
    for (const AotPair &pair : pairs)
        for (const QString &ext : extensions)
            total += QFileInfo(aotScratch->path() + QLatin1Char('/') + pair.stem + ext).size();
    if (qtHost)
        total += QFileInfo(host).size();
    if (includeWebView) {
        total += QFileInfo(tpl.webViewApk).size();
        for (const FileSource &source : webViewLibraries)
            total += source.size;
    }
    for (const StagedLibrary &lib : staged)
        total += QFileInfo(lib.path).size();
    qint64 done = 0;
    auto addSource = [&](const QString &target, quint32 mode, const FileSource &source) -> bool {
        QFile file(source.path);
        if (source.size < 0 || !file.open(QIODevice::ReadOnly) || !file.seek(source.offset)) {
            *error = QStringLiteral("cannot read %1 from %2: %3").arg(target, source.path, file.errorString());
            return false;
        }
        if (!cpio.addFile(target, mode, source.size, &file, error))
            return false;
        done += source.size;
        progress(QStringLiteral("payload"), target, done, total);
        return true;
    };
    auto addFile = [&](const QString &target, quint32 mode, const QString &path) -> bool {
        return addSource(target, mode, looseFile(path));
    };
    auto addBytes = [&](const QString &target, quint32 mode, const QByteArray &bytes) -> bool {
        if (!cpio.addBytes(target, mode, bytes, error))
            return false;
        progress(QStringLiteral("payload"), target, done, total);
        return true;
    };
    const quint32 dirMode = 0000755;
    const quint32 fileMode = 0000644;

    // Older and reduced SDK templates have no RuntimeDispatcher receiver.
    const bool openUri = qtHost && hasFile(host + QStringLiteral(".open-uri"));
    const QStringList targets = openUri ? manifest.openUriTargets : QStringList();
    const QByteArray desktop = desktopFile(cfg, qtArgs, targets).toUtf8();
    bool ok = true;
    ok = ok && addFile(QStringLiteral("usr/bin/") + cfg.package, 0000755,
                       qtHost ? host : tpl.pengudroidBinary);
    ok = ok && addBytes(desktopPath, fileMode, desktop);
    for (int size : kIconSizes) {
        const QString target = QStringLiteral("usr/share/icons/hicolor/%1x%2/apps/%3.png")
                                   .arg(size)
                                   .arg(size)
                                   .arg(cfg.package);
        ok = ok && addBytes(target, fileMode, icons.value(size));
    }
    ok = ok && cpio.addDirectory(dataDir, dirMode, error);
    if (qtHost) {
        // The launcher needs private copies when Sailjail hides the shell's desktop files.
        ok = ok && addBytes(dataDir + QStringLiteral("/qt-host.desktop"), fileMode, desktop);
        ok = ok && addBytes(dataDir + QStringLiteral("/qt-host.png"), fileMode, icons.value(172));
        QJsonObject metadata;
        metadata.insert(QStringLiteral("apkPackage"), manifest.package);
        metadata.insert(QStringLiteral("aotPairs"), pairs.size());
        if (!targets.isEmpty())
            metadata.insert(QStringLiteral("openUriTargets"), QJsonArray::fromStringList(targets));
        metadata.insert(QStringLiteral("apkVersion"), manifest.versionName);
        metadata.insert(QStringLiteral("apkVersionCode"), QString::number(manifest.versionCode));
        metadata.insert(QStringLiteral("rpmVersion"), cfg.version + QLatin1Char('-') + cfg.release);
        ok = ok && addBytes(dataDir + QStringLiteral("/pengudroid-app.json"), fileMode,
                            QJsonDocument(metadata).toJson(QJsonDocument::Compact));
        ok = ok && cpio.addDirectory(dataDir + QStringLiteral("/runtime-bin"), dirMode, error);
        ok = ok && addFile(dataDir + QStringLiteral("/runtime-bin/pengudroid"), fileMode, tpl.pengudroidBinary);
    }
    ok = ok && addFile(dataDir + QStringLiteral("/LICENSE"), fileMode, tpl.licenseFile);
    ok = ok && cpio.addDirectory(dataDir + QStringLiteral("/apps"), dirMode, error);
    ok = ok && addFile(apkTarget, 0000444, zip.path());
    const QString apkStem = apkTarget.left(apkTarget.size() - 4);
    const QString splitDir = apkStem + QStringLiteral(".splits");
    if (apks.size() > 1) {
        // Qt still discovers exactly one APK in apps/. The launcher adds the
        // sibling .splits directory in order; archive paths never reach CPIO.
        ok = ok && cpio.addDirectory(splitDir, dirMode, error);
        for (int i = 1; ok && i < apks.size(); ++i)
            ok = addFile(splitDir + QStringLiteral("/%1.apk").arg(i, 3, 10, QLatin1Char('0')),
                         0000444, apks.at(i)->zip.path());
    }
    // Each APK owns its own oat/<isa>/<APK stem>, including numbered splits.
    QSet<QString> oatDirs;
    for (const AotPair &pair : pairs) {
        const QString root = (pair.apkIndex ? splitDir : dataDir + QStringLiteral("/apps")) + QStringLiteral("/oat");
        const QString isaDir = root + QLatin1Char('/') + aotIsa();
        const QString dir = isaDir + QLatin1Char('/') + (pair.apkIndex
            ? QStringLiteral("%1").arg(pair.apkIndex, 3, 10, QLatin1Char('0')) : QFileInfo(apkName).completeBaseName());
        for (const QString &path : {root, isaDir, dir}) {
            if (!oatDirs.contains(path)) {
                ok = ok && cpio.addDirectory(path, dirMode, error);
                oatDirs.insert(path);
            }
        }
        for (const QString &ext : extensions) {
            const QString suffix = QLatin1Char('/') + pair.stem + ext;
            ok = ok && addFile(dir + suffix, 0000444, aotScratch->path() + suffix);
        }
    }
    aotScratch.reset();
    ok = ok && cpio.addDirectory(dataDir + QStringLiteral("/lib"), dirMode, error);
    for (const TreeEntry &entry : libTree) {
        if (!ok)
            break;
        const QString target = dataDir + QStringLiteral("/lib/") + entry.relativePath;
        if (entry.isDir)
            ok = cpio.addDirectory(target, dirMode, error);
        else
            ok = addSource(target, fileMode, entry.source);
    }
    if (!staged.isEmpty()) {
        ok = ok && cpio.addDirectory(dataDir + QStringLiteral("/lib/") + manifest.package, dirMode, error);
        for (const StagedLibrary &lib : staged) {
            if (!ok)
                break;
            ok = ok && addFile(dataDir + QStringLiteral("/lib/") + manifest.package + QLatin1Char('/') + lib.name,
                               fileMode, lib.path);
        }
    }
    if (includeWebView) {
        // Never allow APK libraries with provider sonames to replace this signed provider's code.
        const QString providerDir = dataDir + QStringLiteral("/lib/webview-provider");
        ok = ok && cpio.addDirectory(providerDir, dirMode, error);
        for (auto it = webViewLibraries.cbegin(); it != webViewLibraries.cend(); ++it)
            ok = ok && addSource(providerDir + QLatin1Char('/') + it.key(), fileMode, it.value());
    }
    webViewScratch.reset();
    ok = ok && cpio.addDirectory(dataDir + QStringLiteral("/runtime"), dirMode, error);
    const QString runtimeTarget = dataDir + QLatin1Char('/') + tpl.runtimePrefix();
    ok = ok && cpio.addDirectory(runtimeTarget, dirMode, error);
    for (const TreeEntry &entry : runtimeTree) {
        if (!ok)
            break;
        const QString target = runtimeTarget + QLatin1Char('/') + entry.relativePath;
        if (entry.isDir)
            ok = cpio.addDirectory(target, dirMode, error);
        else
            ok = addSource(target, fileMode, entry.source);
    }
    if (includeWebView)
        ok = ok && addFile(runtimeTarget + QLatin1Char('/') + QLatin1String(kWebViewApk), fileMode, tpl.webViewApk);
    if (!ok) {
        *error = QStringLiteral("cannot write the payload: %1").arg(*error);
        return false;
    }
    if (!cpio.finish(error) || !gzip.finish(error)) {
        *error = QStringLiteral("cannot finish the payload: %1").arg(*error);
        return false;
    }
    payloadFile.close();
    r.fileCount = cpio.entries().size();
    progress(QStringLiteral("payload"), QStringLiteral("Payload written (%1 files)").arg(r.fileCount), total, total);

    PayloadInfo payload;
    payload.compressedSize = qint64(gzip.compressedSize());
    payload.uncompressedSize = cpio.uncompressedSize();
    payload.sha256Compressed = sink.result().toHex();
    payload.sha256Uncompressed = cpio.uncompressedSha256();
    if (payload.compressedSize != payloadFile.size()) {
        *error = QStringLiteral("payload size mismatch (%1 vs %2)")
                     .arg(payload.compressedSize)
                     .arg(payloadFile.size());
        return false;
    }
    log(QStringLiteral("payload: %1 bytes compressed from %2")
            .arg(payload.compressedSize)
            .arg(payload.uncompressedSize));

    // 4. Package metadata.
    PackageInfo info;
    info.name = cfg.package;
    info.version = cfg.version;
    info.release = cfg.release;
    info.arch = arch;
    info.summary = cfg.summary.trimmed().isEmpty()
                       ? QStringLiteral("%1 (Android)").arg(cfg.displayName.trimmed())
                       : cfg.summary.trimmed();
    info.description = QStringLiteral("%1 %2 (Android package %3) packaged with PenguDroid Packager.\n")
                           .arg(cfg.displayName.trimmed(), manifest.versionName, manifest.package)
                       + QStringLiteral("The original APK is included unchanged together with the PenguDroid runtime.");
    info.license = cfg.license.trimmed().isEmpty() ? QStringLiteral("Proprietary") : cfg.license.trimmed();
    info.url = cfg.url.trimmed();
    info.group = QStringLiteral("Unspecified");
    info.packager = QStringLiteral("PenguDroid Packager");
    info.buildHost = QSysInfo::machineHostName();
    if (info.buildHost.isEmpty())
        info.buildHost = QStringLiteral("localhost");
    info.buildTime = quint32(QDateTime::currentDateTimeUtc().toTime_t());
    info.sourceRpm = QStringLiteral("%1-%2-%3.src.rpm").arg(info.name, info.version, info.release);
    info.platform = arch + QStringLiteral("-aurora-linux");
    info.rpmVersion = QStringLiteral("pengudroid-packager %1").arg(QLatin1String(kVersion));
    info.payloadCompressor = QStringLiteral("gzip");
    info.payloadFlags = QString::number(qBound(0, cfg.gzipLevel, 9));
    info.provides = info.selfProvides();
    info.requires = PackageInfo::standardRpmlibRequires();
    ChangelogEntry entry;
    entry.time = info.buildTime;
    entry.name = QStringLiteral("PenguDroid Packager - %1").arg(info.evr());
    entry.text = QStringLiteral("- Packaged %1 %2 from the original APK.").arg(cfg.displayName.trimmed(), manifest.versionName);
    info.changelog.append(entry);

    // 5. Write the RPM.
    const QString rpmName = QStringLiteral("%1-%2-%3.%4.rpm")
                                .arg(info.name, info.version, info.release, arch);
    const QString rpmPath = cfg.outputDir + QLatin1Char('/') + rpmName;
    QFile rpmFile(rpmPath);
    if (!rpmFile.open(QIODevice::ReadWrite | QIODevice::Truncate)) {
        *error = QStringLiteral("cannot create %1: %2").arg(rpmPath, rpmFile.errorString());
        return false;
    }
    RpmWriter *writer = RpmWriter::create(&rpmFile, info, cpio.entries(), payload, error);
    if (!writer)
        return false;
    progress(QStringLiteral("rpm"), QStringLiteral("Writing %1").arg(rpmName), 0, payload.compressedSize);
    {
        QFile source(payloadPath);
        if (!source.open(QIODevice::ReadOnly)) {
            *error = source.errorString();
            return false;
        }
        QByteArray buffer(kChunk, '\0');
        qint64 copied = 0;
        while (true) {
            const qint64 n = source.read(buffer.data(), kChunk);
            if (n < 0) {
                *error = source.errorString();
                return false;
            }
            if (n == 0)
                break;
            if (writer->write(buffer.constData(), n) != n) {
                *error = QStringLiteral("cannot write %1: %2").arg(rpmName, writer->errorString());
                return false;
            }
            copied += n;
            if (copied % (16 << 20) < kChunk)
                progress(QStringLiteral("rpm"), QStringLiteral("Writing %1").arg(rpmName), copied,
                         payload.compressedSize);
        }
    }
    if (!writer->finish(error)) {
        delete writer;
        return false;
    }
    delete writer;
    rpmFile.close();
    r.rpmPath = rpmPath;
    r.outputDir = cfg.outputDir;
    r.nevra = info.nevra();
    r.rpmSize = QFileInfo(rpmPath).size();
    r.ok = true;

    // 6. Verify the digests of what we wrote before signing it.
    if (cfg.verify) {
        progress(QStringLiteral("verify"), QStringLiteral("Verifying the package"), 0, 0);
        QJsonObject report;
        QString verifyError;
        if (!inspectRpm(rpmPath, true, &report, &verifyError)) {
            *error = QStringLiteral("verification failed: %1").arg(verifyError);
            return false;
        }
        const QJsonArray checks = report.value(QStringLiteral("checks")).toArray();
        for (const QJsonValue &value : checks) {
            const QJsonObject check = value.toObject();
            if (!check.value(QStringLiteral("ok")).toBool()) {
                *error = QStringLiteral("digest check failed: %1").arg(check.value(QStringLiteral("name")).toString());
                return false;
            }
        }
    }
    QByteArray digest;
    if (!hashFile(rpmPath, &digest, error))
        return false;
    r.sha256 = QString::fromLatin1(digest);

    // 7. Sign with the bundled key, then describe the signature.
    if (cfg.sign) {
        progress(QStringLiteral("sign"), QStringLiteral("Signing the package"), 0, 0);
        QString signError;
        const QString key = cfg.keyFile.isEmpty() ? tpl.keyFile : cfg.keyFile;
        const QString cert = cfg.certFile.isEmpty() ? tpl.certFile : cfg.certFile;
        if (signRpm(rpmPath, tpl.signTool, key, cert, &r.signOutput, &signError)) {
            r.signedOk = true;
            QString dumpError;
            describeSignature(rpmPath, tpl.signTool, &r.signKeyInfo, &dumpError);
            r.rpmSize = QFileInfo(rpmPath).size();
            QByteArray signedDigest;
            if (!hashFile(rpmPath, &signedDigest, error))
                return false;
            r.sha256 = QString::fromLatin1(signedDigest);
        } else {
            r.warnings.append(QStringLiteral("the package is unsigned: %1").arg(signError));
            log(r.warnings.last());
        }
    } else {
        r.warnings.append(QStringLiteral("the package is unsigned (signing was disabled)"));
    }

    const quint64 latest = qMax(last, releaseNumber(cfg.release));
    QString historyError;
    if (latest > lastSaved && !saveLastRelease(history, latest, &historyError))
        r.warnings.append(historyError);

    // 8. Clean the work directory; the analysis preview lives elsewhere.
    removeDir(workDir, nullptr);
    progress(QStringLiteral("done"), r.rpmPath, 1, 1);
    *result = r;
    return true;
}

bool inspectRpm(const QString &rpm, bool verify, QJsonObject *out, QString *error)
{
    Rpm::PackageFile package;
    if (!Rpm::PackageFile::readFile(rpm, &package, error))
        return false;
    QJsonObject report;
    report.insert(QStringLiteral("path"), rpm);
    report.insert(QStringLiteral("size"), double(QFileInfo(rpm).size()));
    report.insert(QStringLiteral("leadName"), package.lead.name);
    report.insert(QStringLiteral("name"), package.tagStr(Rpm::Tag::Name));
    report.insert(QStringLiteral("version"), package.tagStr(Rpm::Tag::Version));
    report.insert(QStringLiteral("release"), package.tagStr(Rpm::Tag::Release));
    report.insert(QStringLiteral("arch"), package.tagStr(Rpm::Tag::Arch));
    report.insert(QStringLiteral("summary"), package.header.get(Rpm::Tag::Summary)
                                                  ? QString::fromUtf8(package.header.get(Rpm::Tag::Summary)->asStringList().value(0))
                                                  : QString());
    report.insert(QStringLiteral("description"), package.header.get(Rpm::Tag::Description)
                                                  ? QString::fromUtf8(package.header.get(Rpm::Tag::Description)->asStringList().value(0))
                                                  : QString());
    report.insert(QStringLiteral("license"), package.tagStr(Rpm::Tag::License));
    report.insert(QStringLiteral("payloadOffset"), double(package.payloadOffset));
    QJsonArray files;
    qint64 installed = 0;
    for (const Rpm::FileInfo &info : package.files()) {
        if (!info.isDir)
            installed += qint64(info.size);
        QJsonObject file;
        file.insert(QStringLiteral("path"), info.path);
        file.insert(QStringLiteral("mode"), QString::number(info.mode, 8));
        file.insert(QStringLiteral("size"), double(info.size));
        file.insert(QStringLiteral("dir"), info.isDir);
        files.append(file);
    }
    report.insert(QStringLiteral("files"), files);
    report.insert(QStringLiteral("installedSize"), double(installed));
    // Aurora's rpmsign-external stores its CMS in the 1008 slot of the signature header.
    const Rpm::HeaderValue *sig = package.signature.get(1008);
    report.insert(QStringLiteral("hasAuroraSignature"), sig && sig->isBinary() && !sig->asBytes().isEmpty()
                                                        && sig->asBytes() != QByteArray(sig->asBytes().size(), '\0'));
    if (verify) {
        QList<QPair<QString, bool>> checks;
        if (!Rpm::verifyFile(rpm, &checks, error))
            return false;
        QJsonArray array;
        for (const auto &check : checks) {
            QJsonObject item;
            item.insert(QStringLiteral("name"), check.first);
            item.insert(QStringLiteral("ok"), check.second);
            array.append(item);
        }
        report.insert(QStringLiteral("checks"), array);
    }
    *out = report;
    return true;
}

} // namespace Packager

#include "packager.moc"
