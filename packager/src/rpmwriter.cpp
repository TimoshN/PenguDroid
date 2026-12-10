/*
 * RPM v3 container writer/reader implementation. See rpmwriter.h.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "rpmwriter.h"

#include <QBuffer>
#include <QCryptographicHash>
#include <QFile>
#include <QtEndian>

#include <zlib.h>

namespace Rpm {

namespace {

const char kHeaderMagic[3] = {0x8e, 0xad, 0xe8};
const char kLeadMagic[4] = {(char)0xed, (char)0xab, (char)0xee, (char)0xdb};
const int kRecordSize = 16;
const int kIndexEntrySize = 16;
const int kChunk = 256 * 1024;

QByteArray be32(quint32 value)
{
    QByteArray out(4, 0);
    qToBigEndian<quint32>(value, reinterpret_cast<uchar *>(out.data()));
    return out;
}

QByteArray be32(qint32 value)
{
    return be32(static_cast<quint32>(value));
}

quint32 readBe32(const uchar *at)
{
    return qFromBigEndian<quint32>(at);
}

qint32 readBe32Signed(const uchar *at)
{
    return static_cast<qint32>(qFromBigEndian<quint32>(at));
}

QByteArray hex(const QByteArray &bytes)
{
    return bytes.toHex();
}

/** A list of `count` copies of `value` (QList gained such a constructor only in Qt 5.14). */
template <typename T> QList<T> filled(int count, const T &value)
{
    QList<T> list;
    for (int i = 0; i < count; ++i)
        list.append(value);
    return list;
}

bool writeAll(QIODevice *device, const char *data, qint64 len)
{
    qint64 written = 0;
    while (written < len) {
        qint64 n = device->write(data + written, len - written);
        if (n < 0) {
            return false;
        }
        if (n == 0) {
            return false;
        }
        written += n;
    }
    return true;
}

bool writeAll(QIODevice *device, const QByteArray &bytes)
{
    return writeAll(device, bytes.constData(), bytes.size());
}

bool decodeValue(quint32 type, quint32 count, const uchar *store, int storeLen,
                 HeaderValue *out, QString *error)
{
    auto need = [&](int bytes) -> bool {
        if (bytes > storeLen) {
            *error = QStringLiteral("tag data of %1 bytes overruns the store").arg(bytes);
            return false;
        }
        return true;
    };
    switch (type) {
    case HeaderValue::Null:
        *out = HeaderValue::bin(QByteArray());
        return true;
    case HeaderValue::Char:
    case HeaderValue::Int8: {
        if (!need(int(count)))
            return false;
        QList<qint32> values;
        values.reserve(int(count));
        for (quint32 i = 0; i < count; ++i)
            values.append(qint32(qint8(store[i])));
        *out = HeaderValue::int8(values);
        return true;
    }
    case HeaderValue::Int16: {
        if (!need(int(count) * 2))
            return false;
        QList<qint16> values;
        values.reserve(int(count));
        for (quint32 i = 0; i < count; ++i)
            values.append(qint16(qFromBigEndian<quint16>(store + i * 2)));
        *out = HeaderValue::int16(values);
        return true;
    }
    case HeaderValue::Int32: {
        if (!need(int(count) * 4))
            return false;
        QList<qint32> values;
        values.reserve(int(count));
        for (quint32 i = 0; i < count; ++i)
            values.append(readBe32Signed(store + i * 4));
        *out = HeaderValue::int32(values);
        return true;
    }
    case HeaderValue::Int64: {
        if (!need(int(count) * 8))
            return false;
        QList<qint64> values;
        values.reserve(int(count));
        for (quint32 i = 0; i < count; ++i) {
            quint64 hi = readBe32(store + i * 8);
            quint64 lo = readBe32(store + i * 8 + 4);
            values.append(qint64((hi << 32) | lo));
        }
        *out = HeaderValue::int64(values);
        return true;
    }
    case HeaderValue::Bin:
        if (!need(int(count)))
            return false;
        *out = HeaderValue::bin(QByteArray(reinterpret_cast<const char *>(store), int(count)));
        return true;
    case HeaderValue::String:
    case HeaderValue::StringArray:
    case HeaderValue::I18nString: {
        const int wanted = type == HeaderValue::String ? 1 : int(count);
        QList<QByteArray> values;
        values.reserve(wanted);
        int cursor = 0;
        for (int i = 0; i < wanted; ++i) {
            int end = cursor;
            while (end < storeLen && store[end] != 0)
                ++end;
            if (end >= storeLen) {
                *error = QStringLiteral("unterminated string in header store");
                return false;
            }
            values.append(QByteArray(reinterpret_cast<const char *>(store + cursor), end - cursor));
            cursor = end + 1;
        }
        if (type == HeaderValue::String)
            *out = HeaderValue::string(values.value(0));
        else if (type == HeaderValue::StringArray)
            *out = HeaderValue::strings(values);
        else
            *out = HeaderValue::i18nList(values);
        return true;
    }
    default:
        *error = QStringLiteral("unknown header value type %1").arg(type);
        return false;
    }
}

} // namespace

// ---------------------------------------------------------------------------
// HeaderValue
// ---------------------------------------------------------------------------

HeaderValue HeaderValue::int8(const QList<qint32> &values)
{
    HeaderValue v;
    v.m_type = Int8;
    v.m_i32 = values;
    return v;
}

HeaderValue HeaderValue::i18nList(const QList<QByteArray> &values)
{
    HeaderValue v;
    v.m_type = I18nString;
    v.m_strings = values;
    return v;
}

HeaderValue HeaderValue::int32(const QList<qint32> &values)
{
    HeaderValue v;
    v.m_type = Int32;
    v.m_i32 = values;
    return v;
}

HeaderValue HeaderValue::int16(const QList<qint16> &values)
{
    HeaderValue v;
    v.m_type = Int16;
    v.m_i16 = values;
    return v;
}

HeaderValue HeaderValue::int64(const QList<qint64> &values)
{
    HeaderValue v;
    v.m_type = Int64;
    v.m_i64 = values;
    return v;
}

HeaderValue HeaderValue::int32One(qint32 value)
{
    return int32(QList<qint32>() << value);
}

HeaderValue HeaderValue::string(const QByteArray &value)
{
    HeaderValue v;
    v.m_type = String;
    v.m_strings << value;
    return v;
}

