/*
 * Android drawable resolution and rendering. See drawable.h.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "drawable.h"
#include "resources.h"
#include "zipreader.h"

#include <QBuffer>
#include <QImageReader>
#include <QPainter>
#include <QPainterPath>
#include <QRegularExpression>
#include <QXmlStreamReader>

#include <cmath>

namespace Apk {

namespace {

const int kMaxDepth = 8;
const qreal kAdaptiveCanvasDp = 108.0;

qreal sqr(qreal v)
{
    return v * v;
}

/** Angle between two vectors in radians, in (-pi, pi]. */
qreal angleBetween(qreal ux, qreal uy, qreal vx, qreal vy)
{
    const qreal dot = ux * vx + uy * vy;
    const qreal len = std::sqrt((sqr(ux) + sqr(uy)) * (sqr(vx) + sqr(vy)));
    qreal angle = std::acos(qBound<qreal>(-1.0, len > 0 ? dot / len : 1.0, 1.0));
    if (ux * vy - uy * vx < 0)
        angle = -angle;
    return angle;
}

/** SVG endpoint arc converted to cubic Bézier segments. */
void arcTo(QPainterPath &path, qreal x0, qreal y0, qreal rx, qreal ry, qreal phiDegrees,
           bool largeArc, bool sweep, qreal x1, qreal y1)
{
    if (std::fabs(x1 - x0) < 1e-9 && std::fabs(y1 - y0) < 1e-9)
        return;
    rx = std::fabs(rx);
    ry = std::fabs(ry);
    if (rx < 1e-9 || ry < 1e-9) {
        path.lineTo(x1, y1);
        return;
    }
    const qreal phi = phiDegrees * M_PI / 180.0;
    const qreal cosPhi = std::cos(phi);
    const qreal sinPhi = std::sin(phi);
    const qreal dx2 = (x0 - x1) / 2.0;
    const qreal dy2 = (y0 - y1) / 2.0;
    const qreal x1p = cosPhi * dx2 + sinPhi * dy2;
    const qreal y1p = -sinPhi * dx2 + cosPhi * dy2;
    qreal lambda = sqr(x1p / rx) + sqr(y1p / ry);
    if (lambda > 1) {
        const qreal scale = std::sqrt(lambda);
        rx *= scale;
        ry *= scale;
        lambda = 1;
    }
    const qreal sign = largeArc == sweep ? -1.0 : 1.0;
    const qreal numerator = sqr(rx) * sqr(ry) - sqr(rx) * sqr(y1p) - sqr(ry) * sqr(x1p);
    const qreal denominator = sqr(rx) * sqr(y1p) + sqr(ry) * sqr(x1p);
    const qreal coefficient = denominator > 0 ? sign * std::sqrt(qMax<qreal>(0.0, numerator / denominator)) : 0.0;
    const qreal cxp = coefficient * rx * y1p / ry;
    const qreal cyp = -coefficient * ry * x1p / rx;
    const qreal cx = cosPhi * cxp - sinPhi * cyp + (x0 + x1) / 2.0;
    const qreal cy = sinPhi * cxp + cosPhi * cyp + (y0 + y1) / 2.0;
    qreal theta1 = angleBetween(1.0, 0.0, (x1p - cxp) / rx, (y1p - cyp) / ry);
    qreal dTheta = angleBetween((x1p - cxp) / rx, (y1p - cyp) / ry, (-x1p - cxp) / rx, (-y1p - cyp) / ry);
    if (!sweep && dTheta > 0)
        dTheta -= 2 * M_PI;
    else if (sweep && dTheta < 0)
        dTheta += 2 * M_PI;
    const int segments = qMax(1, int(std::ceil(std::fabs(dTheta) / (M_PI / 2))));
    const qreal delta = dTheta / segments;
    const qreal t = 4.0 / 3.0 * std::tan(delta / 4);
    auto pointAt = [&](qreal theta) {
        return QPointF(cx + rx * cosPhi * std::cos(theta) - ry * sinPhi * std::sin(theta),
                       cy + rx * sinPhi * std::cos(theta) + ry * cosPhi * std::sin(theta));
    };
    auto derivativeAt = [&](qreal theta) {
        return QPointF(-rx * cosPhi * std::sin(theta) - ry * sinPhi * std::cos(theta),
                       -rx * sinPhi * std::sin(theta) + ry * cosPhi * std::cos(theta));
    };
    for (int i = 0; i < segments; ++i) {
        const qreal a1 = theta1 + i * delta;
        const qreal a2 = a1 + delta;
        const QPointF p1 = pointAt(a1);
        const QPointF p2 = pointAt(a2);
        const QPointF d1 = derivativeAt(a1);
        const QPointF d2 = derivativeAt(a2);
        path.cubicTo(p1 + t * d1, p2 - t * d2, p2);
    }
}

/** Token reader for SVG path data. */
class PathScanner {
public:
    explicit PathScanner(const QString &text)
        : m_text(text)
    {
    }

