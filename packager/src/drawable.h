/*
 * Android drawable resolution and rendering for launcher icons: raster files,
 * colors, vector drawables (<vector> with groups and paths), shape drawables,
 * layer lists, insets and bitmaps. Colors and references are followed through
 * resources.arsc.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef PENGUDROID_PACKAGER_DRAWABLE_H
#define PENGUDROID_PACKAGER_DRAWABLE_H

#include "axml.h"

#include <QBrush>
#include <QColor>
#include <QImage>
#include <QList>
#include <QString>
#include <QtGlobal>

namespace Apk {

class ResourceTable;
class ZipReader;

struct Drawable {
    enum Kind { Unknown, Raster, Vector, Color, Layer, Inset, Bitmap, Shape };
    Kind kind = Unknown;
    QString rasterEntry;      //!< Raster: the ZIP entry holding the image
    XmlNode node;             //!< Vector/Shape/Layer/Inset/Bitmap: the parsed XML
    QColor color;             //!< Color
    QList<Drawable> children; //!< Layer items, Inset child, Bitmap source
    QString sourceEntry;      //!< where this came from (diagnostics)
    qreal insetFractions[4] = {0, 0, 0, 0}; //!< Inset: left, top, right, bottom

    bool isNull() const { return kind == Unknown; }
};

/** Parses an SVG/VectorDrawable `pathData` string into `path`. */
bool parsePathData(const QString &data, QPainterPath *path);

class DrawableRenderer
{
public:
    DrawableRenderer(ZipReader &zip, const ResourceTable *table);

    /** Follows a resource id to a drawable description (bounded depth). */
    Drawable resolve(quint32 id, int depth = 0) const;
    /** Turns an attribute value (reference, color or raw string) into a drawable. */
    Drawable resolveValue(const AttrValue &value, int depth = 0) const;
    /** Resolves an attribute to a color; invalid when unknown. */
    QColor color(const AttrValue &value, int depth = 0) const;
    /** Resolves an attribute to a brush: a solid colour or a gradient colour
     *  resource (`<gradient>` with stops), in the drawable's coordinates. */
    QBrush brush(const AttrValue &value, bool *ok, int depth = 0) const;
    QBrush gradientFromNode(const XmlNode &gradient) const;
    /** Numeric attribute (dp/px suffixes and dimension references tolerated). */
    qreal number(const AttrValue &value, qreal fallback = 0) const;

    /** Renders `drawable` so that it covers a `size` x `size` canvas. */
    QImage render(const Drawable &drawable, int size) const;
    QImage renderVector(const XmlNode &vector, int size) const;
    QImage renderShape(const XmlNode &shape, int size) const;
    /** Loads a raster entry; a null image on failure. */
    QImage loadRaster(const QString &entry) const;
    /** Parses a binary or text XML resource (public for adaptive-icon lookup). */
    bool loadXmlPublic(const QString &entry, XmlNode *node) const { return loadXml(entry, node); }

private:
    Drawable fromEntry(const QString &entry, int depth) const;
    bool loadXml(const QString &entry, XmlNode *node) const;
    qreal dimension(const QString &raw, qreal canvas) const;

    ZipReader &m_zip;
    const ResourceTable *m_table;
};

} // namespace Apk

#endif // PENGUDROID_PACKAGER_DRAWABLE_H