HeaderValue HeaderValue::string(const QString &value)
{
    return string(value.toUtf8());
}

HeaderValue HeaderValue::strings(const QList<QByteArray> &values)
{
    HeaderValue v;
    v.m_type = StringArray;
    v.m_strings = values;
    return v;
}

HeaderValue HeaderValue::strings(const QStringList &values)
{
    QList<QByteArray> list;
    for (const QString &s : values)
        list << s.toUtf8();
    return strings(list);
}

HeaderValue HeaderValue::i18n(const QString &value)
{
    HeaderValue v;
    v.m_type = I18nString;
    v.m_strings << value.toUtf8();
    return v;
}

HeaderValue HeaderValue::bin(const QByteArray &value)
{
    HeaderValue v;
    v.m_type = Bin;
    v.m_raw = value;
    return v;
}

quint32 HeaderValue::count() const
{
    switch (m_type) {
    case Int8:
    case Int32: return quint32(m_i32.size());
    case Int16: return quint32(m_i16.size());
    case Int64: return quint32(m_i64.size());
    case String: return 1; // rpm records one element for a scalar string
    case Bin: return quint32(m_raw.size());
    case StringArray:
    case I18nString: return quint32(m_strings.size());
    default: return 0;
    }
}

int HeaderValue::alignment() const
{
    switch (m_type) {
    case Int16: return 2;
    case Int32: return 4;
    case Int64: return 8;
    default: return 1;
    }
}

QByteArray HeaderValue::data() const
{
    QByteArray out;
    switch (m_type) {
    case Int8:
        for (qint32 v : m_i32)
            out.append(char(qint8(v)));
        break;
    case Int16:
        for (qint16 v : m_i16) {
            char b[2];
            qToBigEndian<quint16>(quint16(v), reinterpret_cast<uchar *>(b));
            out.append(b, 2);
        }
        break;
    case Int32:
        for (qint32 v : m_i32)
            out.append(be32(v));
        break;
    case Int64:
        for (qint64 v : m_i64) {
            out.append(be32(quint32(quint64(v) >> 32)));
            out.append(be32(quint32(quint64(v) & 0xffffffffULL)));
        }
        break;
    case String:
        if (!m_strings.isEmpty()) {
            out.append(m_strings.first());
            out.append('\0');
        }
        break;
    case Bin:
        out.append(m_raw);
        break;
    case StringArray:
    case I18nString:
        for (const QByteArray &s : m_strings) {
            out.append(s);
            out.append('\0');
        }
        break;
    default:
        break;
    }
    return out;
}

bool HeaderValue::operator==(const HeaderValue &other) const
{
    return m_type == other.m_type && m_raw == other.m_raw && m_strings == other.m_strings
           && m_i32 == other.m_i32 && m_i16 == other.m_i16 && m_i64 == other.m_i64;
}

// ---------------------------------------------------------------------------
// Header
// ---------------------------------------------------------------------------

Header::Header(quint32 region)
    : m_region(region)
{
}

void Header::add(quint32 tag, const HeaderValue &value)
{
    m_tags.insert(tag, value);
}

void Header::remove(quint32 tag)
{
    m_tags.remove(tag);
}

const HeaderValue *Header::get(quint32 tag) const
{
    auto it = m_tags.constFind(tag);
    return it == m_tags.constEnd() ? nullptr : &it.value();
}

QString Header::getStr(quint32 tag) const
{
    const HeaderValue *v = get(tag);
    return v && v->isString() ? QString::fromUtf8(v->asString()) : QString();
}

QList<quint32> Header::tags() const
{
    QList<quint32> list = m_tags.keys();
    std::sort(list.begin(), list.end());
    return list;
}

bool Header::encode(QByteArray *out, QString *error) const
{
    const QList<quint32> list = tags();
    if (!list.isEmpty() && list.first() <= m_region) {
        *error = QStringLiteral("tag %1 would sort before the region trailer %2")
                     .arg(list.first()).arg(m_region);
        return false;
    }
    const int entries = list.size() + 1;
    QByteArray index;
    index.resize(kIndexEntrySize); // placeholder for the trailer entry
    QByteArray store;
    QVector<int> offsets;
    offsets.reserve(list.size());
    for (quint32 tag : list) {
        const HeaderValue &value = m_tags.value(tag);
        const QByteArray data = value.data();
        for (int pad = int(store.size() % value.alignment()); pad != 0; pad = int(store.size() % value.alignment()))
            store.append(char(0));
        offsets.append(store.size());
        store.append(data);
    }
    const int trailerOffset = store.size();
    // Region trailer blob: tag, BIN, negative span of the whole index, 16.
    store.append(be32(m_region));
    store.append(be32(HeaderValue::Bin));
    store.append(be32(-entries * kIndexEntrySize));
    store.append(be32(kIndexEntrySize));
    // Trailer index entry (first, lowest tag).
    index.replace(0, 4, be32(m_region));
    index.replace(4, 4, be32(HeaderValue::Bin));
    index.replace(8, 4, be32(trailerOffset));
    index.replace(12, 4, be32(kIndexEntrySize));
    for (int i = 0; i < list.size(); ++i) {
        const HeaderValue &value = m_tags.value(list.at(i));
        index.append(be32(list.at(i)));
        index.append(be32(value.type()));
        index.append(be32(offsets.at(i)));
        index.append(be32(value.count()));
    }

    out->clear();
    out->reserve(kRecordSize + index.size() + store.size());
    out->append(kHeaderMagic, 3);
    out->append(char(1)); // version
    out->append(QByteArray(4, '\0'));
    out->append(be32(quint32(entries)));
    out->append(be32(quint32(store.size())));
    out->append(index);
    out->append(store);
    return true;
}

