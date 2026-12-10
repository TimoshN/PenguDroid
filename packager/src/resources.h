/*
 * Enough of resources.arsc to resolve a resource id to its values across
 * configurations: string values for labels and file paths for icons.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef PENGUDROID_PACKAGER_RESOURCES_H
#define PENGUDROID_PACKAGER_RESOURCES_H

#include <QByteArray>
#include <QList>
#include <QString>
#include <QStringList>
#include <QVector>
#include <QtGlobal>

namespace Apk {

/** One `Res_value`. */
struct ResValue {
    quint8 type = 0;
    quint32 data = 0;
    bool isString() const { return type == 0x03; }
    bool isReference() const { return type == 0x01; }
    bool isColor() const { return type >= 0x1c && type <= 0x1f; }
    bool isInt() const { return type == 0x10 || type == 0x11 || type == 0x12; }
};

/** A value in one configuration. */
struct ConfigValue {
    quint16 density = 0;
    quint16 sdk = 0;
    QString locale;
    ResValue value;
};

class ResourceTable
{
public:
    /** Parses `resources.arsc`; a file without a table yields an invalid object. */
    bool parse(const QByteArray &data, QString *error);
    bool isValid() const { return m_valid; }

    QString globalString(quint32 index) const;
    QString stringValue(const ResValue &value) const;
    /** Follows references; prefers the default configuration. */
    QString resolveString(quint32 id) const;
    /** Every configuration that carries a simple value for `id`. */
    QList<ConfigValue> values(quint32 id) const;
    ResValue defaultValue(quint32 id) const;

private:
    struct Package {
        quint8 id = 0;
        int offset = 0;
        int size = 0;
        quint32 typeIdOffset = 0;
    };
    bool parsePackage(const uchar *at, int size, QString *error);
    const uchar *byte(int offset) const { return reinterpret_cast<const uchar *>(m_data.constData()) + offset; }
    bool entry(const Package &package, quint8 typeId, quint32 index, const uchar **entryOut) const;

    QByteArray m_data;
    QStringList m_globalStrings;
    QVector<Package> m_packages;
    bool m_valid = false;
};

} // namespace Apk

#endif // PENGUDROID_PACKAGER_RESOURCES_H
