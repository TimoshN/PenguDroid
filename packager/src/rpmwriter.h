/*
 * RPM v3 container writer/reader: lead, signature header, header, cpio/gzip
 * payload. Pure Qt Core + zlib, mirrors what rpmbuild 4.16/4.17 emits so the
 * stock rpm, rpm2cpio and Aurora's librpm read the result unchanged.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef PENGUDROID_PACKAGER_RPMWRITER_H
#define PENGUDROID_PACKAGER_RPMWRITER_H

#include <QByteArray>
#include <QHash>
#include <QList>
#include <QObject>
#include <QPair>
#include <QString>
#include <QStringList>
#include <QVector>
#include <QtGlobal>
#include <QIODevice>

class QCryptographicHash;

namespace Rpm {

/** Tag numbers from rpm's lib/rpmtag.h. */
namespace Tag {
enum : quint32 {
    Headersignatures = 62,
    Headerimmutable = 63,
    SigSha1 = 269,
    SigSha256 = 273,
    SigSize = 1000,
    SigMd5 = 1004,
    SigPayloadSize = 1007,
    HeaderI18nTable = 100,
    Name = 1000,
    Version = 1001,
    Release = 1002,
    Summary = 1004,
    Description = 1005,
    BuildTime = 1006,
    BuildHost = 1007,
    Size = 1009,
    Vendor = 1011,
    License = 1014,
    Packager = 1015,
    Group = 1016,
    Url = 1020,
    Os = 1021,
    Arch = 1022,
    FileSizes = 1028,
    FileModes = 1030,
    FileRdevs = 1033,
    FileMtimes = 1034,
    FileDigests = 1035,
    FileLinktos = 1036,
    FileFlags = 1037,
    FileUsername = 1039,
    FileGroupname = 1040,
    SourceRpm = 1044,
    FileVerifyFlags = 1045,
    ArchiveSize = 1046,
    ProvideName = 1047,
    RequireFlags = 1048,
    RequireName = 1049,
    RequireVersion = 1050,
    RpmVersion = 1064,
    ChangelogTime = 1080,
    ChangelogName = 1081,
    ChangelogText = 1082,
    FileDevices = 1095,
    FileInodes = 1096,
    FileLangs = 1097,
    ProvideFlags = 1112,
    ProvideVersion = 1113,
    DirIndexes = 1116,
    BaseNames = 1117,
    DirNames = 1118,
    PayloadFormat = 1124,
    PayloadCompressor = 1125,
    PayloadFlags = 1126,
    Platform = 1132,
    FileColors = 1140,
    FileDigestAlgo = 5011,
    Encoding = 5062,
    PayloadDigest = 5092,
    PayloadDigestAlgo = 5093,
    PayloadDigestAlt = 5097,
};
}

/** RPMSENSE_* flag bits. */
enum SenseFlag {
    SenseEqual = 0x08,
    SenseLess = 0x02,
    SenseRpmlib = 0x01000000,
};
/** PGP_HASH_ALGO_SHA256, used by FILEDIGESTALGO and PAYLOADDIGESTALGO. */
enum { DigestAlgoSha256 = 8 };
/** RPMTAG_FILECOLORS values. */
enum FileColor { FileColorElf32 = 1, FileColorElf64 = 2 };

/** Size of the RPM lead. */
const int LeadSize = 96;

/** One typed tag value, stored the way rpm's data store expects it. */
class HeaderValue
{
public:
    enum Type { Null = 0, Char = 1, Int8 = 2, Int16 = 3, Int32 = 4, Int64 = 5,
                String = 6, Bin = 7, StringArray = 8, I18nString = 9 };

    HeaderValue() : m_type(Null) {}
    static HeaderValue int32(const QList<qint32> &values);
    static HeaderValue int16(const QList<qint16> &values);
    static HeaderValue int64(const QList<qint64> &values);
    static HeaderValue int32One(qint32 value);
    static HeaderValue string(const QByteArray &value);
    static HeaderValue string(const QString &value);
    static HeaderValue strings(const QList<QByteArray> &values);
    static HeaderValue strings(const QStringList &values);
    static HeaderValue i18n(const QString &value);
    static HeaderValue i18nList(const QList<QByteArray> &values);
    static HeaderValue int8(const QList<qint32> &values);
    static HeaderValue bin(const QByteArray &value);

