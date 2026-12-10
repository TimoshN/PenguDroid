/*
 * Binary Android XML reader. See axml.h.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "axml.h"

#include <QtEndian>

namespace Apk {

namespace {

const quint16 ResStringPoolType = 0x0001;
const quint16 ResXmlType = 0x0003;
const quint16 ResXmlResourceMapType = 0x0180;
const quint16 ResXmlStartNamespaceType = 0x0100;
const quint16 ResXmlEndNamespaceType = 0x0101;
const quint16 ResXmlStartElementType = 0x0102;
const quint16 ResXmlEndElementType = 0x0103;
const quint16 ResXmlCdataType = 0x0104;

const quint8 TypeReference = 0x01;
const quint8 TypeAttribute = 0x02;
const quint8 TypeString = 0x03;
const quint8 TypeFloat = 0x04;
const quint8 TypeIntDec = 0x10;
const quint8 TypeIntHex = 0x11;
const quint8 TypeIntBoolean = 0x12;
const quint8 TypeIntColorArgb8 = 0x1c;
const quint8 TypeIntColorRgb8 = 0x1d;
const quint8 TypeIntColorArgb4 = 0x1e;
const quint8 TypeIntColorRgb4 = 0x1f;

quint16 le16(const uchar *at)
{
    return qFromLittleEndian<quint16>(at);
}

quint32 le32(const uchar *at)
{
    return qFromLittleEndian<quint32>(at);
}

QString poolString(const QStringList &pool, quint32 index)
{
    return index < quint32(pool.size()) ? pool.at(int(index)) : QString();
}

/** Decodes the u16 length prefix of a UTF-16 string with the 0x8000
 *  "extended" encoding. */
qint64 decodeLength16(const uchar *at, int remaining, int *consumed)
{
    if (remaining < 2)
        return -1;
    quint16 first = le16(at);
    *consumed = 2;
    if (first & 0x8000) {
        if (remaining < 4)
            return -1;
        first = quint16(((first & 0x7fff) << 16) | le16(at + 2));
        *consumed = 4;
    }
    return first;
}

/** Decodes a variable-length byte count: 7 bits, or 14 bits when the high
 *  bit of the first byte is set. */
qint64 decodeLength8(const uchar *at, int remaining, int *consumed)
{
    if (remaining < 1)
        return -1;
    int length = at[0];
    *consumed = 1;
    if (length & 0x80) {
        if (remaining < 2)
            return -1;
        length = ((length & 0x7f) << 8) | at[1];
        *consumed = 2;
    }
    return length;
}

} // namespace

AttrValue AttrValue::typed(quint8 type, quint32 data, const QString &raw, const QStringList &pool)
{
    AttrValue value;
    switch (type) {
    case TypeString:
        value.kind = String;
        value.string = !raw.isEmpty() ? raw : poolString(pool, data);
        break;
    case TypeReference:
    case TypeAttribute:
        value.kind = Reference;
        value.reference = data;
        break;
    case TypeIntDec:
    case TypeIntHex:
        value.kind = Int;
        value.integer = qint32(data);
        break;
    case TypeIntBoolean:
        value.kind = Bool;
        value.boolean = data != 0;
        value.integer = qint32(data);
        break;
    case TypeFloat: {
        value.kind = Float;
        float number = 0.0f;
        memcpy(&number, &data, sizeof(number));
        value.number = qreal(number);
        break;
    }
    case TypeIntColorArgb8:
    case TypeIntColorRgb8:
    case TypeIntColorArgb4:
    case TypeIntColorRgb4:
        value.kind = Color;
        value.integer = qint32(data);
        break;
    default:
        if (raw.isEmpty()) {
            value.kind = Null;
        } else {
            value.kind = String;
            value.string = raw;
        }
        break;
    }
    return value;
}

QString AttrValue::toString() const
{
    switch (kind) {
    case String:
        return string;
    case Int:
        return QString::number(integer);
    case Bool:
        return boolean ? QStringLiteral("true") : QStringLiteral("false");
    case Reference:
        return QStringLiteral("@0x%1").arg(reference, 8, 16, QLatin1Char('0'));
    case Float:
        return QString::number(number);
    case Color:
        return QStringLiteral("#%1").arg(quint32(integer), 8, 16, QLatin1Char('0'));
    case Null:
    default:
        return QString();
    }
}

const AttrValue *XmlNode::attr(const QString &name) const
{
    for (const auto &pair : attributes)
        if (pair.first == name)
            return &pair.second;
    return nullptr;
}

QString XmlNode::attrString(const QString &name) const
{
    const AttrValue *value = attr(name);
    return value ? value->toString() : QString();
}

const XmlNode *XmlNode::child(const QString &name) const
{
    for (const XmlNode &node : children)
        if (node.name == name)
            return &node;
    return nullptr;
}

QVector<const XmlNode *> XmlNode::childrenNamed(const QString &name) const
{
    QVector<const XmlNode *> out;
    for (const XmlNode &node : children)
        if (node.name == name)
            out.append(&node);
    return out;
}