    bool atEnd()
    {
        skip();
        return m_at >= m_text.size();
    }
    QChar command()
    {
        skip();
        return m_at < m_text.size() ? m_text.at(m_at++) : QChar();
    }
    bool number(qreal *value)
    {
        const auto match = matchNumber();
        if (!match.hasMatch())
            return false;
        *value = match.capturedRef(0).toDouble();
        m_at += match.capturedLength();
        return true;
    }
    bool peekNumber()
    {
        return matchNumber().hasMatch();
    }

private:
    QRegularExpressionMatch matchNumber()
    {
        skip();
        static const QRegularExpression pattern(QStringLiteral("[-+]?(?:\\d+\\.?\\d*|\\.\\d+)(?:[eE][-+]?\\d+)?"));
        QRegularExpressionMatch match = pattern.match(m_text, m_at);
        // Only accept a number that starts exactly here; otherwise the next
        // token is a command letter.
        if (!match.hasMatch() || match.capturedStart() != m_at)
            return QRegularExpressionMatch();
        return match;
    }
    void skip()
    {
        while (m_at < m_text.size() && (m_text.at(m_at).isSpace() || m_text.at(m_at) == QLatin1Char(',')))
            ++m_at;
    }
    const QString &m_text;
    int m_at = 0;
};

} // namespace

bool parsePathData(const QString &data, QPainterPath *path)
{
    PathScanner scanner(data);
    QPointF current;
    QPointF subpathStart;
    QPointF lastControl;
    bool lastWasCurve = false;
    qreal x0 = 0, y0 = 0, x1 = 0, y1 = 0, x2 = 0, y2 = 0, rx = 0, ry = 0, phi = 0, flag1 = 0, flag2 = 0;
    auto readPair = [&](qreal *x, qreal *y) -> bool { return scanner.number(x) && scanner.number(y); };
    auto point = [&](bool relative, qreal x, qreal y) {
        return relative ? current + QPointF(x, y) : QPointF(x, y);
    };
    while (!scanner.atEnd()) {
        const QChar command = scanner.command();
        if (!command.isLetter())
            return false;
        const bool relative = command.isLower();
        const QChar kind = command.toUpper();
        bool ok = true;
        switch (kind.unicode()) {
        case 'M': {
            ok = readPair(&x0, &y0);
            if (!ok)
                break;
            current = point(relative, x0, y0);
            subpathStart = current;
            path->moveTo(current);
            while (readPair(&x0, &y0)) {
                current = point(relative, x0, y0);
                path->lineTo(current);
            }
            lastControl = current;
            break;
        }
        case 'L': {
            do {
                ok = readPair(&x0, &y0);
                if (!ok)
                    break;
                current = point(relative, x0, y0);
                path->lineTo(current);
            } while (scanner.peekNumber());
            lastControl = current;
            break;
        }
        case 'H': {
            do {
                ok = scanner.number(&x0);
                if (!ok)
                    break;
                current.setX(relative ? current.x() + x0 : x0);
                path->lineTo(current);
            } while (scanner.peekNumber());
            lastControl = current;
            break;
        }
        case 'V': {
            do {
                ok = scanner.number(&y0);
                if (!ok)
                    break;
                current.setY(relative ? current.y() + y0 : y0);
                path->lineTo(current);
            } while (scanner.peekNumber());
            lastControl = current;
            break;
        }
        case 'C': {
            do {
                ok = scanner.number(&x1) && scanner.number(&y1) && scanner.number(&x2) && scanner.number(&y2)
                     && scanner.number(&x0) && scanner.number(&y0);
                if (!ok)
                    break;
                const QPointF c1 = point(relative, x1, y1);
                const QPointF c2 = point(relative, x2, y2);
                current = point(relative, x0, y0);
                path->cubicTo(c1, c2, current);
                lastControl = c2;
            } while (scanner.peekNumber());
            break;
        }
        case 'S': {
            do {
                ok = scanner.number(&x2) && scanner.number(&y2) && scanner.number(&x0) && scanner.number(&y0);
                if (!ok)
                    break;
                const QPointF reflected = lastWasCurve ? QPointF(2 * current.x() - lastControl.x(),
                                                                 2 * current.y() - lastControl.y())
                                                       : current;
                const QPointF c2 = point(relative, x2, y2);
                current = point(relative, x0, y0);
                path->cubicTo(reflected, c2, current);
                lastControl = c2;
            } while (scanner.peekNumber());
            break;
        }
        case 'Q': {
            do {
                ok = scanner.number(&x1) && scanner.number(&y1) && scanner.number(&x0) && scanner.number(&y0);
                if (!ok)
                    break;
                const QPointF control = point(relative, x1, y1);
                const QPointF end = point(relative, x0, y0);
                const qreal cx = current.x() + 2.0 / 3.0 * (control.x() - current.x());
                const qreal cy = current.y() + 2.0 / 3.0 * (control.y() - current.y());
                const qreal ex = end.x() + 2.0 / 3.0 * (control.x() - end.x());
                const qreal ey = end.y() + 2.0 / 3.0 * (control.y() - end.y());
                path->cubicTo(QPointF(cx, cy), QPointF(ex, ey), end);
                current = end;
                lastControl = control;
            } while (scanner.peekNumber());
            break;
        }
        case 'T': {
            do {
                ok = readPair(&x0, &y0);
                if (!ok)
                    break;
                const QPointF end = point(relative, x0, y0);
                const QPointF reflected = lastWasCurve ? QPointF(2 * current.x() - lastControl.x(),
                                                                 2 * current.y() - lastControl.y())
                                                       : current;
                const qreal cx = current.x() + 2.0 / 3.0 * (reflected.x() - current.x());
                const qreal cy = current.y() + 2.0 / 3.0 * (reflected.y() - current.y());
                const qreal ex = end.x() + 2.0 / 3.0 * (reflected.x() - end.x());
                const qreal ey = end.y() + 2.0 / 3.0 * (reflected.y() - end.y());
                path->cubicTo(QPointF(cx, cy), QPointF(ex, ey), end);
                current = end;
                lastControl = reflected;
            } while (scanner.peekNumber());
            break;
        }
        case 'A': {
            do {
                ok = scanner.number(&rx) && scanner.number(&ry) && scanner.number(&phi) && scanner.number(&flag1)
                     && scanner.number(&flag2) && scanner.number(&x0) && scanner.number(&y0);
                if (!ok)
                    break;
                const QPointF end = point(relative, x0, y0);
                arcTo(*path, current.x(), current.y(), rx, ry, phi, flag1 != 0, flag2 != 0, end.x(), end.y());
                current = end;
            } while (scanner.peekNumber());
            lastControl = current;
            break;
        }
        case 'Z': {
            current = subpathStart;
            path->closeSubpath();
            break;
        }
        default:
            return false;
        }
        if (!ok)
            return false;
        lastWasCurve = kind == QLatin1Char('C') || kind == QLatin1Char('S') || kind == QLatin1Char('Q')
                       || kind == QLatin1Char('T');
    }
    return true;
}