    Type type() const { return m_type; }
    /** Element count for the index (`count` field). */
    quint32 count() const;
    /** Store alignment rpm applies to this type. */
    int alignment() const;
    /** Serialised store bytes (strings carry their NUL terminators). */
    QByteArray data() const;

    bool isString() const { return m_type == String; }
    bool isStringList() const { return m_type == StringArray || m_type == I18nString; }
    bool isInt32() const { return m_type == Int32; }
    bool isInt16() const { return m_type == Int16; }
    bool isBinary() const { return m_type == Bin; }
    QByteArray asString() const { return m_strings.isEmpty() ? QByteArray() : m_strings.first(); }
    QList<QByteArray> asStringList() const { return m_strings; }
    QByteArray asBytes() const { return m_raw; }
    QList<qint32> asInt32List() const { return m_i32; }
    QList<qint16> asInt16List() const { return m_i16; }
    qint32 firstInt32() const { return m_i32.isEmpty() ? 0 : m_i32.first(); }
    bool operator==(const HeaderValue &other) const;
    bool operator!=(const HeaderValue &other) const { return !(*this == other); }

private:
    Type m_type;
    QByteArray m_raw;
    QList<QByteArray> m_strings;
    QList<qint32> m_i32;
    QList<qint16> m_i16;
    QList<qint64> m_i64;
};

/** A header: sorted tags wrapped in an immutable or signature region. */
class Header
{
public:
    explicit Header(quint32 region = Tag::Headerimmutable);
    static Header signatureHeader() { return Header(Tag::Headersignatures); }

    void add(quint32 tag, const HeaderValue &value);
    void remove(quint32 tag);
    const HeaderValue *get(quint32 tag) const;
    QString getStr(quint32 tag) const;
    quint32 region() const { return m_region; }
    /** Tags in ascending order. */
    QList<quint32> tags() const;
    bool encode(QByteArray *out, QString *error) const;
    /** Parses the header at the start of `bytes`; `used` receives its size. */
    static bool parse(const QByteArray &bytes, Header *header, int *used, QString *error);
    bool operator==(const Header &other) const;

private:
    quint32 m_region;
    QHash<quint32, HeaderValue> m_tags;
};

struct Dependency {
    QString name;
    QString version;
    qint32 flags;
};

struct ChangelogEntry {
    quint32 time;
    QString name;
    QString text;
};

/** Everything the main header says about the package. */
struct PackageInfo {
    QString name;
    QString version;
    QString release;
    QString arch;
    QString os = QStringLiteral("linux");
    QString summary;
    QString description;
    QString license;
    QString url;
    QString group = QStringLiteral("Unspecified");
    QString packager;
    QString vendor;
    QString buildHost;
    quint32 buildTime = 0;
    QString sourceRpm;
    QString platform;
    QString rpmVersion;
    QString payloadCompressor = QStringLiteral("gzip");
    QString payloadFlags = QStringLiteral("6");
    QList<ChangelogEntry> changelog;
    QList<Dependency> provides;
    QList<Dependency> requires;

    QString evr() const { return version + QLatin1Char('-') + release; }
    QString nevra() const { return name + QLatin1Char('-') + evr() + QLatin1Char('.') + arch; }
    /** `name = EVR` and `name(arch) = EVR` provides of a binary rpm. */
    QList<Dependency> selfProvides() const;
    /** rpmlib(...) requires of a cpio/gzip payload with ./ prefixes and SHA-256 digests. */
    static QList<Dependency> standardRpmlibRequires();
    static QString archProvideSuffix(const QString &arch);
};

/** One archived entry, in archive order. */
struct FileEntry {
    enum Kind { Directory, Regular, Elf32, Elf64 };
    QString path;       //!< without the leading "./"
    quint32 mode = 0;   //!< full mode including type bits
    quint64 size = 0;
    QByteArray sha256;  //!< lower-case hex, empty for directories
    quint32 ino = 0;
    Kind kind = Regular;
    bool isDir() const { return kind == Directory; }
};

/** Facts about a finished payload. */
struct PayloadInfo {
    quint64 compressedSize = 0;
    quint64 uncompressedSize = 0;
    QByteArray sha256Compressed;
    QByteArray sha256Uncompressed;
};

/** The 96-byte lead. */
struct Lead {
    QString name;      //!< N-V-R (no arch), truncated to 66 bytes
    quint16 archNum = 0;
    QByteArray encode() const;
    static bool parse(const QByteArray &bytes, Lead *lead, QString *error);
};

