/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#include "releasehistory.h"

#include <QCryptographicHash>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QRegularExpression>
#include <QSaveFile>
#include <QSet>
#include <QStandardPaths>

namespace Packager {

QString apkStorageName(const QString &androidPackage)
{
    static const QRegularExpression package(QStringLiteral("\\A[A-Za-z][A-Za-z0-9_]*(?:\\.[A-Za-z][A-Za-z0-9_]*)*\\z"));
    if (androidPackage.size() <= 240 && package.match(androidPackage).hasMatch())
        return androidPackage;
    // Unusual manifests cannot inject path segments or collide after a lossy
    // rewrite. The normal case preserves the APK package name verbatim.
    return QStringLiteral("apk-") + QString::fromLatin1(
        QCryptographicHash::hash(androidPackage.toUtf8(), QCryptographicHash::Sha256).toHex());
}

QString releaseHistoryPath(const QString &androidPackage)
{
    const QString data = QStandardPaths::writableLocation(QStandardPaths::AppDataLocation);
    return data.isEmpty() ? QString() : QDir(data).filePath(QStringLiteral("releases/") + apkStorageName(androidPackage));
}

bool readLastRelease(const QString &path, quint64 *number, QString *error)
{
    *number = 0;
    if (path.isEmpty()) {
        *error = QStringLiteral("cannot locate the release history directory");
        return false;
    }
    QFile file(path);
    if (!file.exists())
        return true;
    if (!file.open(QIODevice::ReadOnly)) {
        *error = QStringLiteral("cannot read release history: %1").arg(file.errorString());
        return false;
    }
    bool ok = false;
    *number = file.read(64).trimmed().toULongLong(&ok);
    if (ok && file.atEnd())
        return true;
    *error = QStringLiteral("invalid release history: %1").arg(path);
    return false;
}

bool saveLastRelease(const QString &path, quint64 number, QString *error)
{
    QSaveFile file(path);
    const QByteArray data = QByteArray::number(number) + '\n';
    if (file.open(QIODevice::WriteOnly) && file.write(data) == data.size() && file.commit())
        return true;
    *error = QStringLiteral("cannot save release history: %1").arg(file.errorString());
    return false;
}

quint64 releaseNumber(const QString &release)
{
    static const QRegularExpression prefix(QStringLiteral("^([0-9]+)"));
    return prefix.match(release).captured(1).toULongLong();
}

quint64 highestExistingRelease(const QString &auroraPackage, const QString &documentsRoot,
                               const QString &outputDir)
{
    if (auroraPackage.isEmpty())
        return 0;
    const QDir root(documentsRoot);
    QSet<QString> folders{root.absolutePath(), QDir(outputDir).absolutePath()};
    for (const QString &child : root.entryList(QDir::Dirs | QDir::NoDotAndDotDot | QDir::NoSymLinks))
        folders.insert(root.absoluteFilePath(child));
    const QRegularExpression name(QStringLiteral("\\A%1-[0-9.]+-([0-9]+)[0-9._]*\\.[A-Za-z0-9_]+\\.rpm\\z")
                                      .arg(QRegularExpression::escape(auroraPackage)));
    const QStringList glob{auroraPackage + QStringLiteral("-*.rpm")};
    quint64 highest = 0;
    for (const QString &folder : folders) {
        for (const QString &entry : QDir(folder).entryList(glob, QDir::Files | QDir::NoSymLinks))
            highest = qMax(highest, name.match(entry).captured(1).toULongLong());
    }
    return highest;
}

} // namespace Packager