bool Header::parse(const QByteArray &bytes, Header *header, int *used, QString *error)
{
    if (bytes.size() < kRecordSize) {
        *error = QStringLiteral("truncated header record");
        return false;
    }
    if (memcmp(bytes.constData(), kHeaderMagic, 3) != 0) {
        *error = QStringLiteral("bad header magic");
        return false;
    }
    if ((uchar(bytes.at(3)) & 0x7f) != 1) {
        *error = QStringLiteral("unsupported header version %1").arg(uchar(bytes.at(3)));
        return false;
    }
    const uchar *raw = reinterpret_cast<const uchar *>(bytes.constData());
    const quint32 entries = readBe32(raw + 8);
    const quint32 storeLen = readBe32(raw + 12);
    const qint64 indexEnd = qint64(kRecordSize) + qint64(entries) * kIndexEntrySize;
    const qint64 total = indexEnd + storeLen;
    if (total > bytes.size()) {
        *error = QStringLiteral("truncated header");
        return false;
    }
    Header parsed;
    bool trailerSeen = false;
    for (quint32 position = 0; position < entries; ++position) {
        const uchar *at = raw + kRecordSize + position * kIndexEntrySize;
        const quint32 tag = readBe32(at);
        const quint32 kind = readBe32(at + 4);
        const qint32 offset = readBe32Signed(at + 8);
        const quint32 count = readBe32(at + 12);
        const bool isRegion = (tag == Tag::Headersignatures || tag == Tag::Headerimmutable)
                              && kind == HeaderValue::Bin && count == kIndexEntrySize;
        if (isRegion) {
            if (trailerSeen || offset < 0 || offset + kIndexEntrySize > int(storeLen)) {
                *error = QStringLiteral("corrupt region trailer for tag %1").arg(tag);
                return false;
            }
            const uchar *blob = raw + indexEnd + offset;
            const qint32 span = -qint32(readBe32(blob + 8));
            if (readBe32(blob) != tag || readBe32(blob + 4) != HeaderValue::Bin
                || span <= 0 || span / kIndexEntrySize != qint32(entries)
                || readBe32(blob + 12) != quint32(kIndexEntrySize)) {
                *error = QStringLiteral("corrupt region trailer for tag %1").arg(tag);
                return false;
            }
            trailerSeen = true;
            parsed.m_region = tag;
            continue;
        }
        if (offset < 0) {
            *error = QStringLiteral("tag %1 has a negative offset").arg(tag);
            return false;
        }
        HeaderValue value;
        if (!decodeValue(kind, count, raw + indexEnd + offset, int(storeLen) - offset, &value, error))
            return false;
        parsed.m_tags.insert(tag, value);
    }
    *header = parsed;
    *used = int(total);
    return true;
}

bool Header::operator==(const Header &other) const
{
    return m_region == other.m_region && m_tags == other.m_tags;
}

// ---------------------------------------------------------------------------
// PackageInfo
// ---------------------------------------------------------------------------

QString PackageInfo::archProvideSuffix(const QString &arch)
{
    if (arch == QLatin1String("aarch64"))
        return QStringLiteral("aarch-64");
    if (arch == QLatin1String("armv7hl") || arch == QLatin1String("armv7l") || arch == QLatin1String("armv6l"))
        return QStringLiteral("armv7hl-32");
    if (arch == QLatin1String("x86_64"))
        return QStringLiteral("x86-64");
    if (arch == QLatin1String("i486") || arch == QLatin1String("i586") || arch == QLatin1String("i686"))
        return QStringLiteral("x86-32");
    return QString();
}

QList<Dependency> PackageInfo::selfProvides() const
{
    QList<Dependency> out;
    Dependency self;
    self.name = name;
    self.version = evr();
    self.flags = SenseEqual;
    out.append(self);
    const QString suffix = archProvideSuffix(arch);
    if (!suffix.isEmpty()) {
        Dependency archSpecific = self;
        archSpecific.name = name + QLatin1Char('(') + suffix + QLatin1Char(')');
        out.append(archSpecific);
    }
    return out;
}

QList<Dependency> PackageInfo::standardRpmlibRequires()
{
    const qint32 flags = SenseRpmlib | SenseLess | SenseEqual;
    QList<Dependency> out;
    const char *names[] = {"rpmlib(CompressedFileNames)", "rpmlib(FileDigests)",
                           "rpmlib(PayloadFilesHavePrefix)"};
    const char *versions[] = {"3.0.4-1", "4.6.0-1", "4.0-1"};
    for (int i = 0; i < 3; ++i) {
        Dependency d;
        d.name = QString::fromLatin1(names[i]);
        d.version = QString::fromLatin1(versions[i]);
        d.flags = flags;
        out.append(d);
    }
    return out;
}

// ---------------------------------------------------------------------------
// Lead
// ---------------------------------------------------------------------------

QByteArray Lead::encode() const
{
    QByteArray lead(LeadSize, '\0');
    memcpy(lead.data(), kLeadMagic, 4);
    lead[4] = 3; // major
    lead[5] = 0; // minor
    lead[6] = 0; // binary package
    qToBigEndian<quint16>(archNum, reinterpret_cast<uchar *>(lead.data() + 7));
    const QByteArray nameBytes = name.toUtf8();
    const int keep = qMin(nameBytes.size(), 66);
    memcpy(lead.data() + 10, nameBytes.constData(), size_t(keep));
    qToBigEndian<quint16>(5, reinterpret_cast<uchar *>(lead.data() + 78)); // OS: linux
    return lead;
}

bool Lead::parse(const QByteArray &bytes, Lead *lead, QString *error)
{
    if (bytes.size() < LeadSize) {
        *error = QStringLiteral("truncated lead");
        return false;
    }
    if (memcmp(bytes.constData(), kLeadMagic, 4) != 0) {
        *error = QStringLiteral("not an RPM (bad lead magic)");
        return false;
    }
    if (uchar(bytes.at(4)) != 3 || uchar(bytes.at(6)) != 0) {
        *error = QStringLiteral("unsupported RPM lead: version %1.%2, type %3")
                     .arg(uchar(bytes.at(4))).arg(uchar(bytes.at(5))).arg(uchar(bytes.at(6)));
        return false;
    }
    Lead parsed;
    parsed.archNum = qFromBigEndian<quint16>(reinterpret_cast<const uchar *>(bytes.constData() + 7));
    int end = 10;
    while (end < 76 && bytes.at(end) != '\0')
        ++end;
    parsed.name = QString::fromUtf8(bytes.mid(10, end - 10));
    *lead = parsed;
    return true;
}

// ---------------------------------------------------------------------------
// Header construction
// ---------------------------------------------------------------------------