/** Builds the main header for `info` and `entries`. */
bool buildHeader(const PackageInfo &info, const QList<FileEntry> &entries,
                 const PayloadInfo &payload, QByteArray *out, QString *error);

/**
 * Streaming `cpio -H newc` writer. File data is hashed while copied so the
 * header's FILEDIGESTS come from the pass that writes the payload.
 */
class CpioWriter
{
public:
    explicit CpioWriter(QIODevice *sink);
    ~CpioWriter();
    bool addDirectory(const QString &path, quint32 mode, QString *error);
    /** Copies exactly `size` bytes from `source`. */
    bool addFile(const QString &path, quint32 mode, quint64 size, QIODevice *source, QString *error);
    bool addBytes(const QString &path, quint32 mode, const QByteArray &bytes, QString *error);
    bool finish(QString *error);
    quint64 written() const { return m_written; }
    const QList<FileEntry> &entries() const { return m_entries; }
    quint64 uncompressedSize() const { return m_size; }
    QByteArray uncompressedSha256() const { return m_sha256; }

private:
    bool emitBytes(const QByteArray &bytes);
    bool padTo(quint64 boundary);
    bool writeHeader(const QString &name, quint32 ino, quint32 mode, quint64 size);
    static bool checkPath(const QString &path);

    QIODevice *m_sink;
    quint64 m_written = 0;
    quint32 m_nextIno = 1;
    QList<FileEntry> m_entries;
    QCryptographicHash *m_streamHash;
    quint64 m_size = 0;
    QByteArray m_sha256;
};

/** Streaming gzip member (RFC 1952) on top of zlib's deflate. */
class GzipEncoder : public QIODevice
{
    Q_OBJECT
public:
    GzipEncoder(QIODevice *sink, int level, QObject *parent = nullptr);
    ~GzipEncoder() override;
    bool open(QString *error);
    bool finish(QString *error);
    quint64 compressedSize() const { return m_compressed; }
    quint64 rawSize() const { return m_raw; }
    bool isOpenOk() const { return m_open; }

protected:
    qint64 readData(char *data, qint64 maxSize) override;
    qint64 writeData(const char *data, qint64 len) override;
    bool isSequential() const override { return true; }

private:
    bool pump(const char *data, qint64 len, int flush, QString *error);

    QIODevice *m_sink;
    int m_level;
    void *m_zstream = nullptr;
    QByteArray m_out;
    bool m_open = false;
    quint32 m_crc = 0;
    quint64 m_raw = 0;
    quint64 m_compressed = 0;
};

/**
 * Sequential writer producing lead + signature header + header, then the
 * payload; the signature header is rewritten with the final MD5 on finish().
 */
class RpmWriter : public QIODevice
{
    Q_OBJECT
public:
    ~RpmWriter() override;
    static RpmWriter *create(QIODevice *out, const PackageInfo &info,
                             const QList<FileEntry> &entries, const PayloadInfo &payload,
                             QString *error);
    bool finish(QString *error);
    qint64 totalBytes() const { return m_total; }

protected:
    qint64 readData(char *data, qint64 maxSize) override;
    qint64 writeData(const char *data, qint64 len) override;
    bool isSequential() const override { return true; }

private:
    RpmWriter(QIODevice *out, QObject *parent = nullptr);
    QIODevice *m_out;
    QCryptographicHash *m_md5;
    Header m_sig;
    int m_sigLen = 0;
    qint64 m_total = 0;
};

struct FileInfo {
    QString path;
    quint32 mode = 0;
    quint64 size = 0;
    bool isDir = false;
};

/** Parsed view of an RPM file, for inspection and verification. */
struct PackageFile {
    Lead lead;
    Header signature;
    Header header;
    qint64 headerOffset = 0;
    int headerLen = 0;
    qint64 payloadOffset = 0;

    QString tagStr(quint32 tag) const { return header.getStr(tag); }
    QList<FileInfo> files() const;
    static bool read(QIODevice *device, PackageFile *out, QString *error);
    static bool readFile(const QString &path, PackageFile *out, QString *error);
};

/** Verify every digest an rpm carries; returns `(check, ok)` pairs. */
bool verifyFile(const QString &path, QList<QPair<QString, bool>> *results, QString *error);

} // namespace Rpm

#endif // PENGUDROID_PACKAGER_RPMWRITER_H
