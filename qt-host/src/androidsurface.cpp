/*
 * AndroidSurface implementation.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "androidsurface.h"
#include "dmabuf.h"

#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#include <QClipboard>
#include <QDateTime>
#include <QMimeData>
#include <QOpenGLContext>
#include <algorithm>
#include <tuple>
#include <QKeyEvent>
#include <QMouseEvent>
#include <QPainter>
#include <QPolygonF>
#include <QSGGeometry>
#include <QSGGeometryNode>
#include <QSGOpaqueTextureMaterial>
#include <QSGTexture>
#include <QSGTextureMaterial>
#include <QTimer>
#include <QStyleHints>
#include <QTouchEvent>
#include <QQuickWindow>
#include <QGuiApplication>
#include <QInputMethod>
#include <QInputMethodEvent>
#include <QFocusEvent>

#include <QtGui/qopenglfunctions.h>

namespace {

const int kVertexCount = 4;
// Root, two SurfaceViews and a popup can each have three buffers in flight.
const int kMaxImports = 12;

/** The mouse is one synthetic touch slot. */
const int kMouseSlot = 0;

// Use the same clock as the guest's PENGUDROID_TRACE_INPUT_TIMING.
qint64 profileNs()
{
    timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return qint64(ts.tv_sec) * 1000000000 + ts.tv_nsec;
}

// Reuse the scene graph and its geometry across frames. Draw order fixes
// the material type: the first node is opaque, overlays are blended.
class LayerNode : public QSGGeometryNode
{
public:
    explicit LayerNode(bool opaque)
    {
        setMaterial(opaque ? new QSGOpaqueTextureMaterial : new QSGTextureMaterial);
        setFlag(QSGNode::OwnsMaterial);
        textureMaterial()->setFiltering(QSGTexture::Linear);
        setGeometry(new QSGGeometry(QSGGeometry::defaultAttributes_TexturedPoint2D(),
                                    kVertexCount));
        setFlag(QSGNode::OwnsGeometry);
        geometry()->setDrawingMode(GL_TRIANGLE_STRIP);
    }

    void setFrame(QSGTexture *texture, const QRectF &rect, bool flip)
    {
        // The imported wrapper can be replaced at the same address.
        textureMaterial()->setTexture(texture);
        markDirty(QSGNode::DirtyMaterial);
        if (m_rect == rect && m_flip == flip)
            return;
        m_rect = rect;
        m_flip = flip;
        QSGGeometry::updateTexturedRectGeometry(
            geometry(), rect, QRectF(0, flip ? 1 : 0, 1, flip ? -1 : 1));
        markDirty(QSGNode::DirtyGeometry);
    }

private:
    QSGOpaqueTextureMaterial *textureMaterial() const
    {
        return static_cast<QSGOpaqueTextureMaterial *>(material());
    }

    QRectF m_rect;
    bool m_flip = false;
};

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
    if (QInputMethod *method = QGuiApplication::inputMethod()) {
        connect(method, &QInputMethod::visibleChanged, this, [this, method]() {
            // Maliit can close itself (e.g. swipe down) without moving focus.
            if (!method->isVisible())
                inputPanelDismissed();
        });
    }
    connect(this, &QQuickItem::windowChanged, this, [this](QQuickWindow *window) {
        disconnect(m_dmabufInvalidation);
        if (window) {
            m_dmabufInvalidation = connect(window, &QQuickWindow::sceneGraphInvalidated,
                    this, &AndroidSurfaceItem::invalidateDmabufTextures, Qt::DirectConnection);
        }
    });
    setFocus(true);
}