static void appendDependencyTags(Header *header, quint32 nameTag, quint32 flagsTag,
                                 quint32 versionTag, const QList<Dependency> &deps)
{
    if (deps.isEmpty())
        return;
    QList<QByteArray> names;
    QList<QByteArray> versions;
    QList<qint32> flags;
    for (const Dependency &d : deps) {
        names << d.name.toUtf8();
        versions << d.version.toUtf8();
        flags << d.flags;
    }
    header->add(nameTag, HeaderValue::strings(names));
    header->add(flagsTag, HeaderValue::int32(flags));
    header->add(versionTag, HeaderValue::strings(versions));
}

bool buildHeader(const PackageInfo &info, const QList<FileEntry> &entries,
                 const PayloadInfo &payload, QByteArray *out, QString *error)
{
    Header header(Tag::Headerimmutable);
    header.add(Tag::HeaderI18nTable, HeaderValue::strings(QStringList() << QStringLiteral("C")));
    header.add(Tag::Name, HeaderValue::string(info.name));
    header.add(Tag::Version, HeaderValue::string(info.version));
    header.add(Tag::Release, HeaderValue::string(info.release));
    header.add(Tag::Summary, HeaderValue::i18n(info.summary));
    header.add(Tag::Description, HeaderValue::i18n(info.description));
    header.add(Tag::BuildTime, HeaderValue::int32One(qint32(info.buildTime)));
    header.add(Tag::BuildHost, HeaderValue::string(info.buildHost));
    header.add(Tag::License, HeaderValue::string(info.license));
    if (!info.packager.isEmpty())
        header.add(Tag::Packager, HeaderValue::string(info.packager));
    header.add(Tag::Group, HeaderValue::i18n(info.group));
    if (!info.url.isEmpty())
        header.add(Tag::Url, HeaderValue::string(info.url));
    header.add(Tag::Os, HeaderValue::string(info.os));
    header.add(Tag::Arch, HeaderValue::string(info.arch));
    if (!info.sourceRpm.isEmpty())
        header.add(Tag::SourceRpm, HeaderValue::string(info.sourceRpm));
    header.add(Tag::PayloadFormat, HeaderValue::string(QStringLiteral("cpio")));
    header.add(Tag::PayloadCompressor, HeaderValue::string(info.payloadCompressor));
    header.add(Tag::PayloadFlags, HeaderValue::string(info.payloadFlags));
    header.add(Tag::Platform, HeaderValue::string(info.platform));
    header.add(Tag::RpmVersion, HeaderValue::string(info.rpmVersion));
    if (!info.vendor.isEmpty())
        header.add(Tag::Vendor, HeaderValue::string(info.vendor));
    if (!info.changelog.isEmpty()) {
        QList<qint32> times;
        QStringList names;
        QStringList texts;
        for (const ChangelogEntry &c : info.changelog) {
            times << qint32(c.time);
            names << c.name;
            texts << c.text;
        }
        header.add(Tag::ChangelogTime, HeaderValue::int32(times));
        header.add(Tag::ChangelogName, HeaderValue::strings(names));
        header.add(Tag::ChangelogText, HeaderValue::strings(texts));
    }
    appendDependencyTags(&header, Tag::ProvideName, Tag::ProvideFlags, Tag::ProvideVersion, info.provides);
    appendDependencyTags(&header, Tag::RequireName, Tag::RequireFlags, Tag::RequireVersion, info.requires);
    header.add(Tag::Encoding, HeaderValue::string(QStringLiteral("utf-8")));
    header.add(Tag::PayloadDigest, HeaderValue::strings(QList<QByteArray>() << payload.sha256Compressed));
    header.add(Tag::PayloadDigestAlgo, HeaderValue::int32One(DigestAlgoSha256));
    header.add(Tag::PayloadDigestAlt, HeaderValue::strings(QList<QByteArray>() << payload.sha256Uncompressed));

    // File table.
    QStringList dirnames;
    for (const FileEntry &entry : entries) {
        QString dir = entry.path.section(QLatin1Char('/'), 0, -2);
        dirnames << (dir.isEmpty() ? QStringLiteral("/") : QLatin1Char('/') + dir + QLatin1Char('/'));
    }
    dirnames.removeDuplicates();
    dirnames.sort();
    auto dirIndex = [&](const QString &dir) -> qint32 {
        const QString key = dir.isEmpty() ? QStringLiteral("/") : QLatin1Char('/') + dir + QLatin1Char('/');
        return qint32(dirnames.indexOf(key));
    };

    QList<qint32> sizes;
    QList<qint16> modes;
    QList<qint32> mtimes;
    QList<QByteArray> digests;
    QList<qint32> colors;
    QList<qint32> dirindexes;
    QList<QByteArray> basenames;
    QList<qint32> inodes;
    quint64 total = 0;
    for (const FileEntry &entry : entries) {
        if (entry.size > 0xffffffffULL) {
            *error = QStringLiteral("`%1` is too large for a 32-bit rpm file table").arg(entry.path);
            return false;
        }
        total += entry.size;
        sizes << qint32(entry.size);
        modes << qint16(quint16(entry.mode));
        mtimes << 0;
        digests << entry.sha256;
        colors << qint32(entry.kind == FileEntry::Elf64  ? FileColorElf64
                         : entry.kind == FileEntry::Elf32 ? FileColorElf32
                                                          : 0);
        const int slash = entry.path.lastIndexOf(QLatin1Char('/'));
        const QString dir = slash < 0 ? QString() : entry.path.left(slash);
        const QString base = slash < 0 ? entry.path : entry.path.mid(slash + 1);
        dirindexes << dirIndex(dir);
        basenames << base.toUtf8();
        inodes << qint32(entry.ino);
    }
    if (total > 0xffffffffULL) {
        *error = QStringLiteral("package contents exceed 4 GiB");
        return false;
    }
    const int n = entries.size();
    header.add(Tag::Size, HeaderValue::int32One(qint32(total)));
    header.add(Tag::FileSizes, HeaderValue::int32(sizes));
    header.add(Tag::FileModes, HeaderValue::int16(modes));
    header.add(Tag::FileRdevs, HeaderValue::int16(filled<qint16>(n, 0)));
    header.add(Tag::FileMtimes, HeaderValue::int32(mtimes));
    header.add(Tag::FileDigests, HeaderValue::strings(digests));
    header.add(Tag::FileLinktos, HeaderValue::strings(filled<QByteArray>(n, QByteArray())));
    header.add(Tag::FileFlags, HeaderValue::int32(filled<qint32>(n, 0)));
    header.add(Tag::FileUsername, HeaderValue::strings(filled<QByteArray>(n, QByteArray("root"))));
    header.add(Tag::FileGroupname, HeaderValue::strings(filled<QByteArray>(n, QByteArray("root"))));
    header.add(Tag::FileVerifyFlags, HeaderValue::int32(filled<qint32>(n, -1)));
    header.add(Tag::FileDevices, HeaderValue::int32(filled<qint32>(n, 1)));
    header.add(Tag::FileInodes, HeaderValue::int32(inodes));
    header.add(Tag::FileLangs, HeaderValue::strings(filled<QByteArray>(n, QByteArray())));
    header.add(Tag::DirIndexes, HeaderValue::int32(dirindexes));
    header.add(Tag::BaseNames, HeaderValue::strings(basenames));
    header.add(Tag::DirNames, HeaderValue::strings(dirnames));
    header.add(Tag::FileColors, HeaderValue::int32(colors));
    header.add(Tag::FileDigestAlgo, HeaderValue::int32One(DigestAlgoSha256));

    return header.encode(out, error);
}

