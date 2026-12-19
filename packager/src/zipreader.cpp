/*
 * Read-only ZIP access. See zipreader.h.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "zipreader.h"

#include <QFile>
#include <QtEndian>

#include <zlib.h>

namespace Apk {

namespace {

const quint32 EocdSignature = 0x06054b50;
const quint32 Eocd64LocatorSignature = 0x07064b50;
const quint32 Eocd64Signature = 0x06064b50;
const quint32 CentralSignature = 0x02014b50;
const quint32 LocalSignature = 0x04034b50;
const int EocdMinSize = 22;
const int Chunk = 128 * 1024;

quint16 le16(const uchar *at)
{
    return qFromLittleEndian<quint16>(at);
}

quint32 le32(const uchar *at)
{
    return qFromLittleEndian<quint32>(at);
}

quint64 le64(const uchar *at)
{
    return qFromLittleEndian<quint64>(at);
}

bool readExact(QIODevice *device, QByteArray *out, qint64 size)
{
    out->resize(int(size));
    qint64 got = 0;
    while (got < size) {
        const qint64 n = device->read(out->data() + got, size - got);
        if (n <= 0)
            return false;
        got += n;
    }
    return true;
}

bool parseCentralDirectory(const QByteArray &directory, quint64 count, QList<ZipEntry> *entries,
                           QString *error)
{
    const uchar *d = reinterpret_cast<const uchar *>(directory.constData());
    const int len = directory.size();
    int at = 0;
    entries->reserve(int(qMin<quint64>(count, 100000)));
    for (quint64 index = 0; index < count; ++index) {
        if (at + 46 > len) {
            *error = QStringLiteral("central directory ends before entry %1").arg(index);
            return false;
        }
        if (le32(d + at) != CentralSignature) {
            *error = QStringLiteral("bad central directory signature at entry %1").arg(index);
            return false;
        }
        ZipEntry entry;
        entry.method = le16(d + at + 10);
        entry.crc32 = le32(d + at + 16);
        entry.compressedSize = le32(d + at + 20);
        entry.uncompressedSize = le32(d + at + 24);
        const int nameLen = le16(d + at + 28);
        const int extraLen = le16(d + at + 30);
        const int commentLen = le16(d + at + 32);
        entry.localOffset = le32(d + at + 42);
        const int nameStart = at + 46;
        const int extraStart = nameStart + nameLen;
        const int end = extraStart + extraLen + commentLen;
        if (end > len) {
            *error = QStringLiteral("truncated central directory entry %1").arg(index);
            return false;
        }
        entry.name = QString::fromUtf8(directory.constData() + nameStart, nameLen);
        // ZIP64 extended information (0x0001): fields follow in order and only
        // exist where the base record holds 0xFFFFFFFF.
        int extra = extraStart;
        const int extraEnd = extraStart + extraLen;
        while (extra + 4 <= extraEnd) {
            const quint16 kind = le16(d + extra);
            const int size = le16(d + extra + 2);
            if (extra + 4 + size > extraEnd)
                break;
            if (kind == 0x0001) {
                int cursor = extra + 4;
                if (entry.uncompressedSize == 0xffffffffULL) {
                    entry.uncompressedSize = le64(d + cursor);
                    cursor += 8;
                }
                if (entry.compressedSize == 0xffffffffULL) {
                    entry.compressedSize = le64(d + cursor);
                    cursor += 8;
                }
                if (entry.localOffset == 0xffffffffULL)
                    entry.localOffset = le64(d + cursor);
            }
            extra += 4 + size;
        }
        entries->append(entry);
        at = end;
    }
    return true;
}

} // namespace

ZipReader::ZipReader()
{
}

ZipReader::~ZipReader()
{
    close();
}

void ZipReader::close()
{
    delete m_file;
    m_file = nullptr;
    m_entries.clear();
    m_index.clear();
}

bool ZipReader::open(const QString &path, QString *error)
{
    close();
    QFile *file = new QFile(path);
    if (!file->open(QIODevice::ReadOnly)) {
        *error = QStringLiteral("cannot open %1: %2").arg(path, file->errorString());
        delete file;
        return false;
    }
    const qint64 len = file->size();
    if (len < EocdMinSize) {
        *error = QStringLiteral("%1 is too small to be a ZIP archive").arg(path);
        delete file;
        return false;
    }
    const qint64 tailLen = qMin<qint64>(len, EocdMinSize + 0xffff);
    if (!file->seek(len - tailLen)) {
        *error = file->errorString();
        delete file;
        return false;
    }
    QByteArray tail;
    if (!readExact(file, &tail, tailLen)) {
        *error = file->errorString();
        delete file;
        return false;
    }
    const uchar *t = reinterpret_cast<const uchar *>(tail.constData());
    int eocd = -1;
    for (int i = int(tail.size()) - EocdMinSize; i >= 0; --i) {
        if (le32(t + i) == EocdSignature) {
            eocd = i;
            break;
        }
    }
    if (eocd < 0) {
        *error = QStringLiteral("ZIP end-of-central-directory record not found");
        delete file;
        return false;
    }
    const quint16 disk = le16(t + eocd + 4);
    const quint16 cdDisk = le16(t + eocd + 6);
    quint64 totalEntries = le16(t + eocd + 10);
    quint64 cdSize = le32(t + eocd + 12);
    quint64 cdOffset = le32(t + eocd + 16);
    const bool zip64 = totalEntries == 0xffff || cdSize == 0xffffffffULL || cdOffset == 0xffffffffULL;
    if (eocd >= 20 && le32(t + eocd - 20) == Eocd64LocatorSignature) {
        const quint64 eocd64Offset = le64(t + eocd - 20 + 8);
        QByteArray e64;
        if (eocd64Offset + 56 > quint64(len) || !file->seek(qint64(eocd64Offset))
            || !readExact(file, &e64, 56) || le32(reinterpret_cast<const uchar *>(e64.constData())) != Eocd64Signature) {
            *error = QStringLiteral("bad ZIP64 end record");
            delete file;
            return false;
        }
        const uchar *e = reinterpret_cast<const uchar *>(e64.constData());
        totalEntries = le64(e + 32);
        cdSize = le64(e + 40);
        cdOffset = le64(e + 48);
    } else if (zip64) {
        *error = QStringLiteral("ZIP64 archive without end record locator");
        delete file;
        return false;
    }
    if (disk != 0 || cdDisk != 0) {
        *error = QStringLiteral("multi-disk ZIP archives are not supported");
        delete file;
        return false;
    }
    if (totalEntries > 10000000 || cdOffset + cdSize > quint64(len)) {
        *error = QStringLiteral("central directory out of range");
        delete file;
        return false;
    }
    QByteArray directory;
    if (!file->seek(qint64(cdOffset)) || !readExact(file, &directory, qint64(cdSize))) {
        *error = file->errorString();
        delete file;
        return false;
    }
    QList<ZipEntry> entries;
    if (!parseCentralDirectory(directory, totalEntries, &entries, error)) {
        delete file;
        return false;
    }
    m_path = path;
    m_file = file;
    m_entries = entries;
    for (int i = 0; i < m_entries.size(); ++i)
        m_index.insert(m_entries.at(i).name, i);
    return true;
}

const ZipEntry *ZipReader::entry(const QString &name) const
{
    auto it = m_index.constFind(name);
    return it == m_index.constEnd() ? nullptr : &m_entries.at(it.value());
}

QList<ZipEntry> ZipReader::entriesWithPrefix(const QString &prefix) const
{
    QList<ZipEntry> found;
    for (const ZipEntry &entry : m_entries)
        if (entry.name.startsWith(prefix) && !entry.isDir())
            found.append(entry);
    std::sort(found.begin(), found.end(), [](const ZipEntry &a, const ZipEntry &b) {
        return a.name < b.name;
    });
    return found;
}

QByteArray ZipReader::readEntry(const ZipEntry &entry, quint64 limit, QString *error) const
{
    QString ignored;
    if (!error)
        error = &ignored;
    EntryReader reader(m_path, entry, limit);
    if (!reader.open(error))
        return QByteArray();
    QByteArray out;
    out.reserve(int(qMin<quint64>(entry.uncompressedSize, 64 << 20)));
    char buffer[Chunk];
    while (true) {
        const qint64 n = reader.read(buffer, sizeof(buffer));
        if (n < 0) {
            *error = reader.errorString();
            return QByteArray();
        }
        if (n == 0)
            break;
        out.append(buffer, int(n));
    }
    return out;
}

QByteArray ZipReader::readNamed(const QString &name, quint64 limit, QString *error) const
{
    const ZipEntry *found = entry(name);
    if (!found) {
        if (error)
            *error = QStringLiteral("no entry `%1`").arg(name);
        return QByteArray();
    }
    return readEntry(*found, limit, error);
}

bool ZipReader::copyEntry(const ZipEntry &entry, QIODevice *out, quint64 *written, QString *error) const
{
    EntryReader reader(m_path, entry, quint64(-1));
    if (!reader.open(error))
        return false;
    char buffer[Chunk];
    quint64 total = 0;
    while (true) {
        const qint64 n = reader.read(buffer, sizeof(buffer));
        if (n < 0) {
            *error = reader.errorString();
            return false;
        }
        if (n == 0)
            break;
        qint64 done = 0;
        while (done < n) {
            const qint64 w = out->write(buffer + done, n - done);
            if (w < 0) {
                *error = out->errorString();
                return false;
            }
            done += w;
        }
        total += quint64(n);
    }
    *written = total;
    return true;
}

// ---------------------------------------------------------------------------
// EntryReader
// ---------------------------------------------------------------------------

EntryReader::EntryReader(const QString &zipPath, const ZipEntry &entry, quint64 limit, QObject *parent)
    : QIODevice(parent)
    , m_zipPath(zipPath)
    , m_entry(entry)
    , m_limit(limit)
    , m_input(Chunk, '\0')
    , m_output(Chunk, '\0')
{
}

EntryReader::~EntryReader()
{
    if (m_zstream) {
        z_stream *zs = static_cast<z_stream *>(m_zstream);
        inflateEnd(zs);
        delete zs;
    }
    delete m_file;
}

bool EntryReader::open(QString *error)
{
    m_file = new QFile(m_zipPath);
    if (!m_file->open(QIODevice::ReadOnly)) {
        *error = m_file->errorString();
        return false;
    }
    if (m_entry.method != 0 && m_entry.method != 8) {
        *error = QStringLiteral("unsupported compression method %1 for `%2`")
                     .arg(m_entry.method)
                     .arg(m_entry.name);
        return false;
    }
    if (m_entry.uncompressedSize > m_limit) {
        *error = QStringLiteral("`%1` is larger than the %2 byte limit")
                     .arg(m_entry.name)
                     .arg(m_limit);
        return false;
    }
    QByteArray header;
    if (m_entry.localOffset + 30 > quint64(m_file->size()) || !m_file->seek(qint64(m_entry.localOffset))
        || !readExact(m_file, &header, 30)
        || le32(reinterpret_cast<const uchar *>(header.constData())) != LocalSignature) {
        *error = QStringLiteral("bad local header for `%1`").arg(m_entry.name);
        return false;
    }
    const uchar *h = reinterpret_cast<const uchar *>(header.constData());
    const qint64 dataOffset = qint64(m_entry.localOffset) + 30 + le16(h + 26) + le16(h + 28);
    if (!m_file->seek(dataOffset)) {
        *error = m_file->errorString();
        return false;
    }
    m_remaining = m_entry.compressedSize;
    if (m_entry.method == 8) {
        z_stream *zs = new z_stream;
        memset(zs, 0, sizeof(*zs));
        if (inflateInit2(zs, -15) != Z_OK) {
            delete zs;
            *error = QStringLiteral("inflateInit2 failed");
            return false;
        }
        m_zstream = zs;
    }
    setOpenMode(QIODevice::ReadOnly | QIODevice::Unbuffered);
    return true;
}

qint64 EntryReader::writeData(const char *, qint64)
{
    return -1;
}

bool EntryReader::verify()
{
    if (m_verified)
        return !m_failed;
    m_verified = true;
    if (m_produced != m_entry.uncompressedSize) {
        setErrorString(QStringLiteral("entry `%1` is truncated (%2/%3 bytes)")
                           .arg(m_entry.name)
                           .arg(m_produced)
                           .arg(m_entry.uncompressedSize));
        m_failed = true;
    } else if (m_crc != m_entry.crc32) {
        setErrorString(QStringLiteral("entry `%1` failed its CRC-32 check").arg(m_entry.name));
        m_failed = true;
    }
    return !m_failed;
}

EntryReader::Step EntryReader::fill(char *data, qint64 maxSize, qint64 *produced)
{
    *produced = 0;
    while (true) {
        if (m_outPos < m_outLen) {
            const qint64 n = qMin<qint64>(m_outLen - m_outPos, maxSize);
            memcpy(data, m_output.constData() + m_outPos, size_t(n));
            m_outPos += n;
            *produced = n;
            return Ok;
        }
        if (m_finished)
            return verify() ? End : Failed;
        if (m_inPos == m_inLen) {
            const qint64 want = qMin<qint64>(Chunk, m_remaining);
            if (want == 0) {
                m_finished = true;
                continue;
            }
            m_inLen = m_file->read(m_input.data(), want);
            m_inPos = 0;
            if (m_inLen <= 0) {
                setErrorString(m_file->errorString());
                m_failed = true;
                m_finished = true;
                return Failed;
            }
            m_remaining -= quint64(m_inLen);
        }
        if (!m_zstream) {
            const qint64 n = qMin<qint64>(m_inLen - m_inPos, maxSize);
            memcpy(data, m_input.constData() + m_inPos, size_t(n));
            m_inPos += n;
            m_crc = crc32(m_crc, reinterpret_cast<const Bytef *>(data), uInt(n));
            m_produced += quint64(n);
            *produced = n;
            return Ok;
        }
        z_stream *zs = static_cast<z_stream *>(m_zstream);
        zs->next_in = reinterpret_cast<Bytef *>(m_input.data() + m_inPos);
        zs->avail_in = uInt(m_inLen - m_inPos);
        zs->next_out = reinterpret_cast<Bytef *>(m_output.data());
        zs->avail_out = uInt(m_output.size());
        const int rc = inflate(zs, Z_NO_FLUSH);
        const qint64 consumed = (m_inLen - m_inPos) - zs->avail_in;
        const qint64 made = qint64(m_output.size()) - zs->avail_out;
        m_inPos += consumed;
        m_outPos = 0;
        m_outLen = made;
        m_crc = crc32(m_crc, reinterpret_cast<const Bytef *>(m_output.constData()), uInt(made));
        m_produced += quint64(made);
        if (rc == Z_STREAM_END || m_produced >= m_entry.uncompressedSize) {
            m_finished = true;
        } else if (rc == Z_DATA_ERROR || rc == Z_MEM_ERROR || rc == Z_STREAM_ERROR) {
            setErrorString(QStringLiteral("inflate failed for `%1` (zlib %2)").arg(m_entry.name).arg(rc));
            m_failed = true;
            m_finished = true;
        } else if (consumed == 0 && made == 0 && m_inPos < m_inLen) {
            setErrorString(QStringLiteral("inflate stalled for `%1`").arg(m_entry.name));
            m_failed = true;
            m_finished = true;
        }
    }
}

qint64 EntryReader::readData(char *data, qint64 maxSize)
{
    if (maxSize <= 0)
        return 0;
    qint64 produced = 0;
    switch (fill(data, maxSize, &produced)) {
    case Ok:
        return produced;
    case End:
        return 0;
    case Failed:
    default:
        return -1;
    }
}

} // namespace Apk