// ---------------------------------------------------------------------------
// DrawableRenderer
// ---------------------------------------------------------------------------

namespace {

bool stripUnit(const QString &text, qreal *value)
{
    QString number = text.trimmed();
    static const QRegularExpression pattern(QStringLiteral("^([-+]?\\d*\\.?\\d+(?:[eE][-+]?\\d+)?)\\s*(dp|dip|px|sp|pt|mm|in|%)?$"));
    const auto match = pattern.match(number);
    if (!match.hasMatch())
        return false;
    *value = match.capturedRef(1).toDouble();
    return true;
}

/** TypedValue.complexToFloat for dimension/fraction values. */
qreal complexToFloat(quint32 data)
{
    const qint32 value = static_cast<qint32>(data & 0xffffff00u);
    const int radix = (data >> 4) & 0x3;
    const qreal mantissaMult = 1.0 / (1 << 8);
    const qreal radixMults[4] = {1.0 * mantissaMult, 1.0 / (1 << 7) * mantissaMult,
                                 1.0 / (1 << 15) * mantissaMult, 1.0 / (1 << 23) * mantissaMult};
    return qreal(value) * radixMults[radix];
}

QColor parseColorString(const QString &text)
{
    QString s = text.trimmed();
    if (!s.startsWith(QLatin1Char('#')))
        return QColor();
    s.remove(0, 1);
    if (s.size() == 3)
        s = QString(s.at(0)) + s.at(0) + s.at(1) + s.at(1) + s.at(2) + s.at(2) + QLatin1String("ff");
    else if (s.size() == 4)
        s = QString(s.at(0)) + s.at(0) + s.at(1) + s.at(1) + s.at(2) + s.at(2) + s.at(3) + s.at(3);
    else if (s.size() == 6)
        s += QLatin1String("ff");
    if (s.size() != 8)
        return QColor();
    bool ok = false;
    const quint32 argb = s.toUInt(&ok, 16);
    return ok ? QColor::fromRgba(argb) : QColor();
}

/** Attribute access that tolerates missing attributes. */
qreal attrNumber(const DrawableRenderer *renderer, const XmlNode &node, const QString &name, qreal fallback)
{
    const AttrValue *value = node.attr(name);
    return value ? renderer->number(*value, fallback) : fallback;
}

QColor attrColor(const DrawableRenderer *renderer, const XmlNode &node, const QString &name)
{
    const AttrValue *value = node.attr(name);
    return value ? renderer->color(*value, 0) : QColor();
}

bool hasAttr(const XmlNode &node, const QString &name)
{
    return node.attr(name) != nullptr;
}

QColor colorFromResValue(const ResValue &value, const ResourceTable *table)
{
    if (value.isColor())
        return QColor::fromRgba(value.data);
    if (value.isString())
        return parseColorString(table->stringValue(value));
    return QColor();
}

/** Maps text XML to the same XmlNode structure the binary parser produces. */
bool parseTextXml(const QByteArray &data, XmlNode *node)
{
    QXmlStreamReader reader(data);
    QVector<XmlNode *> stack;
    XmlNode root;
    bool haveRoot = false;
    while (!reader.atEnd()) {
        switch (reader.readNext()) {
        case QXmlStreamReader::StartElement: {
            XmlNode element;
            element.name = reader.name().toString();
            for (const QXmlStreamAttribute &attribute : reader.attributes()) {
                QString name = attribute.name().toString();
                if (attribute.namespaceUri().isEmpty())
                    name = attribute.qualifiedName().toString();
                AttrValue value;
                value.kind = AttrValue::String;
                value.string = attribute.value().toString();
                element.attributes.append(qMakePair(name, value));
            }
            if (stack.isEmpty()) {
                if (haveRoot)
                    return false;
                root = element;
                haveRoot = true;
                stack.append(&root);
            } else {
                XmlNode *parent = stack.last();
                parent->children.append(element);
                stack.append(&parent->children.last());
            }
            break;
        }
        case QXmlStreamReader::EndElement:
            if (!stack.isEmpty())
                stack.removeLast();
            break;
        default:
            break;
        }
    }
    if (reader.hasError() || !haveRoot)
        return false;
    *node = root;
    return true;
}

/** Parses an Android color reference such as `@color/name` or a literal. */
} // namespace