// ---------------------------------------------------------------------------
// CpioWriter
// ---------------------------------------------------------------------------

CpioWriter::CpioWriter(QIODevice *sink)
    : m_sink(sink)
    , m_streamHash(new QCryptographicHash(QCryptographicHash::Sha256))
{
}

CpioWriter::~CpioWriter()
{
    delete m_streamHash;
}

bool CpioWriter::emitBytes(const QByteArray &bytes)
{
    if (!writeAll(m_sink, bytes))
        return false;
    m_streamHash->addData(bytes);
    m_written += quint64(bytes.size());
    return true;
}

bool CpioWriter::padTo(quint64 boundary)
{
    const quint64 rem = m_written % boundary;
    if (rem == 0)
        return true;
    return emitBytes(QByteArray(int(boundary - rem), '\0'));
}

bool CpioWriter::writeHeader(const QString &name, quint32 ino, quint32 mode, quint64 size)
{
    // Entries carry the "./" prefix rpm records `rpmlib(PayloadFilesHavePrefix)`
    // for; the trailer itself is the bare "TRAILER!!!" that cpio looks for.
    const QByteArray prefix = name == QStringLiteral("TRAILER!!!") ? QByteArray() : QByteArray("./");
    const QByteArray nameBytes = prefix + name.toUtf8() + '\0';
    const quint64 fields[13] = {ino, mode, 0, 0, 1, 0, size, 0, 0, 0, 0, quint64(nameBytes.size()), 0};
    QByteArray bytes("070701");
    for (int i = 0; i < 13; ++i)
        bytes += QString::asprintf("%08llx", fields[i]).toLatin1();
    bytes.append(nameBytes);
    if (!emitBytes(bytes))
        return false;
    return padTo(4);
}

bool CpioWriter::checkPath(const QString &path)
{
    if (path.isEmpty() || path.startsWith(QLatin1Char('/')) || path.endsWith(QLatin1Char('/'))
        || path.contains(QChar::Null))
        return false;
    for (const QString &part : path.split(QLatin1Char('/')))
        if (part.isEmpty() || part == QLatin1String(".") || part == QLatin1String(".."))
            return false;
    return true;
}

bool CpioWriter::addDirectory(const QString &path, quint32 mode, QString *error)
{
    if (!checkPath(path)) {
        *error = QStringLiteral("unsafe archive path `%1`").arg(path);
        return false;
    }
    const quint32 ino = m_nextIno++;
    // The archive mode carries the type bits (S_IFDIR), as rpmbuild writes them.
    const quint32 fullMode = (mode & 00007777) | 000040000;
    if (!writeHeader(path, ino, fullMode, 0)) {
        *error = QStringLiteral("cannot write directory entry `%1`").arg(path);
        return false;
    }
    FileEntry entry;
    entry.path = path;
    entry.mode = fullMode;
    entry.ino = ino;
    entry.kind = FileEntry::Directory;
    m_entries.append(entry);
    return true;
}

bool CpioWriter::addFile(const QString &path, quint32 mode, quint64 size, QIODevice *source,
                         QString *error)
{
    if (!checkPath(path)) {
        *error = QStringLiteral("unsafe archive path `%1`").arg(path);
        return false;
    }
    if (!source->isOpen() && !source->isReadable()) {
        *error = QStringLiteral("source for `%1` is not readable").arg(path);
        return false;
    }
    const quint32 ino = m_nextIno++;
    // The archive mode carries the type bits (S_IFREG), as rpmbuild writes them.
    const quint32 fullMode = (mode & 00007777) | 0000100000;
    if (!writeHeader(path, ino, fullMode, size)) {
        *error = QStringLiteral("cannot write header for `%1`").arg(path);
        return false;
    }
    QCryptographicHash digest(QCryptographicHash::Sha256);
    QByteArray buffer;
    buffer.resize(kChunk);
    quint64 remaining = size;
    FileEntry::Kind kind = FileEntry::Regular;
    bool first = true;
    while (remaining > 0) {
        const qint64 want = qMin(qint64(kChunk), qint64(remaining));
        qint64 filled = 0;
        while (filled < want) {
            const qint64 n = source->read(buffer.data() + filled, want - filled);
            if (n < 0) {
                *error = QStringLiteral("read error while packing `%1`: %2")
                             .arg(path, source->errorString());
                return false;
            }
            if (n == 0) {
                *error = QStringLiteral("`%1` ended %2 bytes early").arg(path).arg(remaining - filled);
                return false;
            }
            filled += n;
        }
        const QByteArray chunk(buffer.constData(), int(filled));
        if (first) {
            if (filled >= 5 && chunk.startsWith("\x7f" "ELF"))
                kind = uchar(chunk.at(4)) == 1 ? FileEntry::Elf32 : FileEntry::Elf64;
            first = false;
        }
        digest.addData(chunk);
        if (!emitBytes(chunk)) {
            *error = QStringLiteral("write error while packing `%1`").arg(path);
            return false;
        }
        remaining -= quint64(filled);
    }
    if (!padTo(4)) {
        *error = QStringLiteral("write error while padding `%1`").arg(path);
        return false;
    }
    FileEntry entry;
    entry.path = path;
    entry.mode = fullMode;
    entry.size = size;
    entry.sha256 = hex(digest.result());
    entry.ino = ino;
    entry.kind = kind;
    m_entries.append(entry);
    return true;
}

