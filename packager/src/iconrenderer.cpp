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
#include <QImageReader>
#include <QPainter>
#include <QRegularExpression>
#include <QSet>

namespace Apk {

namespace {

/** Adaptive layers are 108dp wide with a 72dp visible area in the middle. */
const int kAdaptiveVisibleRatio = 72;
const int kAdaptiveCanvasRatio = 108;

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

bool IconRenderer::findAdaptive(quint32 id, IconSource *source)
{
    if (!m_table || !id)
        return false;
    QString xmlPath;
    for (const ConfigValue &cv : m_table->values(id)) {
        if (cv.value.isString() && m_table->stringValue(cv.value).endsWith(QLatin1String(".xml"))
            && cv.locale.isEmpty()) {
            xmlPath = m_table->stringValue(cv.value);
            break;
        }
    }
    if (xmlPath.isEmpty() || !m_zip.entry(xmlPath))
        return false;
    DrawableRenderer renderer(m_zip, m_table);
    XmlNode root;
    if (!renderer.loadXmlPublic(xmlPath, &root) || root.name != QLatin1String("adaptive-icon"))
        return false;
    const XmlNode *fg = root.child(QStringLiteral("foreground"));
    const XmlNode *bg = root.child(QStringLiteral("background"));
    if (!fg || !fg->attr(QStringLiteral("drawable")))
        return false;
    Drawable foreground = renderer.resolveValue(*fg->attr(QStringLiteral("drawable")));
    if (foreground.isNull())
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

QString IconRenderer::heuristicRaster() const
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
            if (QString::fromLatin1(density).isEmpty() || folder.contains(needle))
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
    QSet<quint32> seen;
    for (quint32 id : ids) {
        if (seen.contains(id))
            continue;
        seen.insert(id);
        // A raster of the icon resource itself is the most faithful choice;
        // vectors and other drawables come next, adaptive layers last.
        QList<ConfigValue> all = m_table ? m_table->values(id) : QList<ConfigValue>();
        int bestRank = -1002;
        QString bestRaster;
        const QList<QByteArray> formats = QImageReader::supportedImageFormats();
        auto decodable = [&](const QString &path) {
            const QByteArray suffix = path.section(QLatin1Char('.'), -1).toLower().toLatin1();
            return formats.contains(suffix) || suffix == "png"; // PNG is built into Qt
        };
        for (const ConfigValue &cv : all) {
            if (!cv.value.isString() || !cv.locale.isEmpty())
                continue;
            const QString path = m_table->stringValue(cv.value);
            const QString lower = path.toLower();
            if (!(lower.endsWith(QStringLiteral(".png")) || lower.endsWith(QStringLiteral(".webp"))
                  || lower.endsWith(QStringLiteral(".jpg")) || lower.endsWith(QStringLiteral(".jpeg"))))
                continue;
            if (!m_zip.entry(path))
                continue;
            const int density = cv.density == 0xfffe || cv.density == 0xffff ? -1 : int(cv.density);
            // Formats without a decoder (WebP needs the device plugin) rank
            // below anything decodable so a fallback is still produced.
            const int rank = density + (decodable(path) ? 0 : -1000);
            if (rank > bestRank) {
                bestRank = rank;
                bestRaster = path;
            }
        }
        if (!bestRaster.isEmpty()) {
            source->kind = IconSource::Drawable;
            source->drawable = renderer.resolveValue(AttrValue::typed(0x03, 0, bestRaster, QStringList()));
            if (source->drawable.kind == Drawable::Raster && bestRank < -1000) {
                // Undecodable here: try vectors or adaptive layers first.
                IconSource alternative;
                const Drawable resolved = renderer.resolve(id);
                if (!resolved.isNull() && resolved.kind != Drawable::Raster
                    && (resolved.kind == Drawable::Vector || resolved.kind == Drawable::Shape
                        || resolved.kind == Drawable::Layer || resolved.kind == Drawable::Inset)) {
                    alternative.kind = IconSource::Drawable;
                    alternative.drawable = resolved;
                    *source = alternative;
                    return true;
                }
                if (findAdaptive(id, &alternative)) {
                    *source = alternative;
                    return true;
                }
            }
            return true;
        }
        const Drawable resolved = renderer.resolve(id);
        if (!resolved.isNull() && resolved.kind != Drawable::Unknown) {
            if (resolved.kind == Drawable::Vector || resolved.kind == Drawable::Shape
                || resolved.kind == Drawable::Layer || resolved.kind == Drawable::Inset) {
                source->kind = IconSource::Drawable;
                source->drawable = resolved;
                return true;
            }
        }
        IconSource adaptive;
        if (findAdaptive(id, &adaptive)) {
            *source = adaptive;
            return true;
        }
    }
    const QString heuristic = heuristicRaster();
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
        QImage base(canvas, canvas, QImage::Format_ARGB32_Premultiplied);
        if (source.background.isNull()) {
            base.fill(Qt::transparent);
        } else {
            base = renderer.render(source.background, canvas);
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