DrawableRenderer::DrawableRenderer(ZipReader &zip, const ResourceTable *table)
    : m_zip(zip)
    , m_table(table)
{
}

bool DrawableRenderer::loadXml(const QString &entry, XmlNode *node) const
{
    const ZipEntry *found = m_zip.entry(entry);
    if (!found)
        return false;
    QString error;
    const QByteArray bytes = m_zip.readEntry(*found, 4 << 20, &error);
    if (bytes.isEmpty())
        return false;
    if (BinaryXml::parse(bytes, node, &error))
        return true;
    return parseTextXml(bytes, node);
}

QColor DrawableRenderer::color(const AttrValue &value, int depth) const
{
    if (depth > kMaxDepth)
        return QColor();
    if (value.kind == AttrValue::Color || value.kind == AttrValue::Int)
        return QColor::fromRgba(quint32(value.integer));
    if (value.kind == AttrValue::Reference && m_table) {
        // Color state lists: take the first colour of the default configuration.
        const QList<ConfigValue> all = m_table->values(value.reference);
        QString xmlPath;
        for (const ConfigValue &cv : all) {
            if (cv.value.isColor())
                return QColor::fromRgba(cv.value.data);
            if (cv.value.isString()) {
                const QString text = m_table->stringValue(cv.value);
                if (text.startsWith(QLatin1Char('#')))
                    return parseColorString(text);
                if (text.endsWith(QLatin1String(".xml")) && xmlPath.isEmpty())
                    xmlPath = text;
            }
        }
        if (!xmlPath.isEmpty()) {
            XmlNode node;
            if (loadXml(xmlPath, &node)) {
                if (node.name == QLatin1String("selector")) {
                    for (const XmlNode *item : node.childrenNamed(QStringLiteral("item")))
                        if (item->attr(QStringLiteral("color")))
                            return color(*item->attr(QStringLiteral("color")), depth + 1);
                } else if (node.name == QLatin1String("color")) {
                    // Text-only form; the value lives in the resource table.
                }
            }
        }
        return QColor();
    }
    if (value.kind == AttrValue::String)
        return parseColorString(value.string);
    return QColor();
}

QBrush DrawableRenderer::gradientFromNode(const XmlNode &gradient) const
{
    QList<QPair<qreal, QColor>> stops;
    for (const XmlNode *item : gradient.childrenNamed(QStringLiteral("item"))) {
        const AttrValue *stopColor = item->attr(QStringLiteral("color"));
        if (!stopColor)
            continue;
        const AttrValue *offset = item->attr(QStringLiteral("offset"));
        stops.append(qMakePair(offset ? number(*offset) : qreal(0), color(*stopColor)));
    }
    if (stops.isEmpty())
        return QBrush(Qt::transparent);
    const int type = int(attrNumber(this, gradient, QStringLiteral("type"), 0));
    const QPointF center(attrNumber(this, gradient, QStringLiteral("centerX"), 0),
                         attrNumber(this, gradient, QStringLiteral("centerY"), 0));
    QGradient *fill = nullptr;
    if (type == 1) {
        fill = new QRadialGradient(center, attrNumber(this, gradient, QStringLiteral("radius"), 0));
    } else if (type == 2) {
        fill = new QConicalGradient(center, attrNumber(this, gradient, QStringLiteral("angle"), 0));
    } else {
        fill = new QLinearGradient(
            QPointF(attrNumber(this, gradient, QStringLiteral("startX"), 0),
                    attrNumber(this, gradient, QStringLiteral("startY"), 0)),
            QPointF(attrNumber(this, gradient, QStringLiteral("endX"), 0),
                    attrNumber(this, gradient, QStringLiteral("endY"), 0)));
    }
    for (const auto &stop : stops)
        fill->setColorAt(qBound<qreal>(0.0, stop.first, 1.0), stop.second);
    QBrush result(*fill);
    delete fill;
    return result;
}

QBrush DrawableRenderer::brush(const AttrValue &value, bool *ok, int depth) const
{
    *ok = false;
    if (depth > kMaxDepth)
        return QBrush();
    if (value.kind == AttrValue::Reference && m_table) {
        // A colour resource may be a literal, a state list or a gradient.
        const QList<ConfigValue> all = m_table->values(value.reference);
        QString xmlPath;
        for (const ConfigValue &cv : all) {
            if (cv.value.isColor()) {
                *ok = true;
                return QBrush(QColor::fromRgba(cv.value.data));
            }
            if (cv.value.isString()) {
                const QString text = m_table->stringValue(cv.value);
                if (text.startsWith(QLatin1Char('#'))) {
                    *ok = true;
                    return QBrush(parseColorString(text));
                }
                if (text.endsWith(QLatin1String(".xml")) && xmlPath.isEmpty())
                    xmlPath = text;
            }
        }
        if (!xmlPath.isEmpty()) {
            XmlNode node;
            if (loadXml(xmlPath, &node)) {
                if (node.name == QLatin1String("gradient")) {
                    *ok = true;
                    return gradientFromNode(node);
                }
                for (const XmlNode *item : node.childrenNamed(QStringLiteral("item"))) {
                    if (item->attr(QStringLiteral("color"))) {
                        bool itemOk = false;
                        QBrush itemBrush = brush(*item->attr(QStringLiteral("color")), &itemOk, depth + 1);
                        if (itemOk) {
                            *ok = true;
                            return itemBrush;
                        }
                    }
                }
            }
        }
        return QBrush();
    }
    const QColor solid = color(value, depth);
    if (!solid.isValid())
        return QBrush();
    *ok = true;
    return QBrush(solid);
}