bool CpioWriter::addBytes(const QString &path, quint32 mode, const QByteArray &bytes, QString *error)
{
    QBuffer buffer;
    buffer.setData(bytes);
    buffer.open(QIODevice::ReadOnly);
    return addFile(path, mode, quint64(bytes.size()), &buffer, error);
}

bool CpioWriter::finish(QString *error)
{
    if (!writeHeader(QStringLiteral("TRAILER!!!"), 0, 0, 0) || !padTo(4)) {
        *error = QStringLiteral("cannot write the archive trailer");
        return false;
    }
    m_size = m_written;
    m_sha256 = hex(m_streamHash->result());
    return true;
}

// ---------------------------------------------------------------------------
// GzipEncoder
// ---------------------------------------------------------------------------

GzipEncoder::GzipEncoder(QIODevice *sink, int level, QObject *parent)
    : QIODevice(parent)
    , m_sink(sink)
    , m_level(level)
    , m_out(kChunk, '\0')
{
}

GzipEncoder::~GzipEncoder()
{
    if (m_zstream) {
        z_stream *zs = static_cast<z_stream *>(m_zstream);
        deflateEnd(zs);
        delete zs;
    }
}

bool GzipEncoder::open(QString *error)
{
    z_stream *zs = new z_stream;
    memset(zs, 0, sizeof(*zs));
    // 15 window bits + 16 asks zlib for a gzip wrapper.
    if (deflateInit2(zs, m_level, Z_DEFLATED, 15 + 16, 8, Z_DEFAULT_STRATEGY) != Z_OK) {
        delete zs;
        *error = QStringLiteral("deflateInit2 failed");
        return false;
    }
    m_zstream = zs;
    m_open = true;
    setOpenMode(QIODevice::WriteOnly | QIODevice::Unbuffered);
    return true;
}

qint64 GzipEncoder::readData(char *, qint64)
{
    return -1;
}

bool GzipEncoder::pump(const char *data, qint64 len, int flush, QString *error)
{
    z_stream *zs = static_cast<z_stream *>(m_zstream);
    zs->next_in = reinterpret_cast<Bytef *>(const_cast<char *>(data));
    zs->avail_in = uInt(len);
    while (true) {
        zs->next_out = reinterpret_cast<Bytef *>(m_out.data());
        zs->avail_out = uInt(m_out.size());
        const int rc = deflate(zs, flush);
        const int produced = int(m_out.size()) - int(zs->avail_out);
        if (produced > 0) {
            if (!writeAll(m_sink, m_out.constData(), produced)) {
                *error = m_sink->errorString();
                return false;
            }
            m_compressed += quint64(produced);
        }
        if (rc == Z_STREAM_END)
            return flush == Z_FINISH;
        if (rc != Z_OK && rc != Z_BUF_ERROR) {
            *error = QStringLiteral("deflate failed (zlib error %1)").arg(rc);
            return false;
        }
        if (flush == Z_FINISH)
            continue; // keep draining until zlib reports the end of stream
        if (zs->avail_in == 0)
            return true;
        if (produced == 0) {
            *error = QStringLiteral("deflate made no progress");
            return false;
        }
    }
}

qint64 GzipEncoder::writeData(const char *data, qint64 len)
{
    if (!m_open || len <= 0)
        return len;
    QString error;
    if (!pump(data, len, Z_NO_FLUSH, &error)) {
        setErrorString(error);
        return -1;
    }
    for (qint64 at = 0; at < len; at += 1 << 30) {
        const uInt n = uInt(qMin<qint64>(len - at, 1 << 30));
        m_crc = crc32(m_crc, reinterpret_cast<const Bytef *>(data + at), n);
    }
    m_raw += quint64(len);
    return len;
}

bool GzipEncoder::finish(QString *error)
{
    if (!m_open)
        return true;
    QString pumpError;
    if (!pump(nullptr, 0, Z_FINISH, &pumpError)) {
        *error = pumpError;
        return false;
    }
    z_stream *zs = static_cast<z_stream *>(m_zstream);
    deflateEnd(zs);
    delete zs;
    m_zstream = nullptr;
    m_open = false;
    setOpenMode(QIODevice::NotOpen);
    return true;
}

// ---------------------------------------------------------------------------
// RpmWriter
// ---------------------------------------------------------------------------

RpmWriter::RpmWriter(QIODevice *out, QObject *parent)
    : QIODevice(parent)
    , m_out(out)
    , m_md5(new QCryptographicHash(QCryptographicHash::Md5))
{
}

RpmWriter::~RpmWriter()
{
    delete m_md5;
}

RpmWriter *RpmWriter::create(QIODevice *out, const PackageInfo &info,
                             const QList<FileEntry> &entries, const PayloadInfo &payload,
                             QString *error)
{
    if (payload.compressedSize > 0xffffffffULL || payload.uncompressedSize > 0xffffffffULL) {
        *error = QStringLiteral("payload exceeds the 4 GiB limit of rpm v3 digests");
        return nullptr;
    }
    QByteArray headerBytes;
    if (!buildHeader(info, entries, payload, &headerBytes, error))
        return nullptr;
    const QByteArray headerSha1 = hex(QCryptographicHash::hash(headerBytes, QCryptographicHash::Sha1));
    const QByteArray headerSha256 = hex(QCryptographicHash::hash(headerBytes, QCryptographicHash::Sha256));
    Header sig = Header::signatureHeader();
    sig.add(Tag::SigSha1, HeaderValue::string(headerSha1));
    sig.add(Tag::SigSha256, HeaderValue::string(headerSha256));
    sig.add(Tag::SigSize, HeaderValue::int32One(qint32(headerBytes.size() + qint64(payload.compressedSize))));
    sig.add(Tag::SigMd5, HeaderValue::bin(QByteArray(16, '\0')));
    sig.add(Tag::SigPayloadSize, HeaderValue::int32One(qint32(payload.uncompressedSize)));
    QByteArray sigBytes;
    if (!sig.encode(&sigBytes, error))
        return nullptr;

    Lead lead;
    lead.name = info.name + QLatin1Char('-') + info.evr();
    if (!out->isSequential()) {
        if (!out->seek(0)) {
            *error = out->errorString();
            return nullptr;
        }
    }
    if (!writeAll(out, lead.encode()) || !writeAll(out, sigBytes)) {
        *error = out->errorString();
        return nullptr;
    }
    const int pad = int((8 - (LeadSize + sigBytes.size()) % 8) % 8);
    if (!writeAll(out, QByteArray(pad, '\0')) || !writeAll(out, headerBytes)) {
        *error = out->errorString();
        return nullptr;
    }
    RpmWriter *writer = new RpmWriter(out);
    writer->m_sig = sig;
    writer->m_sigLen = sigBytes.size();
    writer->m_md5->addData(headerBytes);
    writer->m_total = headerBytes.size();
    writer->setOpenMode(QIODevice::WriteOnly | QIODevice::Unbuffered);
    return writer;
}

