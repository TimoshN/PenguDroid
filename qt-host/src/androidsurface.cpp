/*
 * AndroidSurface implementation.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "androidsurface.h"

#include <sys/mman.h>
#include <unistd.h>

#include <QDateTime>
#include <QKeyEvent>
#include <QMouseEvent>
#include <QPainter>
#include <QPolygonF>
#include <QSGGeometry>
#include <QSGGeometryNode>
#include <QSGOpaqueTextureMaterial>
#include <QSGTexture>
#include <QTimer>
#include <QTouchEvent>
#include <QQuickWindow>
#include <QGuiApplication>
#include <QInputMethod>
#include <QInputMethodEvent>
#include <QFocusEvent>

#include <QtGui/qopenglfunctions.h>

namespace {

const int kVertexCount = 4;
const int kMaxImports = 3;

/** The mouse is one synthetic touch slot. */
const int kMouseSlot = 0;

QList<qint32> frameKey(const GuestFrame &frame)
{
    QList<qint32> key;
    key.reserve(6 + frame.ints.size());
    key << qint32(frame.allocId) << qint32(frame.width) << qint32(frame.height)
        << qint32(frame.stride) << qint32(frame.format) << qint32(frame.usage);
    key << frame.ints;
    return key;
}

} // namespace

AndroidSurfaceItem::AndroidSurfaceItem(QQuickItem *parent)
    : QQuickItem(parent)
{
    setFlag(ItemHasContents, true);
    // Qt 5.6 delivers touch events to items that accept mouse buttons (the
    // MouseArea delivery path); there is no setAcceptTouchEvents yet.
    setAcceptedMouseButtons(Qt::AllButtons);
    // Required for QInputMethod to deliver QInputMethodEvent to this item.
    setFlag(ItemAcceptsInputMethod, true);
    setFocus(true);
}

AndroidSurfaceItem::~AndroidSurfaceItem()
{
    // GL objects are released with the scene graph through invalidateItems;
    // the imports' gralloc references live for the process lifetime by
    // design (Mali may still sample them).
    if (m_selfTestTimer)
        m_gralloc.releaseSelfTestBuffer();
}

void AndroidSurfaceItem::setLink(HostLink *link)
{
    m_link = link;
    // A loading STATUS may have assigned the surface before the link was
    // wired. Send the real item geometry now; applyFrame will not repeat it
    // when that same surface's first frame arrives.
    sendGeometryNow();
}

void AndroidSurfaceItem::setFlipY(bool flip)
{
    if (m_flipY == flip)
        return;
    m_flipY = flip;
    emit flipYChanged();
    update();
}

void AndroidSurfaceItem::applyFrame(const GuestFrame &frame)
{
    if (m_surface != frame.surface) {
        m_surface = frame.surface;
        sendGeometryNow();
    }
    if (m_pendingValid) {
        for (int fd : m_pending.fds)
            ::close(fd);
    }
    m_pending = frame;
    m_pendingValid = true;
    if (!m_hasFrame) {
        m_hasFrame = true;
        emit hasFrameChanged();
    }
    if (!m_status.isEmpty()) {
        m_status = QString();
        emit statusChanged();
    }
    update();
}

void AndroidSurfaceItem::applyStatus(quint32 surface, bool isError, const QString &text)
{
    Q_UNUSED(isError)
    if (surface != 0 && m_surface == 0) {
        m_surface = surface;
        sendGeometryNow();
    }
    if (m_status == text)
        return;
    m_status = text;
    emit statusChanged();
}

void AndroidSurfaceItem::forgetSurface(quint32 surface)
{
    if (m_surface != 0 && m_surface != surface)
        return;
    m_hasFrame = false;
    emit hasFrameChanged();
    m_surface = 0;
    update();
}

void AndroidSurfaceItem::requestClose()
{
    if (m_link && m_surface != 0)
        m_link->sendCloseRequest(m_surface);
}

