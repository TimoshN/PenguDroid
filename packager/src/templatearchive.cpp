/*
 * Read-only index of the Packager's uncompressed POSIX ustar template.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "templatearchive.h"

#include <QFile>
#include <QStringList>

namespace Packager {
namespace {

const int kBlock = 512;
const int kMaxMembers = 65536;

QByteArray textField(const QByteArray &header, int offset, int width)
{
    const QByteArray text = header.mid(offset, width);
    const int end = text.indexOf('\0');
    return end < 0 ? text : text.left(end);
}

bool octalField(const QByteArray &header, int offset, int width, qint64 *value)
{
    const QByteArray text = textField(header, offset, width).trimmed();
    if (text.isEmpty())
        return false;
    *value = 0;
    for (char c : text) {
        if (c < '0' || c > '7')
            return false;
        *value = *value * 8 + (c - '0'); // fields are at most 12 octal digits
    }
    return true;
}

} // namespace

bool indexTemplateArchive(const QString &path, QMap<QString, TarMember> *members, QString *error)
{
    QFile file(path);
    auto fail = [&](const QString &detail) {
        *error = QStringLiteral("Cannot read template archive %1: %2").arg(path, detail);
        members->clear();
        return false;
    };
    members->clear();
    if (!file.open(QIODevice::ReadOnly))
        return fail(file.errorString());

    const qint64 length = file.size();
    const QByteArray zero(kBlock, '\0');
    while (true) {
        const QByteArray header = file.read(kBlock);
        if (header.size() != kBlock)
            return fail(QStringLiteral("truncated header"));
        if (header == zero) {
            if (file.read(kBlock) != zero || members->isEmpty())
                return fail(QStringLiteral("missing end marker or no members"));
            for (auto it = members->cbegin(); it != members->cend(); ++it) {
                const int slash = it.key().lastIndexOf(QLatin1Char('/'));
                if (slash >= 0) {
                    const auto parent = members->constFind(it.key().left(slash));
                    if (parent == members->cend() || !parent->isDir)
                        return fail(QStringLiteral("missing parent directory for %1").arg(it.key()));
                }
            }
            return true;
        }
        if (members->size() >= kMaxMembers || header.mid(257, 8) != QByteArray("ustar\00000", 8))
            return fail(QStringLiteral("expected POSIX ustar, with at most %1 members").arg(kMaxMembers));
        qint64 checksum = 0;
        for (int i = 0; i < kBlock; ++i)
            checksum += i >= 148 && i < 156 ? ' ' : uchar(header.at(i));
        qint64 storedChecksum = 0;
        qint64 size = 0;
        if (!octalField(header, 148, 8, &storedChecksum) || checksum != storedChecksum
                || !octalField(header, 124, 12, &size))
            return fail(QStringLiteral("invalid header checksum or size"));
        const char type = header.at(156);
        const bool directory = type == '5';
        if ((!directory && type != '0' && type != '\0') || (directory && size != 0))
            return fail(QStringLiteral("only regular files and directories are supported"));
        QByteArray name = textField(header, 0, 100);
        const QByteArray prefix = textField(header, 345, 155);
        if (!prefix.isEmpty())
            name = prefix + '/' + name;
        if (directory && name.endsWith('/'))
            name.chop(1);
        const QString member = QString::fromUtf8(name);
        const QStringList parts = member.split(QLatin1Char('/'));
        if (member.toUtf8() != name || member.contains(QLatin1Char('\\'))
                || parts.contains(QString()) || parts.contains(QStringLiteral("."))
                || parts.contains(QStringLiteral("..")) || members->contains(member))
            return fail(QStringLiteral("invalid or duplicate member name: %1").arg(member));
        const qint64 offset = file.pos();
        const qint64 padded = (size + kBlock - 1) / kBlock * kBlock;
        if (padded > length - offset || !file.seek(offset + padded))
            return fail(QStringLiteral("truncated member %1").arg(member));
        members->insert(member, {offset, size, directory});
    }
}

} // namespace Packager