qint64 RpmWriter::readData(char *, qint64)
{
    return -1;
}

qint64 RpmWriter::writeData(const char *data, qint64 len)
{
    const qint64 written = m_out->write(data, len);
    if (written > 0) {
        m_md5->addData(QByteArray(data, int(written)));
        m_total += written;
    }
    return written;
}

bool RpmWriter::finish(QString *error)
{
    const QByteArray digest = m_md5->result();
    Header real = m_sig;
    real.add(Tag::SigMd5, HeaderValue::bin(digest));
    QByteArray bytes;
    if (!real.encode(&bytes, error))
        return false;
    if (bytes.size() != m_sigLen) {
        *error = QStringLiteral("signature header changed size while finalising");
        return false;
    }
    if (m_out->isSequential() || !m_out->seek(LeadSize)) {
        *error = QStringLiteral("output must be seekable");
        return false;
    }
    if (!writeAll(m_out, bytes)) {
        *error = m_out->errorString();
        return false;
    }
    m_out->seek(m_out->size());
    return true;
}

// ---------------------------------------------------------------------------
// Reading / verification
// ---------------------------------------------------------------------------

namespace {

bool readExact(QIODevice *device, QByteArray *out, int size)
{
    out->resize(size);
    qint64 got = 0;
    while (got < size) {
        const qint64 n = device->read(out->data() + got, size - got);
        if (n <= 0)
            return false;
        got += n;
    }
    return true;
}

bool readHeaderFromDevice(QIODevice *device, Header *header, int *used, QString *error)
{
    QByteArray record;
    if (!readExact(device, &record, kRecordSize)) {
        *error = QStringLiteral("cannot read header record");
        return false;
    }
    const uchar *raw = reinterpret_cast<const uchar *>(record.constData());
    if (memcmp(raw, kHeaderMagic, 3) != 0) {
        *error = QStringLiteral("bad header magic");
        return false;
    }
    const quint32 entries = readBe32(raw + 8);
    const quint32 storeLen = readBe32(raw + 12);
    const qint64 rest = qint64(entries) * kIndexEntrySize + storeLen;
    if (rest > 1024LL * 1024 * 1024) {
        *error = QStringLiteral("header too large");
        return false;
    }
    QByteArray body;
    if (!readExact(device, &body, int(rest))) {
        *error = QStringLiteral("cannot read header body");
        return false;
    }
    return Header::parse(record + body, header, used, error);
}

} // namespace

bool PackageFile::read(QIODevice *device, PackageFile *out, QString *error)
{
    PackageFile parsed;
    QByteArray leadBytes;
    if (!readExact(device, &leadBytes, LeadSize) || !Lead::parse(leadBytes, &parsed.lead, error))
        return false;
    int used = 0;
    if (!readHeaderFromDevice(device, &parsed.signature, &used, error))
        return false;
    const int pad = int((8 - (LeadSize + used) % 8) % 8);
    if (pad > 0) {
        QByteArray padding;
        if (!readExact(device, &padding, pad)) {
            *error = QStringLiteral("cannot read padding");
            return false;
        }
    }
    parsed.headerOffset = LeadSize + used + pad;
    if (!readHeaderFromDevice(device, &parsed.header, &parsed.headerLen, error))
        return false;
    parsed.payloadOffset = parsed.headerOffset + parsed.headerLen;
    *out = parsed;
    return true;
}

bool PackageFile::readFile(const QString &path, PackageFile *out, QString *error)
{
    QFile file(path);
    if (!file.open(QIODevice::ReadOnly)) {
        *error = QStringLiteral("cannot open %1: %2").arg(path, file.errorString());
        return false;
    }
    return read(&file, out, error);
}

QList<FileInfo> PackageFile::files() const
{
    QList<FileInfo> list;
    const HeaderValue *dirs = header.get(Tag::DirNames);
    const HeaderValue *indexes = header.get(Tag::DirIndexes);
    const HeaderValue *modes = header.get(Tag::FileModes);
    const HeaderValue *sizes = header.get(Tag::FileSizes);
    const HeaderValue *bases = header.get(Tag::BaseNames);
    if (!dirs || !indexes || !modes || !bases)
        return list;
    const QList<QByteArray> dirList = dirs->asStringList();
    const QList<qint32> idx = indexes->asInt32List();
    const QList<qint16> modeList = modes->asInt16List();
    const QList<qint32> sizeList = sizes ? sizes->asInt32List() : QList<qint32>();
    const QList<QByteArray> baseList = bases->asStringList();
    for (int i = 0; i < baseList.size(); ++i) {
        FileInfo info;
        const QByteArray dir = idx.value(i) >= 0 && idx.value(i) < dirList.size()
                                   ? dirList.at(idx.value(i))
                                   : QByteArray();
        info.path = QString::fromUtf8(dir + baseList.at(i));
        info.mode = quint16(modeList.value(i));
        info.size = quint32(sizeList.value(i));
        info.isDir = (info.mode & 0170000) == 0040000;
        list.append(info);
    }
    return list;
}

