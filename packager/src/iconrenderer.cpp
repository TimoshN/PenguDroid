/*
 * Launcher icon selection and rendering. See iconrenderer.h.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "iconrenderer.h"
#include "apkinfo.h"
#include "axml.h"
#include "zipreader.h"

#include <QBuffer>
#include <QColor>
#include <QPainter>
#include <QRegularExpression>
#include <QSet>

#include <algorithm>

namespace Apk {

namespace {

/** Adaptive layers are 108dp wide with a 72dp visible area in the middle. */
const int kAdaptiveVisibleRatio = 72;
const int kAdaptiveCanvasRatio = 108;
const int kDrawableProbeSize = 64;

bool hasVisiblePixels(const QImage &image)
{
    if (image.isNull())
        return false;
    if (!image.hasAlphaChannel())
        return true;
    const QImage rgba = image.convertToFormat(QImage::Format_ARGB32_Premultiplied);
    for (int y = 0; y < rgba.height(); ++y) {
        const auto *pixels = reinterpret_cast<const QRgb *>(rgba.constScanLine(y));
        for (int x = 0; x < rgba.width(); ++x)
            if (qAlpha(pixels[x]))
                return true;
    }
    return false;
}

} // namespace

QString IconSource::toString() const
{
    switch (kind) {
    case Drawable:
        return QStringLiteral("drawable:") + drawable.sourceEntry;
    case Adaptive:
        return QStringLiteral("adaptive:") + adaptiveEntry + QStringLiteral(" fg=") + foreground.sourceEntry
               + QStringLiteral(" bg=") + background.sourceEntry;
    case Heuristic:
        return QStringLiteral("heuristic:") + drawable.sourceEntry;
    case None:
    default:
        return QStringLiteral("none");
    }
}

IconRenderer::IconRenderer(ZipReader &zip, const ResourceTable *table)
    : m_zip(zip)
    , m_table(table)
{
}

bool IconRenderer::findAdaptive(const QString &xmlPath, const DrawableRenderer &renderer,
                                IconSource *source) const
{
    XmlNode root;
    if (!renderer.loadXmlPublic(xmlPath, &root) || root.name != QLatin1String("adaptive-icon"))
        return false;
    const XmlNode *fg = root.child(QStringLiteral("foreground"));
    const XmlNode *bg = root.child(QStringLiteral("background"));
    if (!fg || !fg->attr(QStringLiteral("drawable")))
        return false;
    Drawable foreground = renderer.resolveValue(*fg->attr(QStringLiteral("drawable")));
    if (foreground.isNull() || !hasVisiblePixels(renderer.render(foreground, kDrawableProbeSize)))
        return false;
    Drawable background;
    if (bg && bg->attr(QStringLiteral("drawable")))
        background = renderer.resolveValue(*bg->attr(QStringLiteral("drawable")));
    source->kind = IconSource::Adaptive;
    source->adaptiveEntry = xmlPath;
    source->foreground = foreground;
    source->background = background;
    return true;
}

QString IconRenderer::heuristicRaster(const DrawableRenderer &renderer) const
{
    const QRegularExpression pattern(
        QStringLiteral("^res/(mipmap|drawable)[^/]*/(ic_launcher|ic_launcher_round|icon|logo|app_icon)[^/]*\\.(png|webp|jpg|jpeg)$"),
        QRegularExpression::CaseInsensitiveOption);
    const char *const densities[] = {"xxxhdpi", "xxhdpi", "xhdpi", "hdpi", "mdpi", "ldpi", ""};
    for (const char *density : densities) {
        const QString needle = QLatin1String("-") + QString::fromLatin1(density);
        for (const ZipEntry &entry : m_zip.entries()) {
            if (entry.isDir() || !pattern.match(entry.name).hasMatch())
                continue;
            const QString folder = entry.name.section(QLatin1Char('/'), 1, 1);
            if ((*density == '\0' || folder.contains(needle))
                && hasVisiblePixels(renderer.loadRaster(entry.name)))
                return entry.name;
        }
    }
    return QString();
}