qreal DrawableRenderer::number(const AttrValue &value, qreal fallback) const
{
    switch (value.kind) {
    case AttrValue::Int:
        return qreal(value.integer);
    case AttrValue::Float:
        return value.number;
    case AttrValue::String: {
        qreal parsed = 0;
        return stripUnit(value.string, &parsed) ? parsed : fallback;
    }
    case AttrValue::Reference:
        if (m_table) {
            const ResValue resolved = m_table->defaultValue(value.reference);
            if (resolved.type == 0x05) // TYPE_DIMENSION
                return complexToFloat(resolved.data);
            if (resolved.isString()) {
                qreal parsed = 0;
                const QString text = m_table->stringValue(resolved);
                if (stripUnit(text, &parsed))
                    return parsed;
            }
            if (resolved.isInt())
                return qreal(qint32(resolved.data));
        }
        return fallback;
    default:
        return fallback;
    }
}

qreal DrawableRenderer::dimension(const QString &raw, qreal canvas) const
{
    QString text = raw.trimmed();
    if (text.endsWith(QLatin1Char('%'))) {
        text.chop(1);
        return text.toDouble() / 100.0 * canvas;
    }
    qreal parsed = 0;
    if (!stripUnit(text, &parsed))
        return 0;
    // Dimensions are in dp on a 108dp adaptive-icon canvas unless the text
    // is already a fraction.
    return parsed / kAdaptiveCanvasDp;
}

Drawable DrawableRenderer::fromEntry(const QString &entry, int depth) const
{
    Drawable drawable;
    drawable.sourceEntry = entry;
    const QString lower = entry.toLower();
    if (lower.endsWith(QStringLiteral(".png")) || lower.endsWith(QStringLiteral(".webp"))
        || lower.endsWith(QStringLiteral(".jpg")) || lower.endsWith(QStringLiteral(".jpeg"))) {
        drawable.kind = Drawable::Raster;
        drawable.rasterEntry = entry;
        return drawable;
    }
    if (!lower.endsWith(QStringLiteral(".xml")) || !m_zip.entry(entry))
        return drawable;
    XmlNode node;
    if (!loadXml(entry, &node))
        return drawable;
    const QString root = node.name;
    if (root == QLatin1String("vector") || root == QLatin1String("animated-vector")) {
        drawable.kind = Drawable::Vector;
        drawable.node = node;
        return drawable;
    }
    if (root == QLatin1String("shape")) {
        drawable.kind = Drawable::Shape;
        drawable.node = node;
        return drawable;
    }
    if (root == QLatin1String("layer-list")) {
        drawable.kind = Drawable::Layer;
        drawable.node = node;
        for (const XmlNode *item : node.childrenNamed(QStringLiteral("item"))) {
            if (item->attr(QStringLiteral("drawable")))
                drawable.children.append(resolveValue(*item->attr(QStringLiteral("drawable")), depth + 1));
        }
        return drawable;
    }
    if (root == QLatin1String("inset")) {
        drawable.kind = Drawable::Inset;
        drawable.node = node;
        if (node.attr(QStringLiteral("drawable")))
            drawable.children.append(resolveValue(*node.attr(QStringLiteral("drawable")), depth + 1));
        const qreal all = node.attr(QStringLiteral("inset")) ? dimension(node.attrString(QStringLiteral("inset")), 1) : 0;
        drawable.insetFractions[0] = node.attr(QStringLiteral("insetLeft"))
                                         ? dimension(node.attrString(QStringLiteral("insetLeft")), 1) : all;
        drawable.insetFractions[1] = node.attr(QStringLiteral("insetTop"))
                                         ? dimension(node.attrString(QStringLiteral("insetTop")), 1) : all;
        drawable.insetFractions[2] = node.attr(QStringLiteral("insetRight"))
                                         ? dimension(node.attrString(QStringLiteral("insetRight")), 1) : all;
        drawable.insetFractions[3] = node.attr(QStringLiteral("insetBottom"))
                                         ? dimension(node.attrString(QStringLiteral("insetBottom")), 1) : all;
        return drawable;
    }
    if (root == QLatin1String("bitmap")) {
        drawable.kind = Drawable::Bitmap;
        drawable.node = node;
        if (node.attr(QStringLiteral("src")))
            drawable.children.append(resolveValue(*node.attr(QStringLiteral("src")), depth + 1));
        return drawable;
    }
    // State lists, level lists, transitions and ripples: use the first item.
    if (root == QLatin1String("selector") || root == QLatin1String("level-list")
        || root == QLatin1String("transition") || root == QLatin1String("ripple")
        || root == QLatin1String("animated-selector")) {
        Drawable resolved;
        for (const XmlNode *item : node.childrenNamed(QStringLiteral("item"))) {
            if (item->attr(QStringLiteral("drawable"))) {
                resolved = resolveValue(*item->attr(QStringLiteral("drawable")), depth + 1);
                if (!resolved.isNull())
                    return resolved;
            }
        }
        return resolved;
    }
    return drawable;
}