bool verifyFile(const QString &path, QList<QPair<QString, bool>> *results, QString *error)
{
    PackageFile package;
    if (!PackageFile::readFile(path, &package, error))
        return false;
    QFile file(path);
    if (!file.open(QIODevice::ReadOnly)) {
        *error = file.errorString();
        return false;
    }
    if (!file.seek(package.headerOffset)) {
        *error = file.errorString();
        return false;
    }
    QByteArray headerBytes;
    if (!readExact(&file, &headerBytes, package.headerLen)) {
        *error = file.errorString();
        return false;
    }
    const QByteArray sha1 = QCryptographicHash::hash(headerBytes, QCryptographicHash::Sha1).toHex();
    const QByteArray sha256 = QCryptographicHash::hash(headerBytes, QCryptographicHash::Sha256).toHex();
    const QString storedSha1 = package.signature.getStr(Tag::SigSha1);
    const QString storedSha256 = package.signature.getStr(Tag::SigSha256);
    results->append(qMakePair(QStringLiteral("header SHA-1"), storedSha1 == QString::fromLatin1(sha1)));
    results->append(qMakePair(QStringLiteral("header SHA-256"), storedSha256 == QString::fromLatin1(sha256)));

    // Inflate the payload to find the end of the gzip member, so packages with
    // Aurora's trailing CMS block verify as well.
    if (!file.seek(package.payloadOffset)) {
        *error = file.errorString();
        return false;
    }
    QCryptographicHash md5(QCryptographicHash::Md5);
    md5.addData(headerBytes);
    QCryptographicHash rawDigest(QCryptographicHash::Sha256);
    QCryptographicHash compressedDigest(QCryptographicHash::Sha256);
    QByteArray input(kChunk, '\0');
    QByteArray output(kChunk, '\0');
    const qint64 first = file.read(input.data(), kChunk);
    if (first < 10) {
        *error = QStringLiteral("payload is empty");
        return false;
    }
    // gzip member header length
    int memberHeader = 10;
    if (uchar(input.at(0)) != 0x1f || uchar(input.at(1)) != 0x8b || uchar(input.at(2)) != 8) {
        *error = QStringLiteral("payload is not a gzip member");
        return false;
    }
    const uchar flags = uchar(input.at(3));
    if (flags & 0x04) {
        const int xlen = uchar(input.at(10)) | (uchar(input.at(11)) << 8);
        memberHeader += 2 + xlen;
    }
    for (int bit : {0x08, 0x10}) {
        if (flags & bit) {
            while (memberHeader < first && input.at(memberHeader) != '\0')
                ++memberHeader;
            ++memberHeader;
        }
    }
    if (flags & 0x02)
        memberHeader += 2;
    if (memberHeader >= first) {
        *error = QStringLiteral("truncated gzip header");
        return false;
    }
    compressedDigest.addData(input.constData(), memberHeader);
    md5.addData(input.constData(), memberHeader);
    qint64 compressedLen = memberHeader;

    z_stream zs;
    memset(&zs, 0, sizeof(zs));
    inflateInit2(&zs, -15);
    qint64 inPos = memberHeader;
    qint64 inLen = first;
    qint64 rawLen = 0;
    bool intact = true;
    bool done = false;
    while (!done) {
        if (inPos == inLen) {
            inLen = file.read(input.data(), kChunk);
            inPos = 0;
            if (inLen <= 0)
                break;
        }
        zs.next_in = reinterpret_cast<Bytef *>(input.data() + inPos);
        zs.avail_in = uInt(inLen - inPos);
        zs.next_out = reinterpret_cast<Bytef *>(output.data());
        zs.avail_out = uInt(output.size());
        const int rc = inflate(&zs, Z_NO_FLUSH);
        const qint64 consumed = (inLen - inPos) - zs.avail_in;
        const qint64 produced = qint64(output.size()) - zs.avail_out;
        compressedDigest.addData(input.constData() + inPos, int(consumed));
        md5.addData(input.constData() + inPos, int(consumed));
        compressedLen += consumed;
        rawDigest.addData(output.constData(), int(produced));
        rawLen += produced;
        inPos += consumed;
        if (rc == Z_STREAM_END) {
            done = true;
        } else if (rc == Z_DATA_ERROR || rc == Z_MEM_ERROR || rc == Z_STREAM_ERROR) {
            intact = false;
            break;
        } else if (consumed == 0 && produced == 0 && inPos < inLen) {
            intact = false;
            break;
        }
    }
    inflateEnd(&zs);
    results->append(qMakePair(QStringLiteral("payload inflates"), intact));
    if (!done) {
        results->append(qMakePair(QStringLiteral("header + payload MD5"), false));
        results->append(qMakePair(QStringLiteral("payload SHA-256"), false));
        results->append(qMakePair(QStringLiteral("uncompressed payload SHA-256"), false));
        results->append(qMakePair(QStringLiteral("header + payload size"), false));
        results->append(qMakePair(QStringLiteral("uncompressed payload size"), false));
        return true;
    }
    // The member's 8-byte CRC32/ISIZE trailer is part of the stored payload.
    qint64 trailerLeft = 8;
    while (trailerLeft > 0) {
        if (inPos == inLen) {
            inLen = file.read(input.data(), kChunk);
            inPos = 0;
            if (inLen <= 0) {
                *error = QStringLiteral("payload ended inside the gzip trailer");
                return false;
            }
        }
        const qint64 n = qMin(trailerLeft, inLen - inPos);
        compressedDigest.addData(input.constData() + inPos, int(n));
        md5.addData(input.constData() + inPos, int(n));
        compressedLen += n;
        inPos += n;
        trailerLeft -= n;
    }
    const HeaderValue *md5Value = package.signature.get(Tag::SigMd5);
    results->append(qMakePair(QStringLiteral("header + payload MD5"),
                              md5Value && md5Value->isBinary() && md5Value->asBytes() == md5.result()));
    const HeaderValue *payloadDigest = package.header.get(Tag::PayloadDigest);
    results->append(qMakePair(QStringLiteral("payload SHA-256"),
                              payloadDigest && payloadDigest->asStringList().value(0) == compressedDigest.result().toHex()));
    const HeaderValue *altDigest = package.header.get(Tag::PayloadDigestAlt);
    results->append(qMakePair(QStringLiteral("uncompressed payload SHA-256"),
                              altDigest && altDigest->asStringList().value(0) == rawDigest.result().toHex()));
    const HeaderValue *size = package.signature.get(Tag::SigSize);
    results->append(qMakePair(QStringLiteral("header + payload size"),
                              size && size->firstInt32() == qint32(package.headerLen + compressedLen)));
    const HeaderValue *rawSize = package.signature.get(Tag::SigPayloadSize);
    results->append(qMakePair(QStringLiteral("uncompressed payload size"),
                              rawSize && rawSize->firstInt32() == qint32(rawLen)));
    return true;
}

} // namespace Rpm