bool IconRenderer::select(const Manifest &manifest, IconSource *source, QString *error)
{
    *source = IconSource();
    DrawableRenderer renderer(m_zip, m_table);
    QList<quint32> ids;
    if (manifest.appIcon)
        ids.append(manifest.appIcon);
    if (const ActivityInfo *launcher = manifest.launcherActivity())
        if (launcher->icon)
            ids.append(launcher->icon);
    if (manifest.appRoundIcon)
        ids.append(manifest.appRoundIcon);
    auto useDrawable = [&](const Drawable &drawable) {
        const bool visible = drawable.kind == Drawable::Raster
            ? hasVisiblePixels(renderer.loadRaster(drawable.rasterEntry))
            : !drawable.isNull() && hasVisiblePixels(renderer.render(drawable, kDrawableProbeSize));
        if (!visible)
            return false;
        source->kind = IconSource::Drawable;
        source->drawable = drawable;
        return true;
    };
    auto drawableAt = [&](const QString &path) {
        return renderer.resolveValue(AttrValue::typed(0x03, 0, path, QStringList()));
    };
    QSet<quint32> seen;
    for (quint32 id : ids) {
        if (!m_table || seen.contains(id))
            continue;
        seen.insert(id);
        // Prefer visible rasters in descending density order. A transparent
        // stub or an undecodable raster (e.g. WebP without a plugin) must not
        // prevent trying the other configurations or adaptive XML.
        QList<QPair<int, QString>> rasters;
        QStringList xmlPaths;
        const QList<ConfigValue> all = m_table->values(id);
        for (const ConfigValue &cv : all) {
            if (!cv.value.isString() || !cv.locale.isEmpty())
                continue;
            const QString path = m_table->stringValue(cv.value);
            const QString lower = path.toLower();
            if (lower.endsWith(QLatin1String(".xml"))) {
                xmlPaths.append(path);
            } else if (lower.endsWith(QLatin1String(".png")) || lower.endsWith(QLatin1String(".webp"))
                       || lower.endsWith(QLatin1String(".jpg")) || lower.endsWith(QLatin1String(".jpeg"))) {
                const int density = cv.density >= 0xfffe ? -1 : int(cv.density);
                rasters.append(qMakePair(density, path));
            }
        }
        std::stable_sort(rasters.begin(), rasters.end(),
                         [](const QPair<int, QString> &a, const QPair<int, QString> &b) {
            return a.first > b.first;
        });
        for (const auto &raster : rasters)
            if (useDrawable(drawableAt(raster.second)))
                return true;
        for (const QString &xmlPath : xmlPaths)
            if (useDrawable(drawableAt(xmlPath)) || findAdaptive(xmlPath, renderer, source))
                return true;
        // The resource may be an alias rather than a file path.
        if (useDrawable(renderer.resolve(id)))
            return true;
    }
    const QString heuristic = heuristicRaster(renderer);
    if (!heuristic.isEmpty()) {
        source->kind = IconSource::Heuristic;
        source->drawable = renderer.resolveValue(AttrValue::typed(0x03, 0, heuristic, QStringList()));
        return true;
    }
    *error = QStringLiteral("no launcher icon found in the APK; using a placeholder");
    source->kind = IconSource::None;
    return true;
}

QImage IconRenderer::renderImage(const IconSource &source, int size, QString *error)
{
    DrawableRenderer renderer(m_zip, m_table);
    switch (source.kind) {
    case IconSource::Drawable:
    case IconSource::Heuristic: {
        const QImage image = renderer.render(source.drawable, size);
        if (image.isNull()) {
            if (error)
                *error = QStringLiteral("cannot render %1").arg(source.drawable.sourceEntry);
            return placeholder(size);
        }
        return image.convertToFormat(QImage::Format_ARGB32);
    }
    case IconSource::Adaptive: {
        const int canvas = size * kAdaptiveCanvasRatio / kAdaptiveVisibleRatio;
        QImage base = source.background.isNull() ? QImage() : renderer.render(source.background, canvas);
        if (base.isNull()) {
            base = QImage(canvas, canvas, QImage::Format_ARGB32_Premultiplied);
            base.fill(Qt::transparent);
        }
        const QImage foreground = renderer.render(source.foreground, canvas);
        if (!foreground.isNull()) {
            QPainter painter(&base);
            painter.drawImage(0, 0, foreground);
            painter.end();
        }
        const int margin = (canvas - size) / 2;
        return base.copy(margin, margin, size, size).convertToFormat(QImage::Format_ARGB32);
    }
    case IconSource::None:
    default:
        return placeholder(size);
    }
}

bool IconRenderer::render(const IconSource &source, int size, QByteArray *png, QString *error)
{
    const QImage image = renderImage(source, size, error);
    if (image.isNull()) {
        *error = QStringLiteral("icon rendering produced no image");
        return false;
    }
    return encodePng(image, png);
}

bool IconRenderer::encodePng(const QImage &image, QByteArray *png)
{
    QBuffer buffer;
    buffer.open(QIODevice::WriteOnly);
    if (!image.save(&buffer, "PNG"))
        return false;
    *png = buffer.data();
    return true;
}

QImage IconRenderer::placeholder(int size)
{
    QImage image(size, size, QImage::Format_ARGB32_Premultiplied);
    image.fill(QColor(QStringLiteral("#1b2a41")));
    QPainter painter(&image);
    painter.setRenderHint(QPainter::Antialiasing);
    painter.setBrush(QColor(QStringLiteral("#39c2d7")));
    painter.setPen(Qt::NoPen);
    const qreal inset = size * 0.18;
    painter.drawRoundedRect(QRectF(inset, inset, size - inset * 2, size - inset * 2), size * 0.2, size * 0.2);
    painter.setBrush(QColor(QStringLiteral("#ffffff")));
    painter.drawEllipse(QPointF(size * 0.5, size * 0.47), size * 0.14, size * 0.17);
    painter.end();
    return image.convertToFormat(QImage::Format_ARGB32);
}

} // namespace Apk
