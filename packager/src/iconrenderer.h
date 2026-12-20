/*
 * Launcher icon selection and rendering: finds the best icon resource inside
 * the APK (raster, vector or adaptive) and produces the exact PNG sizes
 * Aurora OS needs.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef PENGUDROID_PACKAGER_ICONRENDERER_H
#define PENGUDROID_PACKAGER_ICONRENDERER_H

#include "drawable.h"

#include <QByteArray>
#include <QImage>
#include <QString>
#include <QtGlobal>

namespace Apk {

class Manifest;
class ResourceTable;
class ZipReader;

/** Where the icon comes from. */
struct IconSource {
    enum Kind { None, Drawable, Adaptive, Heuristic };
    Kind kind = None;
    Apk::Drawable drawable;    //!< Drawable/Heuristic: what to render
    QString adaptiveEntry;     //!< Adaptive: the adaptive-icon XML
    Apk::Drawable foreground;
    Apk::Drawable background;
    QString toString() const;
};

class IconRenderer
{
public:
    IconRenderer(ZipReader &zip, const ResourceTable *table);

    bool select(const Manifest &manifest, IconSource *source, QString *error);
    /** Renders `source` to an `size` x `size` PNG; falls back to a placeholder. */
    bool render(const IconSource &source, int size, QByteArray *png, QString *error);
    QImage renderImage(const IconSource &source, int size, QString *error);
    static QImage placeholder(int size);
    static bool encodePng(const QImage &image, QByteArray *png);

private:
    bool findAdaptive(const QString &xmlPath, const DrawableRenderer &renderer, IconSource *source) const;
    QString heuristicRaster(const DrawableRenderer &renderer) const;

    ZipReader &m_zip;
    const ResourceTable *m_table;
};

} // namespace Apk

#endif // PENGUDROID_PACKAGER_ICONRENDERER_H