void AndroidSurfaceItem::sendWindowVisibility(bool visible)
{
    if (m_link && m_surface != 0)
        m_link->sendVisibility(m_surface, visible);
}

void AndroidSurfaceItem::requestFilePick(const QString &mime)
{
    qWarning("guest requested a file pick (mime=%s)", qPrintable(mime));
    emit filePickRequested(mime);
}

// ---------------------------------------------------------------------------
// Keyboard: the daemon asks; this item is the input-method target.
// ---------------------------------------------------------------------------

void AndroidSurfaceItem::setKeyboardVisible(bool visible)
{
    if (m_keyboardVisible == visible)
        return;
    m_keyboardVisible = visible;
    emit keyboardVisibleChanged();

    // The guest's editor is what the keyboard types into, so this item must
    // hold the Qt input focus for the platform input method to deliver to it.
    if (visible) {
        setFocus(true);
        forceActiveFocus();
    }
    if (QInputMethod *method = QGuiApplication::inputMethod()) {
        if (visible)
            method->show();
        else
            method->hide();
        method->update(Qt::ImEnabled | Qt::ImHints | Qt::ImCursorRectangle);
    }
}

void AndroidSurfaceItem::focusInEvent(QFocusEvent *event)
{
    QQuickItem::focusInEvent(event);
    if (QInputMethod *method = QGuiApplication::inputMethod())
        method->update(Qt::ImEnabled | Qt::ImHints | Qt::ImCursorRectangle);
}

void AndroidSurfaceItem::focusOutEvent(QFocusEvent *event)
{
    QQuickItem::focusOutEvent(event);
    // Losing the Qt focus means the keyboard has nowhere to type; tell the
    // daemon so the guest's composing state is reset too.
    if (m_keyboardVisible && m_link && m_surface != 0) {
        m_keyboardVisible = false;
        emit keyboardVisibleChanged();
        m_link->sendText(m_surface, Protocol::TextFinish, QString());
    }
    if (QInputMethod *method = QGuiApplication::inputMethod())
        method->hide();
}

void AndroidSurfaceItem::inputMethodEvent(QInputMethodEvent *event)
{
    if (!m_link || m_surface == 0) {
        event->accept();
        return;
    }
    // Commit first: the preedit that follows replaces the composition.
    if (!event->commitString().isEmpty())
        m_link->sendText(m_surface, Protocol::TextCommit, event->commitString());
    if (!event->preeditString().isEmpty())
        m_link->sendText(m_surface, Protocol::TextPreedit, event->preeditString());
    else if (event->preeditString().isNull() && event->commitString().isEmpty())
        m_link->sendText(m_surface, Protocol::TextFinish, QString());
    event->accept();
}

QVariant AndroidSurfaceItem::inputMethodQuery(Qt::InputMethodQuery query) const
{
    switch (query) {
    case Qt::ImEnabled:
        return true;
    case Qt::ImHints:
        // No predictive text on behalf of the host: the guest's editor
        // decides what is acceptable, and its inputType is not mirrored here.
        return int(Qt::ImhNoPredictiveText | Qt::ImhNoAutoUppercase);
    case Qt::ImCursorRectangle:
        // The caret lives in the guest; keep it at the item's bottom so the
        // keyboard does not try to scroll a host-side editor into view.
        return QRectF(0, height() - 1, 1, 1);
    case Qt::ImCurrentSelection:
        return QString();
    case Qt::ImSurroundingText:
        return QString();
    case Qt::ImMaximumTextLength:
        return 0;
    default:
        return QVariant();
    }
}

void AndroidSurfaceItem::sendKey(int qtKey, const QString &text)
{
    if (m_link && m_surface != 0)
        m_link->sendKey(m_surface, qtKey, text);
}

void AndroidSurfaceItem::sendFilePicked(const QString &path)
{
    qWarning("file pick result: %s",
             path.isEmpty() ? "cancelled" : qPrintable(path));
    if (m_link && m_surface != 0)
        m_link->sendFilePicked(m_surface, path);
}

