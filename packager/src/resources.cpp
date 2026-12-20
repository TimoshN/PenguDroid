/*
 * resources.arsc reader. See resources.h.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "resources.h"

#include <QtEndian>

namespace Apk {

namespace {

const quint16 ResTableType = 0x0002;
const quint16 ResStringPoolType = 0x0001;
const quint16 ResTablePackageType = 0x0200;
const quint16 ResTableTypeType = 0x0201;
const quint32 NoIndex = 0xffffffffu;

quint16 le16(const uchar *at)
{
    return qFromLittleEndian<quint16>(at);
}

quint32 le32(const uchar *at)
{
    return qFromLittleEndian<quint32>(at);
}

bool parseGlobalStrings(const uchar *at, int size, QStringList *out)
{
    if (size < 28 || le16(at) != ResStringPoolType)
        return false;
    const int headerSize = le16(at + 2);
    const quint32 stringCount = le32(at + 8);
    const quint32 flags = le32(at + 16);
    const quint32 stringsStart = le32(at + 20);
    const bool utf8 = flags & 0x100;
    if (stringCount > 1000000 || headerSize + int(stringCount) * 4 > size || stringsStart > quint32(size))
        return false;
    for (quint32 i = 0; i < stringCount; ++i) {
        const int start = int(stringsStart) + int(le32(at + headerSize + i * 4));
        if (start < 0 || start >= size) {
            out->append(QString());
            continue;
        }
        const uchar *s = at + start;
        const int remaining = size - start;
        if (utf8) {
            // UTF-8 pools store two variable-length bytes first: the UTF-16
            // length and then the UTF-8 byte length (0x80 bit = 2-byte form).
            if (remaining < 2) {
                out->append(QString());
                continue;
            }
            int consumed = 0;
            int utf16Length = s[consumed++];
            if (utf16Length & 0x80) {
                if (consumed >= remaining)
                    break;
                utf16Length = ((utf16Length & 0x7f) << 8) | s[consumed++];
            }
            int byteLen = s[consumed++];
            if (byteLen & 0x80) {
                if (consumed >= remaining)
                    break;
                byteLen = ((byteLen & 0x7f) << 8) | s[consumed++];
            }
            byteLen = qMin<int>(byteLen, remaining - consumed);
            out->append(QString::fromUtf8(reinterpret_cast<const char *>(s + consumed), byteLen));
        } else {
            if (remaining < 2)
                break;
            quint16 units = le16(s);
            int consumed = 2;
            if (units & 0x8000) {
                if (remaining < 4)
                    break;
                units = quint16(((units & 0x7fff) << 16) | le16(s + 2));
                consumed = 4;
            }
            units = quint16(qMin<int>(units, (remaining - consumed) / 2));
            QString text;
            for (int u = 0; u < units; ++u)
                text.append(QChar(le16(s + consumed + u * 2)));
            out->append(text);
        }
    }
    return true;
}

QString localeOf(const uchar *config, int configSize)
{
    if (configSize < 12)
        return QString();
    const char lang[3] = {char(config[8]), char(config[9]), '\0'};
    const char country[3] = {char(config[10]), char(config[11]), '\0'};
    QString locale = QString::fromLatin1(lang);
    if (country[0])
        locale += QLatin1Char('-') + QString::fromLatin1(country);
    return locale;
}

// Each type chunk describes one configuration and owns its offset table.
bool configValue(const uchar *chunk, int size, quint32 index, ConfigValue *out)
{
    if (size < 24)
        return false;
    const quint32 header = le16(chunk + 2);
    const quint8 flags = chunk[9];
    const quint32 entryCount = le32(chunk + 12);
    const quint32 entriesStart = le32(chunk + 16);
    const quint32 configSize = le32(chunk + 20);
    if (header < 24 || header > entriesStart || entriesStart > quint32(size)
        || configSize < 4 || configSize > header - 20)
        return false;

    const bool sparse = flags & 0x01;
    const bool offset16 = !sparse && (flags & 0x02);
    const quint32 stride = offset16 ? 2 : 4;
    if (entryCount > (entriesStart - header) / stride || (!sparse && index >= entryCount))
        return false;

    const uchar *offsets = chunk + header;
    quint32 offset = NoIndex;
    if (sparse) {
        // Sparse entryCount is the number of pairs, not the largest ID.
        for (quint32 i = 0; i < entryCount; ++i) {
            if (le16(offsets + i * 4) == index) {
                offset = quint32(le16(offsets + i * 4 + 2)) * 4;
                break;
            }
        }
    } else if (offset16) {
        const quint16 raw = le16(offsets + index * 2);
        if (raw != 0xffff)
            offset = quint32(raw) * 4;
    } else {
        offset = le32(offsets + index * 4);
    }

    const quint32 entriesSize = quint32(size) - entriesStart;
    if (offset > entriesSize || entriesSize - offset < 8)
        return false;
    const uchar *entry = chunk + entriesStart + offset;
    const quint16 entryFlags = le16(entry + 2);
    if (entryFlags & 0x0001)
        return false;
    if (entryFlags & 0x0008) {
        // Compact entry: {u16 key, u8 flags, u8 type, u32 data}.
        out->value.type = entry[3];
        out->value.data = le32(entry + 4);
    } else {
        const quint32 entrySize = le16(entry);
        if (entrySize < 8 || entrySize > entriesSize - offset - 8)
            return false;
        const uchar *value = entry + entrySize;
        out->value.type = value[3];
        out->value.data = le32(value + 4);
    }

    const uchar *config = chunk + 20;
    out->density = configSize >= 16 ? le16(config + 14) : 0;
    out->sdk = configSize >= 28 ? le16(config + 24) : 0;
    out->locale = localeOf(config, int(configSize));
    return true;
}

} // namespace

bool ResourceTable::parse(const QByteArray &data, QString *error)
{
    m_valid = false;
    m_globalStrings.clear();
    m_packages.clear();
    if (data.size() < 12 || le16(reinterpret_cast<const uchar *>(data.constData())) != ResTableType) {
        // Not an error: splits and some APKs have no table.
        return true;
    }
    m_data = data;
    const uchar *d = reinterpret_cast<const uchar *>(m_data.constData());
    const int total = int(le32(d + 4));
    int at = le16(d + 2);
    bool haveStrings = false;
    while (at + 8 <= data.size() && at + 8 <= total) {
        const uchar *chunk = d + at;
        const quint16 type = le16(chunk);
        const int size = int(le32(chunk + 4));
        if (size < 8 || at + size > data.size()) {
            *error = QStringLiteral("corrupt resources.arsc chunk at %1").arg(at);
            return true;
        }
        if (type == ResStringPoolType && !haveStrings) {
            if (!parseGlobalStrings(chunk, size, &m_globalStrings)) {
                *error = QStringLiteral("corrupt global string pool in resources.arsc");
                return true;
            }
            haveStrings = true;
        } else if (type == ResTablePackageType) {
            if (!parsePackage(chunk, size, error))
                return true;
        }
        at += size;
    }
    m_valid = haveStrings && !m_packages.isEmpty();
    return true;
}

bool ResourceTable::parsePackage(const uchar *at, int size, QString *error)
{
    Q_UNUSED(error);
    if (size < 284 || le16(at + 2) < 284)
        return true;
    Package package;
    package.id = quint8(le32(at + 8));
    package.offset = int(at - reinterpret_cast<const uchar *>(m_data.constData()));
    package.size = size;
    package.typeIdOffset = le16(at + 2) >= 288 ? le32(at + 284) : 0;
    m_packages.append(package);
    return true;
}

QList<ConfigValue> ResourceTable::values(quint32 id) const
{
    QList<ConfigValue> out;
    if (!m_valid)
        return out;
    const quint8 packageId = quint8(id >> 24);
    const quint8 typeId = quint8((id >> 16) & 0xff);
    const quint32 index = id & 0xffff;
    for (const Package &package : m_packages) {
        if (package.id != packageId)
            continue;
        const uchar *start = byte(package.offset);
        int at = le16(start + 2);
        while (at + 8 <= package.size) {
            const uchar *chunk = start + at;
            const quint16 type = le16(chunk);
            const int size = int(le32(chunk + 4));
            if (size < 8 || size > package.size - at)
                break;
            if (type == ResTableTypeType && size >= 24) {
                const quint8 cid = chunk[8];
                if (cid == typeId || (package.typeIdOffset != 0 && cid == typeId - package.typeIdOffset)) {
                    ConfigValue cv;
                    if (configValue(chunk, size, index, &cv))
                        out.append(cv);
                }
            }
            at += size;
        }
    }
    return out;
}

QString ResourceTable::globalString(quint32 index) const
{
    return index < quint32(m_globalStrings.size()) ? m_globalStrings.at(int(index)) : QString();
}

QString ResourceTable::stringValue(const ResValue &value) const
{
    return value.isString() ? globalString(value.data) : QString();
}

ResValue ResourceTable::defaultValue(quint32 id) const
{
    const QList<ConfigValue> all = values(id);
    ResValue fallback;
    for (const ConfigValue &cv : all) {
        if (cv.locale.isEmpty() && cv.density == 0 && cv.sdk == 0)
            return cv.value;
        if (!fallback.type)
            fallback = cv.value;
    }
    return fallback;
}

QString ResourceTable::resolveString(quint32 id) const
{
    quint32 current = id;
    for (int hop = 0; hop < 8; ++hop) {
        const ResValue value = defaultValue(current);
        if (value.isString())
            return stringValue(value);
        if (!value.isReference())
            return QString();
        current = value.data;
    }
    return QString();
}

} // namespace Apk