bool BinaryXml::parseStringPool(const uchar *at, int size, QString *error)
{
    m_strings.clear();
    if (size < 28 || le16(at) != ResStringPoolType) {
        *error = QStringLiteral("expected a string pool chunk");
        return false;
    }
    const int headerSize = le16(at + 2);
    const quint32 stringCount = le32(at + 8);
    const quint32 flags = le32(at + 16);
    const quint32 stringsStart = le32(at + 20);
    const bool utf8 = flags & 0x100;
    if (stringCount > 1000000 || headerSize + int(stringCount) * 4 > size || stringsStart > quint32(size)) {
        *error = QStringLiteral("corrupt string pool");
        return false;
    }
    QStringList strings;
    strings.reserve(int(stringCount));
    for (quint32 i = 0; i < stringCount; ++i) {
        const int offset = le32(at + headerSize + i * 4);
        const int start = int(stringsStart) + offset;
        if (start < 0 || start >= size) {
            strings.append(QString());
            continue;
        }
        const uchar *s = at + start;
        const int remaining = size - start;
        int consumed = 0;
        if (utf8) {
            // Two variable-length byte counts: UTF-16 length, then UTF-8 length.
            int utf16Consumed = 0;
            const qint64 utf16Length = decodeLength8(s, remaining, &utf16Consumed);
            int byteConsumed = 0;
            const qint64 byteLen = utf16Length >= 0
                                       ? decodeLength8(s + utf16Consumed, remaining - utf16Consumed, &byteConsumed)
                                       : -1;
            const int data = utf16Consumed + byteConsumed;
            if (byteLen < 0 || data + byteLen > remaining) {
                strings.append(QString());
                continue;
            }
            strings.append(QString::fromUtf8(reinterpret_cast<const char *>(s + data), int(byteLen)));
        } else {
            const qint64 units = decodeLength16(s, remaining, &consumed);
            if (units < 0 || consumed + units * 2 > remaining) {
                strings.append(QString());
                continue;
            }
            QString text;
            text.reserve(int(units));
            for (qint64 u = 0; u < units; ++u)
                text.append(QChar(le16(s + consumed + int(u) * 2)));
            strings.append(text);
        }
    }
    m_strings = strings;
    return true;
}

bool BinaryXml::parseElement(const uchar *at, int size, XmlNode *node, QString *error) const
{
    Q_UNUSED(size);
    Q_UNUSED(error);
    const quint32 nameIndex = le32(at + 20);
    node->name = poolString(m_strings, nameIndex);
    const int attributeStart = le16(at + 24);
    const int attributeSize = qMax<int>(le16(at + 26), 20);
    const int attributeCount = le16(at + 28);
    const int attributesAt = 16 + attributeStart;
    for (int i = 0; i < attributeCount; ++i) {
        const uchar *a = at + attributesAt + i * attributeSize;
        const QString name = poolString(m_strings, le32(a + 4));
        const QString raw = poolString(m_strings, le32(a + 8));
        const uchar *typed = a + 12;
        const quint8 type = typed[3];
        const quint32 data = le32(typed + 4);
        node->attributes.append(qMakePair(name, AttrValue::typed(type, data, raw, m_strings)));
    }
    return true;
}

bool BinaryXml::parse(const QByteArray &data, XmlNode *root, QString *error)
{
    const uchar *d = reinterpret_cast<const uchar *>(data.constData());
    const int len = data.size();
    if (len < 8 || le16(d) != ResXmlType) {
        *error = QStringLiteral("not binary XML");
        return false;
    }
    BinaryXml self;
    const int total = int(le32(d + 4));
    QVector<XmlNode *> stack;
    bool haveRoot = false;
    int at = le16(d + 2);
    while (at + 8 <= len && at + 8 <= total) {
        const uchar *chunk = d + at;
        const quint16 type = le16(chunk);
        const int headerSize = le16(chunk + 2);
        const int size = int(le32(chunk + 4));
        if (size < 8 || at + size > len) {
            *error = QStringLiteral("corrupt XML chunk at %1").arg(at);
            return false;
        }
        switch (type) {
        case ResStringPoolType:
            if (!self.parseStringPool(chunk, size, error))
                return false;
            break;
        case ResXmlStartElementType: {
            XmlNode node;
            if (!self.parseElement(chunk, size, &node, error))
                return false;
            if (stack.isEmpty()) {
                if (haveRoot) {
                    *error = QStringLiteral("two root elements");
                    return false;
                }
                *root = node;
                haveRoot = true;
                stack.append(root);
            } else {
                XmlNode *parent = stack.last();
                parent->children.append(node);
                stack.append(&parent->children.last());
            }
            break;
        }
        case ResXmlEndElementType:
            if (!stack.isEmpty())
                stack.removeLast();
            break;
        case ResXmlResourceMapType:
        case ResXmlStartNamespaceType:
        case ResXmlEndNamespaceType:
        case ResXmlCdataType:
        default:
            break;
        }
        Q_UNUSED(headerSize);
        at += size;
    }
    if (!haveRoot) {
        *error = QStringLiteral("XML document has no root element");
        return false;
    }
    return true;
}

} // namespace Apk
