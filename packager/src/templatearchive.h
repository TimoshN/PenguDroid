/*
 * Read-only index of the Packager's uncompressed POSIX ustar template.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef PENGUDROID_PACKAGER_TEMPLATEARCHIVE_H
#define PENGUDROID_PACKAGER_TEMPLATEARCHIVE_H

#include <QMap>
#include <QString>
#include <QtGlobal>

namespace Packager {

struct TarMember {
    qint64 offset;
    qint64 size;
    bool isDir;
};

// Index headers without reading file contents. Consumers seek to each range
// and stream exactly its length straight into the generated RPM payload.
bool indexTemplateArchive(const QString &path, QMap<QString, TarMember> *members, QString *error);

} // namespace Packager

#endif