void AndroidSurfaceItem::geometryChanged(const QRectF &newGeometry, const QRectF &oldGeometry)
{
    QQuickItem::geometryChanged(newGeometry, oldGeometry);
    if (newGeometry.width() > 0 && newGeometry.height() > 0)
        sendGeometryNow();
    update();
}

void AndroidSurfaceItem::sendGeometryNow()
{
    if (m_link && m_surface != 0 && width() > 0 && height() > 0) {
        qWarning("surface %u geometry item=%dx%d",
                 m_surface, int(width()), int(height()));
        m_link->sendGeometry(m_surface, quint32(width()), quint32(height()));
    }
}

void AndroidSurfaceItem::pushTouch(int phase, int slot, const QPointF &position)
{
    if (!m_link || m_surface == 0)
        return;
    const QPointF scene = mapToScene(position);
    if (phase != Protocol::TouchMotion) {
        qWarning("touch %s slot=%d local=(%.1f,%.1f) scene=(%.1f,%.1f) "
                 "item=(%.1f,%.1f %.1fx%.1f) window=%dx%d",
                 Protocol::touchPhaseName(phase), slot,
                 position.x(), position.y(), scene.x(), scene.y(),
                 x(), y(), width(), height(),
                 window() ? int(window()->width()) : 0,
                 window() ? int(window()->height()) : 0);
    }
    // The daemon scales from the item's displayed dimensions to the guest
    // buffer. Scene coordinates also contain the 132 px status-bar offset
    // and therefore cannot be used with that transform.
    m_link->sendTouch(m_surface, phase, quint32(slot),
                      float(position.x()), float(position.y()));
}

void AndroidSurfaceItem::touchEvent(QTouchEvent *event)
{
    event->accept();
    const QList<QTouchEvent::TouchPoint> points = event->touchPoints();
    for (const QTouchEvent::TouchPoint &point : points) {
        switch (point.state()) {
        case Qt::TouchPointPressed:
            pushTouch(Protocol::TouchDown, point.id(), point.pos());
            break;
        case Qt::TouchPointMoved:
            pushTouch(Protocol::TouchMotion, point.id(), point.pos());
            break;
        case Qt::TouchPointReleased:
            pushTouch(Protocol::TouchUp, point.id(), point.pos());
            break;
        default:
            break;
        }
    }
}

void AndroidSurfaceItem::mousePressEvent(QMouseEvent *event)
{
    event->accept();
    pushTouch(Protocol::TouchDown, kMouseSlot, event->localPos());
}

void AndroidSurfaceItem::mouseMoveEvent(QMouseEvent *event)
{
    event->accept();
    pushTouch(Protocol::TouchMotion, kMouseSlot, event->localPos());
}

void AndroidSurfaceItem::mouseReleaseEvent(QMouseEvent *event)
{
    event->accept();
    pushTouch(Protocol::TouchUp, kMouseSlot, event->localPos());
}

void AndroidSurfaceItem::pushKey(QKeyEvent *event, bool pressed)
{
    if (!m_link || m_surface == 0)
        return;
    const quint32 keycode = QtKeymap::linuxKeycode(event->key());
    if (keycode == 0)
        return;
    m_link->sendKey(m_surface, keycode, pressed);
}

void AndroidSurfaceItem::keyPressEvent(QKeyEvent *event)
{
    event->accept();
    pushKey(event, true);
}

void AndroidSurfaceItem::keyReleaseEvent(QKeyEvent *event)
{
    event->accept();
    pushKey(event, false);
}

