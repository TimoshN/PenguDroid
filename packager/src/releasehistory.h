/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#ifndef PENGUDROID_PACKAGER_RELEASEHISTORY_H
#define PENGUDROID_PACKAGER_RELEASEHISTORY_H

#include <QString>
#include <QtGlobal>

namespace Packager {

// A safe, stable directory name derived from AndroidManifest.xml::package.
QString apkStorageName(const QString &androidPackage);
QString releaseHistoryPath(const QString &androidPackage);
bool readLastRelease(const QString &path, quint64 *number, QString *error);
bool saveLastRelease(const QString &path, quint64 number, QString *error);
quint64 releaseNumber(const QString &release);

// Also recognize RPMs from before the counter (when the output directory was
// named after the localized display name). Match the exact Aurora package ID.
quint64 highestExistingRelease(const QString &auroraPackage, const QString &documentsRoot,
                               const QString &outputDir);

} // namespace Packager

#endif
