/*
 * The packaging pipeline: APK in, signed Aurora OS RPM with the PenguDroid
 * runtime out. Everything runs on the device, without rpmbuild or Python.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef PENGUDROID_PACKAGER_PACKAGER_H
#define PENGUDROID_PACKAGER_PACKAGER_H

#include "iconrenderer.h"
#include "templatearchive.h"

#include <QJsonObject>
#include <QString>
#include <QStringList>
#include <QVariantMap>
#include <QtGlobal>

#include <functional>

namespace Apk {
class ZipReader;
}

namespace Packager {

/** Version of this packager. */
extern const char *const kVersion;
/** RPM name of the packager application itself. */
extern const char *const kPackageName;

typedef std::function<void(const QString &stage, const QString &message, qint64 done, qint64 total)>
    ProgressCallback;
typedef std::function<void(const QString &message)> LogCallback;

enum class Codec2Profile { Disabled, Playback, Recording };

/** A regular file, or a range of bytes in the uncompressed template TAR. */
struct FileSource {
    QString path;
    qint64 offset = 0;
    qint64 size = -1;
};

/** Where the bundled pieces live (below `/usr/share/<packager>`). */
struct Template {
    QString root;
    QString pengudroidBinary;
    QString qtHostBinary;
    QString webViewApk;
    QString archivePath;
    QString archiveError;
    QMap<QString, TarMember> archiveMembers;
    QString licenseFile;
    QString libDir;
    QString runtimeDir;
    QString runtimeName;
    QString signTool;
    QString keyFile;
    QString certFile;

    static Template discover(const QString &root);
    FileSource member(const QString &relativePath) const;
    bool memberDir(const QString &relativePath) const;
    QString runtimePrefix() const;
    bool validate(QString *error) const;
    bool webViewPresent() const;
    Codec2Profile codec2Profile() const;
    QJsonObject toJson() const;
};

struct AnalyzeResult {
    bool ok = false;
    QString error;
    QString path;
    qint64 size = 0;
    QString androidPackage;
    QString label;
    QString versionName;
    quint64 versionCode = 0;
    quint32 minSdk = 0;
    quint32 targetSdk = 0;
    QString mainActivity;
    QString orientation;
    QStringList abis;
    QStringList nativeLibs;
    QString hostAbi;
    bool hostAbiPresent = false;
    QStringList permissions;
    QStringList suggestedPermissions;
    QString iconSource;
    QString iconPreview;     //!< PNG preview written into the work directory
    QString suggestedPackage;
    QString suggestedVersion;
    int entryCount = 0;

    QJsonObject toJson() const;
};

struct BuildConfig {
    QString apkPath;
    QString package;
    QString displayName;
    QString version;
    QString release = QStringLiteral("1");
    QString summary;
    QString license = QStringLiteral("Proprietary");
    QString url;
    QStringList categories = {QStringLiteral("Utility")};
    QString orientation = QStringLiteral("All");
    QString iconMode = QStringLiteral("Scale");
    QStringList permissions = {QStringLiteral("Internet"), QStringLiteral("Audio"),
                               QStringLiteral("Downloads"), QStringLiteral("Documents")};
    QString customIconPath;
    QString outputDir;
    QString templateRoot;
    QString workDir;
    int gzipLevel = 6;
    bool standalone = false;
    bool webView = true;
    bool sign = true;
    bool verify = true;
    QString keyFile;
    QString certFile;

    static BuildConfig fromJson(const QJsonObject &json);
    bool validate(QString *error) const;
    QString applicationName() const;
    QString organizationName() const;
    QString apkFileName() const;
};

struct BuildResult {
    bool ok = false;
    QString error;
    QString rpmPath;
    QString outputDir;
    QString nevra;
    qint64 rpmSize = 0;
    QString sha256;
    int fileCount = 0;
    QString iconSource;
    bool signedOk = false;
    QString signOutput;
    QString signKeyInfo;
    QStringList warnings;

    QJsonObject toJson() const;
};

/** Reads an APK and derives everything the configuration form needs. */
bool analyze(const QString &apkPath, const QString &workDir, AnalyzeResult *result,
             const LogCallback &log, QString *error);

/** Builds (and optionally signs and verifies) the RPM. */
bool build(const BuildConfig &config, BuildResult *result, const ProgressCallback &progress,
           const LogCallback &log, QString *error);

/** Runs the bundled `rpmsign-external sign`. */
bool signRpm(const QString &rpm, const QString &signTool, const QString &key, const QString &cert,
             QString *output, QString *error);

/** Runs `rpmsign-external dump` to describe the signature. */
bool describeSignature(const QString &rpm, const QString &signTool, QString *output, QString *error);

/** Header summary and file list of an RPM, plus digest verification. */
bool inspectRpm(const QString &rpm, bool verify, QJsonObject *out, QString *error);

/** RPM architecture name of this device (`aarch64`, `armv7hl`). */
QString deviceArch();
/** Android ABI that runs natively on this device. */
QString hostAbi();
/** Root directory for finished packages: `~/Documents/PenguDroid`. */
QString defaultOutputDir();
/** Directory for the packages of one application:
 *  `~/Documents/PenguDroid/<application display name>` (or the package id
 *  when the name has no usable characters). */
QString outputDirFor(const BuildConfig &config);
/** Turns a display name into a directory name: path separators and other
 *  characters that are problematic in file names are replaced. */
QString safeDirName(const QString &name);
QString defaultTemplateRoot();
QString defaultWorkDir();

bool validatePackageId(const QString &id, QString *error);
QString suggestPackageId(const QString &label, const QString &androidPackage);
QString sanitizeVersion(const QString &versionName, quint64 versionCode);
QString sanitizeRelease(const QString &release);
/** Maps `android:screenOrientation` of the launcher to an Aurora orientation. */
QString orientationFromAndroid(qint32 screenOrientation);

/** The `.desktop` file of a generated package. */
QStringList qtLaunchArguments(const QStringList &androidPermissions, const QStringList &auroraPermissions,
                              Codec2Profile profile);
QString desktopFile(const BuildConfig &config, const QStringList &qtArguments = {});

/** Image formats this build can decode for icons (PNG, JPEG, WebP, ...). */
QStringList imageReaderFormats();

/** `program args`, prefixed with the dynamic loader when `program` ships
 *  without the executable bit. */
QStringList commandLine(const QString &program, const QStringList &args);

/** Runs a program and captures its output. */
bool runProcess(const QString &program, const QStringList &args, const QString &workDir,
                QByteArray *output, QString *error);

} // namespace Packager

#endif // PENGUDROID_PACKAGER_PACKAGER_H