QSGNode *AndroidSurfaceItem::updatePaintNode(QSGNode *old, UpdatePaintNodeData *)
{
    if (m_pendingValid) {
        importPending();
        m_pendingValid = false;
    }

    if (!m_texture) {
        delete old;
        return nullptr;
    }

    QSGGeometryNode *node = static_cast<QSGGeometryNode *>(old);
    QSGOpaqueTextureMaterial *material = nullptr;
    if (node) {
        material = static_cast<QSGOpaqueTextureMaterial *>(node->material());
    } else {
        node = new QSGGeometryNode;
        material = new QSGOpaqueTextureMaterial;
        material->setFiltering(QSGTexture::Linear);
        node->setMaterial(material);
        node->setFlag(QSGNode::OwnsMaterial);
        node->setGeometry(new QSGGeometry(QSGGeometry::defaultAttributes_TexturedPoint2D(),
                                          kVertexCount));
        node->setFlag(QSGNode::OwnsGeometry);
        node->geometry()->setDrawingMode(GL_TRIANGLE_STRIP);
    }

    material->setTexture(m_texture);
    QSGGeometry *geometry = node->geometry();
    geometry->allocate(kVertexCount);
    QSGGeometry::TexturedPoint2D *vertices = geometry->vertexDataAsTexturedPoint2D();

    const QRectF rect = boundingRect();
    const float x = float(rect.x());
    const float y = float(rect.y());
    const float w = float(rect.width());
    const float h = float(rect.height());

    // Gralloc/HWUI buffers follow the GL convention (row 0 at the bottom):
    // the daemon's device-verified quad maps texture (0,0) to the screen's
    // bottom-left. CPU snapshots are top-down (the wl_shm convention).
    const bool flip = m_textureIsCpu ? false : m_flipY;
    if (flip) {
        vertices[0].set(x, y, 0.0f, 1.0f);
        vertices[1].set(x + w, y, 1.0f, 1.0f);
        vertices[2].set(x, y + h, 0.0f, 0.0f);
        vertices[3].set(x + w, y + h, 1.0f, 0.0f);
    } else {
        vertices[0].set(x, y, 0.0f, 0.0f);
        vertices[1].set(x + w, y, 1.0f, 0.0f);
        vertices[2].set(x, y + h, 0.0f, 1.0f);
        vertices[3].set(x + w, y + h, 1.0f, 1.0f);
    }

    node->markDirty(QSGNode::DirtyMaterial | QSGNode::DirtyGeometry);
    return node;
}

void AndroidSurfaceItem::importPending()
{
    const GuestFrame frame = m_pending;
    m_pending = GuestFrame();

    if (frame.cpu) {
        QSGTexture *texture = importCpu(frame);
        if (texture) {
            if (m_texture)
                delete m_texture;
            m_texture = texture;
            m_textureGlId = 0;
            m_textureSize = frame.size();
            m_textureIsCpu = true;
        } else {
            qWarning("AndroidSurface: CPU frame import failed");
        }
        for (int fd : frame.fds)
            ::close(fd);
        return;
    }

    unsigned texture = importGralloc(frame);
    for (int fd : frame.fds)
        ::close(fd);
    if (!texture) {
        qWarning("AndroidSurface: gralloc import failed: %s",
                 qPrintable(m_gralloc.lastError()));
        return;
    }

    if (m_texture && m_textureIsCpu) {
        delete m_texture;
        m_texture = nullptr;
        m_textureGlId = 0;
    }
    if (m_textureGlId != texture) {
        if (m_texture)
            delete m_texture;
        m_texture = window()->createTextureFromId(texture, frame.size());
        m_textureGlId = texture;
        m_textureSize = frame.size();
        m_textureIsCpu = false;
    }
}