Drawable DrawableRenderer::resolveValue(const AttrValue &value, int depth) const
{
    Drawable drawable;
    if (depth > kMaxDepth)
        return drawable;
    if (value.isReference()) {
        return resolve(value.reference, depth + 1);
    }
    if (value.kind == AttrValue::Color || value.kind == AttrValue::Int) {
        drawable.kind = Drawable::Color;
        drawable.color = QColor::fromRgba(quint32(value.integer));
        return drawable;
    }
    if (value.kind == AttrValue::String) {
        const QString text = value.string.trimmed();
        if (text.startsWith(QLatin1Char('#'))) {
            drawable.kind = Drawable::Color;
            drawable.color = parseColorString(text);
            return drawable;
        }
        if (text.startsWith(QLatin1Char('@'))) {
            // `@drawable/name` without a compiled id: nothing to follow.
            return drawable;
        }
        // Anything else is a resource path straight from the table.
        return fromEntry(text, depth);
    }
    return drawable;
}

Drawable DrawableRenderer::resolve(quint32 id, int depth) const
{
    Drawable drawable;
    if (!m_table || !id || depth > kMaxDepth)
        return drawable;
    drawable.sourceEntry = QStringLiteral("@0x%1").arg(id, 8, 16, QLatin1Char('0'));
    const QList<ConfigValue> all = m_table->values(id);
    QString bestPath;
    int bestRank = -2;
    for (const ConfigValue &cv : all) {
        if (!cv.value.isString() || !cv.locale.isEmpty())
            continue;
        const QString path = m_table->stringValue(cv.value);
        if (path.isEmpty())
            continue;
        int rank = cv.density == 0xfffe || cv.density == 0xffff ? -1 : int(cv.density);
        if (path.endsWith(QLatin1String(".xml")))
            rank = -1; // prefer rasters over XML of the same resource
        if (rank > bestRank) {
            bestRank = rank;
            bestPath = path;
        }
    }
    if (!bestPath.isEmpty()) {
        Drawable fromFile = fromEntry(bestPath, depth);
        if (!fromFile.isNull())
            return fromFile;
    }
    const ResValue fallback = m_table->defaultValue(id);
    if (fallback.isColor()) {
        drawable.kind = Drawable::Color;
        drawable.color = colorFromResValue(fallback, m_table);
        return drawable;
    }
    if (fallback.isReference())
        return resolve(fallback.data, depth + 1);
    return drawable;
}

QImage DrawableRenderer::loadRaster(const QString &entry) const
{
    const ZipEntry *found = m_zip.entry(entry);
    if (!found)
        return QImage();
    QString error;
    const QByteArray bytes = m_zip.readEntry(*found, 64 << 20, &error);
    if (bytes.isEmpty())
        return QImage();
    QBuffer buffer;
    buffer.setData(bytes);
    buffer.open(QIODevice::ReadOnly);
    QImageReader reader(&buffer);
    reader.setAutoTransform(true);
    const QImage image = reader.read();
    return image.convertToFormat(QImage::Format_ARGB32_Premultiplied);
}