AndroidSurfaceItem::~AndroidSurfaceItem()
{
    // GL objects are released with the scene graph through invalidateItems;
    // the imports' gralloc references live for the process lifetime by
    // design (Mali may still sample them).
    for (Layer &layer : m_layers)
        discardPending(layer);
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

void AndroidSurfaceItem::startStartupTiming()
{
    if (!window() || m_startupSwapConnection)
        return;
    m_startupSwapConnection = connect(window(), &QQuickWindow::frameSwapped, this, [this]() {
        if (!m_startupImportNs)
            return;
        qInfo("startup qt: first guest root swap mono_us=%lld since_import_us=%lld",
              static_cast<long long>(profileNs() / 1000),
              static_cast<long long>((profileNs() - m_startupImportNs) / 1000));
        m_startupSwapLogged = true;
        disconnect(m_startupSwapConnection);
    }, Qt::DirectConnection);
}

void AndroidSurfaceItem::startFrameProfile()
{
    if (!window() || m_profileFrames)
        return;
    m_profileFrames = true;
    connect(this, &AndroidSurfaceItem::frameProfileReport, this,
            [](int received, int replaced, const QByteArray &samples) {
        qInfo("guest-frame-profile received=%d replaced=%d samples_us=queue/import/swap/mono %s",
              received, replaced, samples.constData());
    }, Qt::QueuedConnection);
    connect(window(), &QQuickWindow::frameSwapped, this, [this]() {
        if (!m_frameImportNs)
            return;
        const qint64 swapped = profileNs();
        m_profileSamples += QByteArray::number((m_frameImportNs - m_frameArrivalNs) / 1000 - m_frameImportUs);
        m_profileSamples += '/';
        m_profileSamples += QByteArray::number(m_frameImportUs);
        m_profileSamples += '/';
        m_profileSamples += QByteArray::number((swapped - m_frameImportNs) / 1000);
        m_profileSamples += '/';
        m_profileSamples += QByteArray::number(swapped / 1000);
        m_profileSamples += ' ';
        m_frameImportNs = 0;
        if (++m_profileCount == 60) {
            emit frameProfileReport(m_renderReceived, m_renderReplaced, m_profileSamples);
            m_profileSamples.clear();
            m_profileCount = m_renderReceived = m_renderReplaced = 0;
        }
    }, Qt::DirectConnection);
}

void AndroidSurfaceItem::applyFrame(const GuestFrame &frame)
{
    Layer &layer = m_layers[frame.surface];
    if (!m_layerOrder.contains(frame.surface)) {
        // A map can submit its first buffer *after* the transparent UI.
        // Android's negative media layers precede the activity, positive
        // SurfaceViews follow it, and independent popup windows come last.
        // Equal sub-layers use SurfaceControl creation order, not swap order.
        const auto key = [](const Layer &l) {
            return std::make_tuple(l.parent != 0 && !l.control, l.subLayer, l.control);
        };
        auto pos = m_layerOrder.begin();
        while (pos != m_layerOrder.end() && key(m_layers.constFind(*pos).value()) <= key(layer))
            ++pos;
        m_layerOrder.insert(pos, frame.surface);
        // Android popup subsurfaces are input-transparent and have no input
        // subscriber. The activity receives display coordinates and Android
        // dispatches them to the appropriate ViewRootImpl.
        if (layer.parent == 0) {
            if (m_surface != frame.surface)
                dismissTextMenu();
            m_surface = frame.surface;
            sendGeometryNow();
            sendWindowVisibility(isVisible());
        }
    }
    if (frame.surface == m_textMenuToolbar)
        dismissTextMenu(); // A late Android toolbar takes precedence.
    if (m_profileFrames && frame.surface == m_surface) {
        layer.pendingNs = profileNs();
        ++m_profileReceived;
        if (layer.pendingValid)
            ++m_profileReplaced;
    }
    discardPending(layer);
    layer.pending = frame;
    layer.pendingValid = true;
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

void AndroidSurfaceItem::setSurfaceOrder(quint32 surface, qint32 subLayer, quint32 control)
{
    // Sent after layout and before the first frame on the same connection.
    Layer &layer = m_layers[surface];
    layer.subLayer = subLayer;
    layer.control = control;
}

void AndroidSurfaceItem::setSurfaceLayout(quint32 surface, quint32 parent,
                                          qint32 x, qint32 y, quint32 width, quint32 height)
{
    Layer &layer = m_layers[surface];
    layer.parent = parent;
    layer.rect = QRect(int(x), int(y), int(width), int(height));
    update();
}

void AndroidSurfaceItem::applyStatus(quint32 surface, bool isError, const QString &text)
{
    Q_UNUSED(isError)
    if (surface != 0 && m_surface == 0) {
        m_surface = surface;
        sendGeometryNow();
        sendWindowVisibility(isVisible());
    }
    if (m_status == text)
        return;
    m_status = text;
    emit statusChanged();
}

void AndroidSurfaceItem::forgetSurface(quint32 surface)
{
    if (!m_layers.contains(surface) && m_surface != surface)
        return;
    m_layerOrder.removeAll(surface);
    auto closed = m_layers.find(surface);
    if (closed != m_layers.end())
        discardPending(*closed);
    // The QSGTexture belongs to the render thread; freed at the next sync.
    m_pendingClose.append(surface);
    if (m_surface == surface) {
        dismissTextMenu();
        m_surface = 0;
        for (int i = m_layerOrder.size() - 1; i >= 0; --i) {
            const quint32 id = m_layerOrder.at(i);
            if (m_layers.value(id).parent == 0) {
                m_surface = id;
                sendGeometryNow();
                break;
            }
        }
    }
    if (m_layerOrder.isEmpty() && m_hasFrame) {
        m_hasFrame = false;
        emit hasFrameChanged();
    }
    update();
}

void AndroidSurfaceItem::requestClose()
{
    if (m_link && m_surface != 0)
        m_link->sendCloseRequest(m_surface);
}

void AndroidSurfaceItem::sendWindowVisibility(bool visible)
{
    visible = visible && QGuiApplication::applicationState() == Qt::ApplicationActive;
    if (!visible)
        dismissTextMenu();
    if (m_link && m_surface != 0)
        m_link->sendVisibility(m_surface, visible);
}

void AndroidSurfaceItem::requestFilePick(quint32 surface, const QString &action, const QString &mime)
{
    dismissTextMenu();
    m_pickerSurface = surface;
    qInfo("guest requested a file pick (action=%s mime=%s)", qPrintable(action), qPrintable(mime));
    emit filePickRequested(action, mime);
}

// ---------------------------------------------------------------------------
// Keyboard: the daemon asks; this item is the input-method target.
// ---------------------------------------------------------------------------

void AndroidSurfaceItem::setKeyboardVisible(bool visible)
{
    if (m_keyboardVisible != visible) {
        m_keyboardVisible = visible;
        emit keyboardVisibleChanged();
    }

    // The guest's editor is what the keyboard types into, so this item must
    // hold the Qt input focus for the platform input method to deliver to it.
    if (visible) {
        setFocus(true);
        forceActiveFocus();
    }
    if (QInputMethod *method = QGuiApplication::inputMethod()) {
        method->update(Qt::ImEnabled | Qt::ImHints | Qt::ImCursorRectangle);
        if (visible)
            method->show();
        else
            method->hide();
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
    inputPanelDismissed();
    if (QInputMethod *method = QGuiApplication::inputMethod())
        method->hide();
}

void AndroidSurfaceItem::inputPanelDismissed()
{
    // setKeyboardVisible(false) clears this first for guest-requested hides.
    if (!m_keyboardVisible)
        return;
    m_keyboardVisible = false;
    emit keyboardVisibleChanged();
    if (m_link && m_surface != 0)
        m_link->sendText(m_surface, Protocol::TextFinish, QString());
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
    // An empty event can simply reset Qt's preedit. Panel visibility is
    // reported separately by visibleChanged, not inferred from text.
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

void AndroidSurfaceItem::sendBackKey()
{
    if (m_textMenuActions || m_textMenuPending) {
        dismissTextMenu();
        return;
    }
    if (!m_link || m_surface == 0)
        return;
    // Linux KEY_BACK, which the daemon maps to Android KEYCODE_BACK. Sent as a
    // full press/release so it works without a matching key-up from the host.
    m_link->sendKey(m_surface, 158, true);
    m_link->sendKey(m_surface, 158, false);
}

void AndroidSurfaceItem::sendKey(int qtKey, const QString &text)
{
    if (m_link && m_surface != 0)
        m_link->sendKey(m_surface, qtKey, text);
}

void AndroidSurfaceItem::sendFilePicked(const QString &path)
{
    qInfo("file pick result: %s", path.isEmpty() ? "cancelled" : "selected");
    if (m_link && m_pickerSurface != 0)
        m_link->sendFilePicked(m_pickerSurface, path);
    m_pickerSurface = 0;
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
    trackTextMenuPress(phase, slot, position);
    const bool boundary = phase != Protocol::TouchMotion;
    const qint64 touchUs = boundary && m_profileFrames ? profileNs() / 1000 : 0;
    // The daemon scales item-local positions to guest buffer coordinates.
    // Scene positions include the host chrome and are only for diagnostics.
    m_link->sendTouch(m_surface, phase, quint32(slot),
                      float(position.x()), float(position.y()));
    if (boundary) {
        const QPointF scene = mapToScene(position);
        qWarning("touch %s slot=%d local=(%.1f,%.1f) scene=(%.1f,%.1f) "
                 "item=(%.1f,%.1f %.1fx%.1f) window=%dx%d mono_us=%lld",
                 Protocol::touchPhaseName(phase), slot,
                 position.x(), position.y(), scene.x(), scene.y(),
                 x(), y(), width(), height(),
                 window() ? int(window()->width()) : 0,
                 window() ? int(window()->height()) : 0,
                 static_cast<long long>(touchUs));
    }
}

void AndroidSurfaceItem::dismissTextMenu()
{
    m_textPressTime.invalidate();
    m_textMenuPending = false;
    m_textMenuToolbar = 0;
    if (m_textMenuActions) {
        m_textMenuActions = 0;
        emit textMenuChanged();
    }
}

void AndroidSurfaceItem::trackTextMenuPress(int phase, int slot, const QPointF &position)
{
    if (phase == Protocol::TouchDown) {
        dismissTextMenu();
        if (m_hasFrame) {
            m_textPressStart = position;
            m_textPressSlot = slot;
            m_textPressSurface = m_surface;
            m_textPressTime.start();
        }
    } else if (phase == Protocol::TouchCancel) {
        dismissTextMenu();
    } else if (slot == m_textPressSlot && m_textPressTime.isValid()) {
        const QPointF delta = position - m_textPressStart;
        const int slop = QGuiApplication::styleHints()->startDragDistance();
        if (delta.manhattanLength() > slop || m_textPressSurface != m_surface) {
            m_textPressTime.invalidate();
        } else if (phase == Protocol::TouchUp) {
            const bool held = m_textPressTime.elapsed()
                >= QGuiApplication::styleHints()->mousePressAndHoldInterval();
            m_textPressTime.invalidate();
            if (held)
                scheduleTextMenuProbe(position);
        }
    }
}

void AndroidSurfaceItem::scheduleTextMenuProbe(const QPointF &position)
{
    const quint32 request = ++m_textMenuRequest;
    const quint32 surface = m_surface;
    m_textMenuPending = true;
    m_textMenuAnchor = position;
    // Leave the gesture in Android and give its ActionMode a chance to draw
    // before checking for a fallback. No guest input is intercepted here.
    QTimer::singleShot(180, this, [this, request, surface]() {
        if (!m_textMenuPending || request != m_textMenuRequest || surface != m_surface)
            return;
        if (!m_link || !m_link->sendTextMenuAction(surface, request, Protocol::MenuProbe))
            dismissTextMenu();
    });
    QTimer::singleShot(2000, this, [this, request]() {
        if (m_textMenuPending && request == m_textMenuRequest)
            dismissTextMenu();
    });
}

void AndroidSurfaceItem::applyTextMenuState(quint32 surface, quint32 request, int actions,
                                           quint32 toolbar)
{
    if (!m_textMenuPending || surface != m_surface || request != m_textMenuRequest)
        return;
    m_textMenuPending = false;
    if (toolbar && m_layerOrder.contains(toolbar)) {
        qInfo("text menu: using Android toolbar");
        return;
    }
    if (!isVisible() || QGuiApplication::applicationState() != Qt::ApplicationActive)
        return;
    const int paste = 1 << (Protocol::MenuPaste - 1);
    if (actions & paste) {
        const QMimeData *clip = QGuiApplication::clipboard()->mimeData();
        if (!clip || !clip->hasText())
            actions &= ~paste;
    }
    if (!actions)
        return;
    m_textMenuToolbar = toolbar;
    m_textMenuActions = actions;
    qInfo("text menu: showing Qt fallback (actions=%#x)", actions);
    emit textMenuChanged();
    QTimer::singleShot(15000, this, [this, request]() {
        if (m_textMenuActions && request == m_textMenuRequest)
            dismissTextMenu();
    });
}

void AndroidSurfaceItem::invokeTextMenuAction(int action)
{
    if (!m_link || action < Protocol::MenuCopy || action > Protocol::MenuSelectAll
        || !(m_textMenuActions & (1 << (action - 1))))
        return;
    const bool sent = m_link->sendTextMenuAction(m_surface, m_textMenuRequest, action);
    dismissTextMenu();
    if (sent && action == Protocol::MenuSelectAll)
        scheduleTextMenuProbe(m_textMenuAnchor);
}

void AndroidSurfaceItem::touchEvent(QTouchEvent *event)
{
    event->accept();
    if (event->type() == QEvent::TouchCancel) {
        pushTouch(Protocol::TouchCancel, 0, QPointF());
        return;
    }
    const QList<QTouchEvent::TouchPoint> points = event->touchPoints();
    if (points.size() != 1)
        m_textPressTime.invalidate();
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
    if (points.size() != 1)
        m_textPressTime.invalidate();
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
    // Textures of closed surfaces can only be destroyed with the render
    // thread's GL context current.
    for (quint32 id : m_pendingClose) {
        Layer layer = m_layers.take(id);
        delete layer.texture;
    }
    m_pendingClose.clear();

    if (m_profileFrames) {
        m_renderReceived += m_profileReceived;
        m_renderReplaced += m_profileReplaced;
        m_profileReceived = m_profileReplaced = 0;
    }
    for (auto it = m_layers.begin(); it != m_layers.end(); ++it) {
        if (it->pendingValid) {
            const bool measure = m_profileFrames && it.key() == m_surface && it->pendingNs != 0;
            const qint64 started = measure ? profileNs() : 0;
            const bool imported = importPending(*it);
            it->pendingValid = false;
            if (imported && it.key() == m_surface && !m_startupSwapLogged && !m_startupImportNs)
                m_startupImportNs = profileNs();
            if (measure && imported) {
                m_frameImportNs = profileNs();
                // Waiting for QSG sync and EGLImage import are timed separately.
                m_frameArrivalNs = it->pendingNs;
                m_frameImportUs = (m_frameImportNs - started) / 1000;
                it->pendingNs = 0;
            }
        }
    }

    // Composite bottom-to-top. The bottom window is opaque (fast path, and
    // it fills the screen anyway); every window above it is blended, so a
    // popup's translucent scrim shows the dimmed base window through it
    // instead of the black nothing that a single-surface item produced.
    // Both HWUI and Qt Quick textures are premultiplied-alpha, so the
    // default QSGTextureMaterial blending is exactly what the scrim needs.
    QSGNode *root = old ? old : new QSGNode;
    QSGNode *next = root->firstChild();
    const QRectF fullRect = boundingRect();

    for (quint32 id : m_layerOrder) {
        const auto layerIt = m_layers.constFind(id);
        if (layerIt == m_layers.constEnd())
            continue;
        const Layer &layer = layerIt.value();
        if (!layer.hasFrame || !layer.texture)
            continue;

        QRectF rect = fullRect;
        if (layer.parent != 0) {
            // A popup is placed at its own rectangle in guest display pixels
            // (it can extend past the edges). Scale it like the base window:
            // the base buffer covers the whole item.
            const auto base = m_layers.constFind(layer.parent);
            if (base == m_layers.constEnd() || !base->hasFrame)
                continue;
            const QSize display = base->textureSize;
            if (display.width() > 0 && display.height() > 0) {
                const qreal sx = fullRect.width() / display.width();
                const qreal sy = fullRect.height() / display.height();
                rect = QRectF(fullRect.x() + layer.rect.x() * sx,
                              fullRect.y() + layer.rect.y() * sy,
                              layer.rect.width() * sx,
                              layer.rect.height() * sy);
            }
        }
        LayerNode *node;
        if (next) {
            node = static_cast<LayerNode *>(next);
            next = next->nextSibling();
        } else {
            node = new LayerNode(root->firstChild() == nullptr);
            root->appendChildNode(node);
        }
        // CPU snapshots are top-down. DMA-BUF orientation is explicit.
        const bool flip = layer.isDmabuf ? !layer.dmabufTopDown : !layer.isCpu && m_flipY;
        node->setFrame(layer.texture, rect, flip);
    }
    while (next) {
        QSGNode *unused = next;
        next = next->nextSibling();
        root->removeChildNode(unused);
        delete unused;
    }

    if (!root->firstChild()) {
        delete root;
        return nullptr;
    }
    return root;
}

void AndroidSurfaceItem::discardPending(Layer &layer)
{
    if (!layer.pendingValid)
        return;
    for (int fd : layer.pending.fds)
        ::close(fd);
    if (layer.pending.dmabufId)
        emit dmabufResult(layer.pending.dmabufId, Protocol::DmabufDiscarded);
    layer.pending = GuestFrame();
    layer.pendingValid = false;
}

void AndroidSurfaceItem::invalidateDmabufTextures()
{
    for (Layer &layer : m_layers) {
        if (layer.isDmabuf) {
            delete layer.texture;
            layer.texture = nullptr;
            layer.hasFrame = false;
        }
    }
}

bool AndroidSurfaceItem::importPending(Layer &layer)
{
    const GuestFrame frame = layer.pending;
    layer.pending = GuestFrame();

    if (frame.dmabufId) {
        const unsigned id = importDmabufTexture(frame);
        for (int fd : frame.fds)
            ::close(fd);
        QSGTexture *texture = id ? window()->createTextureFromId(id, frame.size(),
                QQuickWindow::CreateTextureOptions(QQuickWindow::TextureOwnsGLTexture)
                    | QQuickWindow::TextureHasAlphaChannel) : nullptr;
        if (id && !texture)
            QOpenGLContext::currentContext()->functions()->glDeleteTextures(1, &id);
        emit dmabufResult(frame.dmabufId, texture ? Protocol::DmabufImported : Protocol::DmabufFailed);
        if (!texture)
            return false;
        delete layer.texture;
        layer.texture = texture;
        layer.textureGlId = 0;
        layer.textureSize = frame.size();
        layer.isCpu = false;
        layer.isDmabuf = true;
        layer.dmabufTopDown = frame.topDown;
        layer.hasFrame = true;
        if (!m_loggedDmabuf) {
            qInfo("AndroidSurface: imported dma-buf %ux%u fourcc=0x%x modifier=0x%llx",
                  frame.width, frame.height, frame.format, static_cast<unsigned long long>(frame.modifier));
            m_loggedDmabuf = true;
        }
        return true;
    }
    if (frame.cpu) {
        QSGTexture *texture = importCpu(frame);
        if (texture) {
            delete layer.texture;
            layer.texture = texture;
            layer.textureGlId = 0;
            layer.textureSize = frame.size();
            layer.isCpu = true;
            layer.isDmabuf = false;
            layer.hasFrame = true;
        } else {
            qWarning("AndroidSurface: CPU frame import failed");
        }
        for (int fd : frame.fds)
            ::close(fd);
        return texture != nullptr;
    }

    unsigned texture = importGralloc(frame);
    for (int fd : frame.fds)
        ::close(fd);
    if (!texture) {
        qWarning("AndroidSurface: gralloc import failed: %s",
                 qPrintable(m_gralloc.lastError()));
        return false;
    }

    if (layer.texture && (layer.isCpu || layer.isDmabuf)) {
        delete layer.texture;
        layer.texture = nullptr;
        layer.textureGlId = 0;
    }
    if (layer.textureGlId != texture) {
        delete layer.texture;
        // Wrapping a GL texture does not infer its alpha channel. Without
        // this flag QSGTextureMaterial turns blending off even for a popup.
        layer.texture = window()->createTextureFromId(
            texture, frame.size(), QQuickWindow::TextureHasAlphaChannel);
        layer.textureGlId = layer.texture ? texture : 0;
        layer.textureSize = frame.size();
        layer.isCpu = false;
        layer.isDmabuf = false;
    }
    layer.hasFrame = layer.texture != nullptr;
    return layer.hasFrame;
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
        // glDeleteTextures during normal root replacement. A texture that a
        // visible layer still samples must NOT be rebound: the base window
        // would silently start showing the popup's pixels (or black).
        int evict = -1;
        for (int i = 0; i < m_imports.size(); ++i) {
            bool inUse = false;
            for (auto it = m_layers.constBegin(); it != m_layers.constEnd(); ++it) {
                if (it->hasFrame && it->textureGlId == m_imports.at(i).texture) {
                    inUse = true;
                    break;
                }
            }
            if (!inUse) {
                evict = i;
                break;
            }
        }
        if (evict >= 0) {
            const Import lru = m_imports.takeAt(evict);
            reuse = lru.texture;
            m_gralloc.releaseImport(lru.grallocHandle);
        }
        // Everything is on screen: allocate a fresh texture instead of
        // stealing one (reuse == 0), the cache just grows this once.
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
    if (frame.width > 8192 || frame.height > 8192 || frame.stride != frame.width * 4)
        return nullptr;
    const size_t length = size_t(frame.stride) * size_t(frame.height);
    struct stat status;
    if (fstat(fd, &status) != 0 || status.st_size < static_cast<off_t>(length))
        return nullptr;
    void *mapping = mmap(nullptr, length, PROT_READ, MAP_SHARED, fd, 0);
    if (mapping == MAP_FAILED)
        return nullptr;

    const uchar *data = reinterpret_cast<const uchar *>(mapping);
    // createTextureFromImage can defer the GL upload until bind(). Keep the
    // mapping alive for all implicit shares of the image, not just this call.
    struct Mapping { void *address; size_t length; };
    const auto release = [](void *info) {
        auto *region = static_cast<Mapping *>(info);
        munmap(region->address, region->length);
        delete region;
    };
    // CPU format 5 is premultiplied BGRA, format 0 is legacy opaque XRGB.
    const auto format = frame.format == 5 ? QImage::Format_ARGB32_Premultiplied
                                          : QImage::Format_RGB32;
    const QImage image(data, int(frame.width), int(frame.height), int(frame.stride),
                       format, release, new Mapping{mapping, length});
    return window()->createTextureFromImage(image);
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