unsigned AndroidSurfaceItem::importGralloc(const GuestFrame &frame)
{
    const QList<qint32> key = frameKey(frame);
    for (int i = 0; i < m_imports.size(); ++i) {
        if (m_imports.at(i).key == key) {
            // Move to the back (most recently used).
            m_imports.append(m_imports.takeAt(i));
            return m_imports.last().texture;
        }
    }

    unsigned reuse = 0;
    if (m_imports.size() >= kMaxImports) {
        // Rebind the least recently used texture name to the new image and
        // drop only its old gralloc reference: Mali on Dialog-S crashes in
        // glDeleteTextures during normal root replacement.
        const Import lru = m_imports.takeFirst();
        reuse = lru.texture;
        m_gralloc.releaseImport(lru.grallocHandle);
    }

    void *grallocHandle = nullptr;
    const unsigned texture = m_gralloc.importTexture(frame, reuse, &grallocHandle);
    if (!texture)
        return 0;

    Import entry;
    entry.texture = texture;
    entry.grallocHandle = grallocHandle;
    entry.key = key;
    m_imports.append(entry);
    return texture;
}

QSGTexture *AndroidSurfaceItem::importCpu(const GuestFrame &frame)
{
    if (frame.fds.isEmpty() || frame.width == 0 || frame.height == 0)
        return nullptr;
    const int fd = frame.fds.first();
    const size_t length = size_t(frame.stride) * size_t(frame.height);
    void *mapping = mmap(nullptr, length, PROT_READ, MAP_SHARED, fd, 0);
    if (mapping == MAP_FAILED)
        return nullptr;

    const uchar *data = reinterpret_cast<const uchar *>(mapping);
    // The daemon's snapshot() emits little-endian XRGB8888 (B, G, R, unused):
    // QImage::Format_RGB32 is the same in-memory layout.
    const QImage image(data, int(frame.width), int(frame.height),
                       int(frame.stride), QImage::Format_RGB32);
    QSGTexture *texture = window()->createTextureFromImage(image);
    munmap(mapping, length);
    return texture;
}

void AndroidSurfaceItem::startSelfTest()
{
    if (!m_gralloc.isValid()) {
        emit selfTestMessage(QString::fromLatin1("gralloc unavailable: %1")
                                 .arg(m_gralloc.lastError()));
        return;
    }
    if (!m_gralloc.allocateSelfTestBuffer(m_selfTestWidth, m_selfTestHeight)) {
        emit selfTestMessage(QString::fromLatin1("self-test allocation failed: %1")
                                 .arg(m_gralloc.lastError()));
        return;
    }
    emit selfTestMessage(QString::fromLatin1("self-test: gralloc buffer ready"));
    m_selfTestTimer = new QTimer(this);
    m_selfTestTimer->setInterval(16);
    connect(m_selfTestTimer, &QTimer::timeout,
            this, &AndroidSurfaceItem::produceSelfTestFrame);
    m_selfTestTimer->start();
    produceSelfTestFrame();
}