namespace {

void renderGroup(QPainter &painter, const DrawableRenderer *renderer, const XmlNode &group, qreal alpha);

void renderPath(QPainter &painter, const DrawableRenderer *renderer, const XmlNode &pathNode, qreal alpha)
{
    const QString data = pathNode.attrString(QStringLiteral("pathData"));
    if (data.isEmpty())
        return;
    QPainterPath path;
    path.setFillRule(pathNode.attrString(QStringLiteral("fillType")) == QLatin1String("evenOdd")
                          ? Qt::OddEvenFill
                          : Qt::WindingFill);
    if (!parsePathData(data, &path))
        return;
    const qreal fillAlpha = attrNumber(renderer, pathNode, QStringLiteral("fillAlpha"), 1.0) * alpha;
    if (hasAttr(pathNode, QStringLiteral("fillColor"))) {
        bool ok = false;
        QBrush fill = renderer->brush(*pathNode.attr(QStringLiteral("fillColor")), &ok);
        if (ok) {
            painter.setPen(Qt::NoPen);
            painter.setBrush(fill);
            if (fillAlpha < 1.0) {
                // Alpha on a gradient is applied by painting into a layer.
                painter.save();
                painter.setOpacity(fillAlpha);
                painter.drawPath(path);
                painter.restore();
            } else {
                painter.drawPath(path);
            }
        }
    }
    const QColor stroke = attrColor(renderer, pathNode, QStringLiteral("strokeColor"));
    if (stroke.isValid() && hasAttr(pathNode, QStringLiteral("strokeWidth"))) {
        const qreal strokeAlpha = attrNumber(renderer, pathNode, QStringLiteral("strokeAlpha"), 1.0) * alpha;
        QPen pen;
        pen.setWidthF(attrNumber(renderer, pathNode, QStringLiteral("strokeWidth"), 0));
        pen.setColor(QColor(stroke.red(), stroke.green(), stroke.blue(), int(255 * strokeAlpha)));
        const QString cap = pathNode.attrString(QStringLiteral("strokeLineCap"));
        pen.setCapStyle(cap == QLatin1String("round") ? Qt::RoundCap
                                                      : cap == QLatin1String("square") ? Qt::SquareCap : Qt::FlatCap);
        const QString join = pathNode.attrString(QStringLiteral("strokeLineJoin"));
        pen.setJoinStyle(join == QLatin1String("round") ? Qt::RoundJoin
                                                        : join == QLatin1String("bevel") ? Qt::BevelJoin
                                                                                          : Qt::MiterJoin);
        painter.setPen(pen);
        painter.setBrush(Qt::NoBrush);
        painter.drawPath(path);
    }
}

void renderGroup(QPainter &painter, const DrawableRenderer *renderer, const XmlNode &group, qreal alpha)
{
    for (const XmlNode &child : group.children) {
        if (child.name == QLatin1String("group")) {
            painter.save();
            const qreal pivotX = attrNumber(renderer, child, QStringLiteral("pivotX"), 0);
            const qreal pivotY = attrNumber(renderer, child, QStringLiteral("pivotY"), 0);
            painter.translate(attrNumber(renderer, child, QStringLiteral("translateX"), 0),
                              attrNumber(renderer, child, QStringLiteral("translateY"), 0));
            painter.translate(pivotX, pivotY);
            painter.rotate(attrNumber(renderer, child, QStringLiteral("rotation"), 0));
            painter.scale(attrNumber(renderer, child, QStringLiteral("scaleX"), 1),
                          attrNumber(renderer, child, QStringLiteral("scaleY"), 1));
            painter.translate(-pivotX, -pivotY);
            renderGroup(painter, renderer, child, alpha * attrNumber(renderer, child, QStringLiteral("alpha"), 1.0));
            painter.restore();
        } else if (child.name == QLatin1String("path")) {
            renderPath(painter, renderer, child, alpha);
        } else if (child.name == QLatin1String("clip-path")) {
            QPainterPath clip;
            if (parsePathData(child.attrString(QStringLiteral("pathData")), &clip))
                painter.setClipPath(clip, Qt::IntersectClip);
        }
    }
}

QImage scaledCover(const QImage &source, int width, int height)
{
    if (source.isNull())
        return QImage(width, height, QImage::Format_ARGB32_Premultiplied);
    const qreal ratio = qMax(qreal(width) / source.width(), qreal(height) / source.height());
    const int w = qMax(1, qRound(source.width() * ratio));
    const int h = qMax(1, qRound(source.height() * ratio));
    QImage current = source;
    while (current.width() / 2 >= w && current.height() / 2 >= h)
        current = current.scaled(current.width() / 2, current.height() / 2, Qt::IgnoreAspectRatio,
                                 Qt::SmoothTransformation);
    const QImage scaledImage = current.scaled(w, h, Qt::IgnoreAspectRatio, Qt::SmoothTransformation);
    QImage canvas(width, height, QImage::Format_ARGB32_Premultiplied);
    canvas.fill(Qt::transparent);
    QPainter painter(&canvas);
    painter.drawImage((width - w) / 2, (height - h) / 2, scaledImage);
    painter.end();
    return canvas;
}

} // namespace

QImage DrawableRenderer::renderVector(const XmlNode &vector, int size) const
{
    qreal viewportWidth = attrNumber(this, vector, QStringLiteral("viewportWidth"), 0);
    qreal viewportHeight = attrNumber(this, vector, QStringLiteral("viewportHeight"), 0);
    if (viewportWidth <= 0)
        viewportWidth = attrNumber(this, vector, QStringLiteral("width"), kAdaptiveCanvasDp);
    if (viewportHeight <= 0)
        viewportHeight = attrNumber(this, vector, QStringLiteral("height"), kAdaptiveCanvasDp);
    if (viewportWidth <= 0 || viewportHeight <= 0)
        return QImage();
    QImage image(size, size, QImage::Format_ARGB32_Premultiplied);
    image.fill(Qt::transparent);
    QPainter painter(&image);
    painter.setRenderHint(QPainter::Antialiasing, true);
    painter.setRenderHint(QPainter::SmoothPixmapTransform, true);
    // Cover the square canvas with the viewport, keeping the aspect ratio.
    const qreal scale = qMax(qreal(size) / viewportWidth, qreal(size) / viewportHeight);
    painter.translate(size / 2, size / 2);
    painter.scale(scale, scale);
    painter.translate(-viewportWidth / 2, -viewportHeight / 2);
    renderGroup(painter, this, vector, attrNumber(this, vector, QStringLiteral("alpha"), 1.0));
    painter.end();
    return image;
}

