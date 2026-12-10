/*
 * Read-only ZIP access tuned for large APKs: the central directory is parsed
 * once (ZIP64 included) and entries are streamed from disk on demand, so a
 * 2 GB APK never has to be held in memory.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef PENGUDROID_PACKAGER_ZIPREADER_H
#define PENGUDROID_PACKAGER_ZIPREADER_H

#include <QByteArray>
#include <QHash>
#include <QIODevice>
#include <QList>
#include <QString>
#include <QtGlobal>

class QFile;

namespace Apk {

struct ZipEntry {
    QString name;
    quint16 method = 0;          //!< 0 = stored, 8 = deflate
    quint32 crc32 = 0;
    quint64 compressedSize = 0;
    quint64 uncompressedSize = 0;
    quint64 localOffset = 0;     //!< file offset of the local header
    bool isDir() const { return name.endsWith(QLatin1Char('/')); }
};

/** An open APK/ZIP archive. */
class ZipReader
{
public:
    ZipReader();
    ~ZipReader();
    bool open(const QString &path, QString *error);
    void close();
    bool isOpen() const { return m_file != nullptr; }
    QString path() const { return m_path; }

    const QList<ZipEntry> &entries() const { return m_entries; }
    const ZipEntry *entry(const QString &name) const;
    QList<ZipEntry> entriesWithPrefix(const QString &prefix) const;

    /** Whole uncompressed entry, bounded by `limit`. */
    QByteArray readEntry(const ZipEntry &entry, quint64 limit, QString *error) const;
    QByteArray readNamed(const QString &name, quint64 limit, QString *error) const;
    /** Streams `entry` into `out`; returns the uncompressed length. */
    bool copyEntry(const ZipEntry &entry, QIODevice *out, quint64 *written, QString *error) const;

private:
    QString m_path;
    QFile *m_file = nullptr;
    QList<ZipEntry> m_entries;
    QHash<QString, int> m_index;
};

/**
 * Sequential read-only stream of one entry's uncompressed bytes: inflates
 * deflate members, bounds the output and verifies the CRC-32 at the end.
 * The reader opens its own handle, so several can be active at once.
 */
class EntryReader : public QIODevice
{
    Q_OBJECT
public:
    EntryReader(const QString &zipPath, const ZipEntry &entry, quint64 limit, QObject *parent = nullptr);
    ~EntryReader() override;
    bool open(QString *error);
    quint64 produced() const { return m_produced; }
    const ZipEntry &entry() const { return m_entry; }

protected:
    qint64 readData(char *data, qint64 maxSize) override;
    qint64 writeData(const char *data, qint64 maxSize) override;
    bool isSequential() const override { return true; }

private:
    enum Step { Ok, End, Failed };
    Step fill(char *data, qint64 maxSize, qint64 *produced);
    bool verify();

    QString m_zipPath;
    ZipEntry m_entry;
    quint64 m_limit;
    QFile *m_file = nullptr;
    void *m_zstream = nullptr;
    quint64 m_remaining;      //!< compressed bytes still to read
    quint64 m_produced = 0;    //!< uncompressed bytes produced
    quint32 m_crc = 0;
    bool m_finished = false;
    bool m_verified = false;
    bool m_failed = false;
    QByteArray m_input;
    QByteArray m_output;
    qint64 m_inPos = 0;
    qint64 m_inLen = 0;
    qint64 m_outPos = 0;
    qint64 m_outLen = 0;
};

} // namespace Apk

#endif // PENGUDROID_PACKAGER_ZIPREADER_H
