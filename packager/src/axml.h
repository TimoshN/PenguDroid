/*
 * Binary Android XML (AXML) reader: the compiled form of AndroidManifest.xml
 * and of adaptive-icon descriptors. Produces a small DOM.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef PENGUDROID_PACKAGER_AXML_H
#define PENGUDROID_PACKAGER_AXML_H

#include <QByteArray>
#include <QList>
#include <QPair>
#include <QString>
#include <QStringList>
#include <QVector>
#include <QtGlobal>

namespace Apk {

/** A typed attribute value (`Res_value`). */
struct AttrValue {
    enum Kind { Null, String, Int, Bool, Reference, Float, Color };
    Kind kind = Null;
    QString string;
    qint32 integer = 0;
    quint32 reference = 0;
    qreal number = 0;
    bool boolean = false;

    static AttrValue typed(quint8 type, quint32 data, const QString &raw, const QStringList &pool);
    bool isReference() const { return kind == Reference; }
    bool isString() const { return kind == String; }
    /** The textual form: raw string, or a rendering of the typed value. */
    QString toString() const;
};

struct XmlNode {
    QString name;
    QVector<QPair<QString, AttrValue>> attributes;
    QVector<XmlNode> children;

    const AttrValue *attr(const QString &name) const;
    QString attrString(const QString &name) const;
    bool hasAttr(const QString &name) const { return attr(name) != nullptr; }
    const XmlNode *child(const QString &name) const;
    QVector<const XmlNode *> childrenNamed(const QString &name) const;
};

class BinaryXml
{
public:
    /** Parses the document into `root` (the `<manifest>` or `<adaptive-icon>` element). */
    static bool parse(const QByteArray &data, XmlNode *root, QString *error);

private:
    QStringList m_strings;
    bool parseStringPool(const uchar *at, int size, QString *error);
    bool parseElement(const uchar *at, int size, XmlNode *node, QString *error) const;
};

} // namespace Apk

#endif // PENGUDROID_PACKAGER_AXML_H