QImage DrawableRenderer::renderShape(const XmlNode &shape, int size) const
{
    QImage image(size, size, QImage::Format_ARGB32_Premultiplied);
    image.fill(Qt::transparent);
    QPainter painter(&image);
    painter.setRenderHint(QPainter::Antialiasing, true);
    const QString kind = shape.attrString(QStringLiteral("shape"));
    const QRectF rect(0, 0, size, size);
    QBrush brush(Qt::NoBrush);
    QPen pen(Qt::NoPen);
    const XmlNode *gradient = shape.child(QStringLiteral("gradient"));
    const XmlNode *solid = shape.child(QStringLiteral("solid"));
    if (gradient) {
        const QColor start = attrColor(this, *gradient, QStringLiteral("startColor"));
        const QColor end = attrColor(this, *gradient, QStringLiteral("endColor"));
        const QColor centerColor = attrColor(this, *gradient, QStringLiteral("centerColor"));
        const qreal angle = attrNumber(this, *gradient, QStringLiteral("angle"), 0) * M_PI / 180.0;
        const QString type = gradient->attrString(QStringLiteral("type"));
        QGradient *fill = nullptr;
        if (type == QLatin1String("radial")) {
            QRadialGradient *radial = new QRadialGradient(rect.center(), size / 2.0);
            radial->setColorAt(0, start);
            if (centerColor.isValid())
                radial->setColorAt(0.5, centerColor);
            radial->setColorAt(1, end);
            fill = radial;
        } else if (type == QLatin1String("sweep")) {
            QConicalGradient *conical = new QConicalGradient(rect.center(), angle * 180.0 / M_PI);
            conical->setColorAt(0, start);
            if (centerColor.isValid())
                conical->setColorAt(0.5, centerColor);
            conical->setColorAt(1, end);
            fill = conical;
        } else {
            const QPointF direction(std::cos(angle), -std::sin(angle));
            QLinearGradient *linear = new QLinearGradient(rect.center() - direction * (size / 2.0),
                                                          rect.center() + direction * (size / 2.0));
            linear->setColorAt(0, start);
            if (centerColor.isValid())
                linear->setColorAt(0.5, centerColor);
            linear->setColorAt(1, end);
            fill = linear;
        }
        brush = QBrush(*fill);
        delete fill;
    } else if (solid && solid->attr(QStringLiteral("color"))) {
        brush = QBrush(color(*solid->attr(QStringLiteral("color")), 0));
    }
    const XmlNode *stroke = shape.child(QStringLiteral("stroke"));
    if (stroke && stroke->attr(QStringLiteral("color")) && stroke->attr(QStringLiteral("width"))) {
        pen.setColor(color(*stroke->attr(QStringLiteral("color")), 0));
        pen.setWidthF(number(*stroke->attr(QStringLiteral("width")), 0) * size / kAdaptiveCanvasDp);
    }
    painter.setBrush(brush);
    painter.setPen(pen);
    if (kind == QLatin1String("oval")) {
        painter.drawEllipse(rect);
    } else if (kind == QLatin1String("line")) {
        painter.drawLine(QPointF(0, size / 2), QPointF(size, size / 2));
    } else if (kind == QLatin1String("ring")) {
        painter.drawEllipse(rect.adjusted(size / 8, size / 8, -size / 8, -size / 8));
    } else {
        const XmlNode *corners = shape.child(QStringLiteral("corners"));
        qreal radius = 0;
        if (corners)
            radius = attrNumber(this, *corners, QStringLiteral("radius"), 0) * size / kAdaptiveCanvasDp;
        painter.drawRoundedRect(rect, radius, radius);
    }
    painter.end();
    return image;
}

QImage DrawableRenderer::render(const Drawable &drawable, int size) const
{
    QImage canvas(size, size, QImage::Format_ARGB32_Premultiplied);
    canvas.fill(Qt::transparent);
    switch (drawable.kind) {
    case Drawable::Raster: {
        const QImage image = loadRaster(drawable.rasterEntry);
        // A null result tells the caller to fall back to another candidate.
        return image.isNull() ? QImage() : scaledCover(image, size, size);
    }
    case Drawable::Vector: {
        const QImage image = renderVector(drawable.node, size);
        return image.isNull() ? canvas : image;
    }
    case Drawable::Shape: {
        const QImage image = renderShape(drawable.node, size);
        return image.isNull() ? canvas : image;
    }
    case Drawable::Color: {
        if (drawable.color.isValid())
            canvas.fill(drawable.color);
        return canvas;
    }
    case Drawable::Layer: {
        QPainter painter(&canvas);
        for (const Drawable &child : drawable.children) {
            if (child.isNull())
                continue;
            painter.drawImage(0, 0, render(child, size));
        }
        painter.end();
        return canvas;
    }
    case Drawable::Inset: {
        if (drawable.children.isEmpty() || drawable.children.first().isNull())
            return canvas;
        const qreal left = drawable.insetFractions[0] * size;
        const qreal top = drawable.insetFractions[1] * size;
        const qreal right = drawable.insetFractions[2] * size;
        const qreal bottom = drawable.insetFractions[3] * size;
        const int innerW = qMax(1, qRound(size - left - right));
        const int innerH = qMax(1, qRound(size - top - bottom));
        const int inner = qMin(innerW, innerH);
        const QImage image = render(drawable.children.first(), inner);
        QPainter painter(&canvas);
        painter.drawImage(qRound(left + (innerW - inner) / 2.0), qRound(top + (innerH - inner) / 2.0), image);
        painter.end();
        return canvas;
    }
    case Drawable::Bitmap: {
        if (drawable.children.isEmpty() || drawable.children.first().isNull())
            return canvas;
        return render(drawable.children.first(), size);
    }
    case Drawable::Unknown:
    default:
        return canvas;
    }
}

} // namespace Apk