void AndroidSurfaceItem::produceSelfTestFrame()
{
    void *mapping = nullptr;
    quint32 stride = 0;
    if (!m_gralloc.lockSelfTestBuffer(&mapping, &stride)) {
        emit selfTestMessage(QString::fromLatin1("self-test lock failed: %1")
                                 .arg(m_gralloc.lastError()));
        m_selfTestTimer->stop();
        return;
    }

    // Paint the pattern top-down into a temporary image, then write it into
    // the buffer in reversed row order: the gralloc/EGL-image orientation is
    // the GL convention (row 0 at the bottom), exactly like a guest HWUI
    // frame, and the node displays it flipped accordingly.
    QImage paint(int(m_selfTestWidth), int(m_selfTestHeight),
                 QImage::Format_ARGB32 /* BGRA in memory */);
    {
        QPainter painter(&paint);
        const int w = paint.width();
        const int h = paint.height();
        QLinearGradient gradient(0, 0, w, h);
        gradient.setColorAt(0.0, QColor(20, 40, 80));
        gradient.setColorAt(1.0, QColor(80, 20, 40));
        painter.fillRect(0, 0, w, h, gradient);
        painter.setPen(QColor(255, 255, 255));
        QFont font = painter.font();
        font.setPixelSize(qMax(20, w / 12));
        painter.setFont(font);
        painter.drawText(paint.rect().adjusted(0, 30, 0, 0),
                         Qt::AlignHCenter | Qt::AlignTop,
                         QStringLiteral("PENGUDROID QT HOST"));
        painter.drawText(paint.rect().adjusted(0, 0, 0, -30),
                         Qt::AlignHCenter | Qt::AlignBottom,
                         QStringLiteral("SELF-TEST PATTERN"));
        const int bar = (m_selfTestTick * 7) % (w + 200);
        painter.fillRect(bar - 100, h / 3, 200, 12, QColor(255, 255, 255));
        painter.fillRect(0, 0, 40, 40, QColor(255, 0, 0));   // top-left marker
        painter.fillRect(w - 40, h - 40, 40, 40, QColor(0, 0, 255)); // bottom-right
        painter.end();
    }
    ++m_selfTestTick;

    const int strideBytes = int(stride) * 4;
    for (int row = 0; row < paint.height(); ++row) {
        memcpy(reinterpret_cast<uchar *>(mapping) + size_t(strideBytes) * size_t(row),
               paint.constScanLine(paint.height() - 1 - row),
               size_t(paint.bytesPerLine()));
    }
    m_gralloc.unlockSelfTestBuffer();

    GuestFrame frame;
    frame.surface = 1;
    frame.width = m_selfTestWidth;
    frame.height = m_selfTestHeight;
    frame.stride = stride;
    frame.format = 5; // HAL_PIXEL_FORMAT_BGRA_8888
    frame.usage = 0x303;
    frame.allocId = 1;
    frame.cpu = false;
    m_gralloc.selfTestHandle(&frame.fds, &frame.ints);
    applyFrame(frame);
}

namespace QtKeymap {

quint32 linuxKeycode(int qtKey)
{
    // Letters and digits: Qt uses ASCII; Linux uses KEY_* codes.
    if (qtKey >= Qt::Key_A && qtKey <= Qt::Key_Z) {
        static const quint8 letters[26] = {
            30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50,
            49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44
        };
        return letters[qtKey - Qt::Key_A];
    }
    if (qtKey >= Qt::Key_0 && qtKey <= Qt::Key_9) {
        static const quint8 digits[10] = { 11, 2, 3, 4, 5, 6, 7, 8, 9, 10 };
        return digits[qtKey - Qt::Key_0];
    }
    switch (qtKey) {
    case Qt::Key_Return:
    case Qt::Key_Enter: return 28;
    case Qt::Key_Escape: return 1;
    case Qt::Key_Backspace: return 14;
    case Qt::Key_Tab: return 15;
    case Qt::Key_Space: return 57;
    case Qt::Key_Minus: return 12;
    case Qt::Key_Equal: return 13;
    case Qt::Key_BracketLeft: return 26;
    case Qt::Key_BracketRight: return 27;
    case Qt::Key_Semicolon: return 39;
    case Qt::Key_Apostrophe: return 40;
    case Qt::Key_Comma: return 51;
    case Qt::Key_Period: return 52;
    case Qt::Key_Slash: return 53;
    case Qt::Key_Backslash: return 43;
    case Qt::Key_Up: return 103;
    case Qt::Key_Down: return 108;
    case Qt::Key_Left: return 105;
    case Qt::Key_Right: return 106;
    case Qt::Key_Home: return 102;
    case Qt::Key_End: return 107;
    case Qt::Key_PageUp: return 104;
    case Qt::Key_PageDown: return 109;
    case Qt::Key_Delete: return 111;
    case Qt::Key_Insert: return 110;
    case Qt::Key_Shift: return 42;
    case Qt::Key_Control: return 29;
    case Qt::Key_Alt: return 56;
    case Qt::Key_Back: return 158;  // KEY_BACK: Android's Back button
    case Qt::Key_Menu: return 139;  // KEY_MENU
    case Qt::Key_VolumeDown: return 114;
    case Qt::Key_VolumeUp: return 115;
    case Qt::Key_PowerOff: return 116;
    default: return 0;
    }
}

} // namespace QtKeymap
