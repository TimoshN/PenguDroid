/*
 * AndroidSurface implementation.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "androidsurface.h"
#include "compositoroutput.h"
#include "dmabuf.h"
#include "popuphandoff.h"

#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#include <QClipboard>
#include <QDateTime>
#include <QMimeData>
#include <QOpenGLContext>
#include <algorithm>
#include <QSGOpacityNode>
#include <QKeyEvent>
#include <QMouseEvent>
#include <QWheelEvent>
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

// Reuse scene graph nodes across snapshots. Only the bottom node may
// use the opaque fast path, and only at full inherited opacity.
class LayerNode : public QSGGeometryNode
{
public:
    explicit LayerNode(bool opaque)
    {
        setMaterial(new QSGTextureMaterial);
        if (opaque) {
            auto *fast = new QSGOpaqueTextureMaterial;
            fast->setFiltering(QSGTexture::Linear);
            setOpaqueMaterial(fast);
            setFlag(QSGNode::OwnsOpaqueMaterial);
        }
        setFlag(QSGNode::OwnsMaterial);
        textureMaterial()->setFiltering(QSGTexture::Linear);
        setGeometry(new QSGGeometry(QSGGeometry::defaultAttributes_TexturedPoint2D(),
                                    kVertexCount));
        setFlag(QSGNode::OwnsGeometry);
        geometry()->setDrawingMode(GL_TRIANGLE_STRIP);
    }

    void setFrame(QSGTexture *texture, const QRectF &rect, const QRectF &uv)
    {
        // The imported wrapper can be replaced at the same address.
        textureMaterial()->setTexture(texture);
        if (opaqueMaterial())
            static_cast<QSGOpaqueTextureMaterial *>(opaqueMaterial())->setTexture(texture);
        markDirty(QSGNode::DirtyMaterial);
        if (m_rect == rect && m_uv == uv)
            return;
        m_rect = rect;
        m_uv = uv;
        QSGGeometry::updateTexturedRectGeometry(geometry(), rect, uv);
        markDirty(QSGNode::DirtyGeometry);
    }

private:
    QSGOpaqueTextureMaterial *textureMaterial() const
    {
        return static_cast<QSGOpaqueTextureMaterial *>(material());
    }

    QRectF m_rect;
    QRectF m_uv;
};

struct SurfaceNode : QSGNode
{
    std::vector<CompositorOutput::Layer> layers;
    std::unique_ptr<CompositorOutput> output;
};

WindowComposition::Rect pixels(const QRect &r)
{
    return {double(r.x()), double(r.y()), double(r.width()), double(r.height())};
}

QList<qint32> frameKey(const GuestFrame &frame)
{
    QList<qint32> key;
    key.reserve(6 + frame.ints.size());
    key << qint32(frame.allocId) << qint32(frame.width) << qint32(frame.height)
        << qint32(frame.stride) << qint32(frame.format) << qint32(frame.usage);
    if (!frame.videoCrop.isEmpty())
        key << qint32(frame.surface); // allocation numbers are local to the guest
    key << frame.ints;
    return key;
}

} // namespace

AndroidSurfaceItem::AndroidSurfaceItem(QQuickItem *parent)
    : QQuickItem(parent)
{
    m_internalCompositor = qgetenv("PENGUDROID_COMPOSITOR") == "internal";
    if (m_internalCompositor)
        qInfo("PenguDroid compositor: internal requested, single-layer passthrough enabled");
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
            else
                reportImeGeometry();
        });
        connect(method, &QInputMethod::keyboardRectangleChanged,
                this, &AndroidSurfaceItem::reportImeGeometry);
    }
    connect(this, &QQuickItem::windowChanged, this, [this](QQuickWindow *window) {
        disconnect(m_dmabufInvalidation);
        if (window) {
            window->installEventFilter(this);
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
    for (Layer &layer : m_layers) {
        discardPending(layer);
        releaseVideo(layer);
    }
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
            [](quint32 layer, int received, int replaced, const QByteArray &samples) {
        if (layer)
            qInfo("guest-layer-profile surface=%u received=%d replaced=%d samples_us=queue/import/swap/mono %s",
                  layer, received, replaced, samples.constData());
        else
            qInfo("guest-frame-profile received=%d replaced=%d samples_us=queue/import/swap/mono %s",
                  received, replaced, samples.constData());
    }, Qt::QueuedConnection);
    connect(window(), &QQuickWindow::frameSwapped, this, [this]() {
        const qint64 swapped = profileNs();
        for (auto it = m_renderProfiles.begin(); it != m_renderProfiles.end(); ++it) {
            FrameProfile &p = it.value();
            if (!p.importNs)
                continue;
            p.samples += QByteArray::number((p.importNs - p.arrivalNs) / 1000 - p.importUs);
            p.samples += '/';
            p.samples += QByteArray::number(p.importUs);
            p.samples += '/';
            p.samples += QByteArray::number((swapped - p.importNs) / 1000);
            p.samples += '/';
            p.samples += QByteArray::number(swapped / 1000);
            p.samples += ' ';
            p.importNs = 0;
            if (++p.count == 60) {
                emit frameProfileReport(it.key(), p.received, p.replaced, p.samples);
                p = FrameProfile();
            }
        }
    }, Qt::DirectConnection);
}

void AndroidSurfaceItem::applyFrame(const GuestFrame &frame)
{
    ++m_receivedFrames;
    Layer &layer = m_layers[frame.surface];
    if (layer.closing) {
        // Never replace a held frame with late work from a retired producer.
        layer.pending = frame;
        layer.pendingValid = true;
        discardPending(layer);
        return;
    }
    if (!m_layerOrder.contains(frame.surface)) {
        m_layerOrder.append(frame.surface);
        m_sceneDirty = true;
        // Android popup subsurfaces are input-transparent and have no input
        // subscriber. The activity receives display coordinates and Android
        // dispatches them to the appropriate ViewRootImpl.
        if (layer.parent == 0) {
            if (m_surface != frame.surface) {
                interruptBackSwipe();
                dismissTextMenu();
            }
            m_surface = frame.surface;
            sendGeometryNow();
            sendWindowVisibility(isVisible());
        }
    }
    if (frame.surface == m_textMenuToolbar)
        dismissTextMenu(); // A late Android toolbar takes precedence.
    if (m_profileFrames && (frame.surface == m_surface || layer.control)) {
        layer.pendingNs = profileNs();
        ++layer.received;
        if (layer.pendingValid)
            ++layer.replaced;
    }
    discardPending(layer);
    layer.pending = frame;
    layer.pendingValid = true;
    if (!frame.videoCrop.isEmpty()) {
        // A minimized window may never synchronize this pending texture.
        // Only discard an unimported frame, never time out a sampled lease.
        const quint32 surface = frame.surface;
        const quint64 ticket = ++m_videoTicket;
        layer.videoTicket = ticket;
        QTimer::singleShot(750, this, [this, surface, ticket]() {
            auto it = m_layers.find(surface);
            if (it != m_layers.end() && it->pendingValid
                    && !it->pending.videoCrop.isEmpty() && it->videoTicket == ticket)
                discardPending(*it);
        });
    }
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

void AndroidSurfaceItem::setWindowScene(quint32 activity,
        const std::vector<WindowComposition::Plane> &planes)
{
    m_windowScenes.insert(activity, planes);
    m_sceneDirty = true;
    update();
}

void AndroidSurfaceItem::setSurfaceOrder(quint32 surface, qint32 subLayer, quint32 control,
                                         quint32 windowRoot)
{
    // Sent after layout and before the first frame on the same connection.
    Layer &layer = m_layers[surface];
    layer.subLayer = subLayer;
    layer.control = control;
    layer.windowRoot = windowRoot;
    m_sceneDirty = true;
}

void AndroidSurfaceItem::setSurfaceLayout(quint32 surface, quint32 parent,
                                          qint32 x, qint32 y, quint32 width, quint32 height)
{
    Layer &layer = m_layers[surface];
    if (layer.parent != parent)
        m_sceneDirty = true;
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
    m_windowScenes.remove(surface);
    if (!m_layers.contains(surface) && m_surface != surface)
        return;
    auto closed = m_layers.find(surface);
    if (closed != m_layers.end()) {
        if (closed->closing)
            return;
        closed->closing = true;
        discardPending(*closed);
    }
    // A replacement may not even have arrived yet. Decide whether to
    // retain the popup only after this sync's imports have completed.
    if (closed == m_layers.end() || !closed->windowRoot || closed->control)
        m_layerOrder.removeAll(surface);
    // The QSGTexture belongs to the render thread; freed at the next sync.
    m_pendingClose.append(surface);
    m_sceneDirty = true;
    if (m_surface == surface) {
        interruptBackSwipe();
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
    if (m_hasFrame && std::none_of(m_layerOrder.cbegin(), m_layerOrder.cend(),
            [this](quint32 id) { return !m_layers.constFind(id)->closing; })) {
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
    // An exposed page behind a transient dialog loses input but may still draw.
    const auto state = QGuiApplication::applicationState();
    visible = visible && window() && window()->isVisible() && window()->isExposed()
            && window()->visibility() != QWindow::Minimized
            && state != Qt::ApplicationHidden && state != Qt::ApplicationSuspended;
    const bool active = visible && state == Qt::ApplicationActive;
    emit guestExposureChanged(active, visible);
    if (!active) {
        interruptBackSwipe();
        dismissTextMenu();
    }
    if (!m_link || !m_surface)
        return;
    const int next = active ? 2 : visible ? 1 : 0;
    if (m_visibilitySurface != m_surface || m_visibilityState != next) {
        qInfo("guest visibility: active=%d visible=%d exposed=%d state=%d frames=%llu",
              active, visible, window() && window()->isExposed(), int(state),
              static_cast<unsigned long long>(m_receivedFrames));
        m_visibilitySurface = m_surface;
        m_visibilityState = next;
    }
    // Repeat on the first frame: the STATUS can predate the input subscriber.
    m_link->sendVisibility(m_surface, visible, active);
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
    // With a physical keyboard show() may not cause any Qt signal.
    m_panelSurface = 0;
    reportImeGeometry();
}

void AndroidSurfaceItem::reportImeGeometry()
{
    const int viewport = qRound(height());
    if (!m_link || !m_surface || viewport <= 0)
        return;

    QInputMethod *method = QGuiApplication::inputMethod();
    int covered = 0;
    if (m_keyboardVisible && method && method->isVisible()) {
        // QInputMethod reports window coordinates. Map back through the
        // rotated Silica page and only reserve a bottom-docked panel.
        const QRectF panel = mapRectFromScene(method->keyboardRectangle());
        const QRectF overlap = boundingRect().intersected(panel);
        if (!overlap.isEmpty() && overlap.bottom() >= height() - 1)
            covered = qBound(0, qRound(overlap.height()), viewport);
    }
    if (m_panelSurface == m_surface && m_panelHeight == covered && m_panelViewport == viewport)
        return;
    m_panelHeight = covered;
    m_panelViewport = viewport;
    m_panelSurface = m_surface;
    qInfo("IME surface=%u requested=%d visible=%d overlap=%d/%d",
          m_surface, int(m_keyboardVisible), int(method && method->isVisible()), covered, viewport);
    m_link->sendImeGeometry(m_surface, quint32(covered), quint32(viewport));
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
    reportImeGeometry();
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
    // As on Android, the first Back dismisses a visible input panel without
    // also leaving the editor's page. A hardware keyboard has no panel.
    auto *method = QGuiApplication::inputMethod();
    if (m_keyboardVisible && method && method->isVisible()) {
        inputPanelDismissed();
        method->hide();
        return;
    }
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
    if (newGeometry.size() != oldGeometry.size())
        interruptBackSwipe();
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
        if (m_keyboardVisible)
            reportImeGeometry();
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

void AndroidSurfaceItem::interruptBackSwipe()
{
    const bool shown = m_backSwipe.progress() != 0;
    m_backSwipe.interrupt();
    if (shown)
        emit backSwipeChanged();
}

void AndroidSurfaceItem::touchUngrabEvent()
{
    interruptBackSwipe();
    QQuickItem::touchUngrabEvent();
}

void AndroidSurfaceItem::touchEvent(QTouchEvent *event)
{
    event->accept();
    if (event->type() == QEvent::TouchCancel) {
        if (!m_backSwipe.consumed())
            pushTouch(Protocol::TouchCancel, 0, QPointF());
        interruptBackSwipe();
        m_backSwipe.reset();
        return;
    }
    const QList<QTouchEvent::TouchPoint> points = event->touchPoints();
    if (event->type() == QEvent::TouchBegin) {
        interruptBackSwipe();
        m_backSwipe.reset();
        if (points.size() == 1 && m_hasFrame && m_link && m_surface && m_backSwipeScale > 0) {
            const auto &point = points.first();
            m_swipeTime.start();
            m_backSwipe.begin(point.id(), point.pos().x(), point.pos().y(), width(), m_backSwipeScale);
        }
    }
    if (points.size() != 1 || m_backSwipeScale <= 0) {
        interruptBackSwipe();
        if (m_backSwipe.consumed())
            return;
    } else if (event->type() != QEvent::TouchBegin && m_swipeTime.isValid()) {
        const auto &point = points.first();
        const double previous = m_backSwipe.progress();
        const auto result = m_backSwipe.update(point.id(), point.pos().x(), point.pos().y(),
                                               m_swipeTime.elapsed(), point.state() == Qt::TouchPointReleased);
        if (result.cancelGuest)
            pushTouch(Protocol::TouchCancel, point.id(), point.pos());
        if (previous != m_backSwipe.progress())
            emit backSwipeChanged();
        if (result.back)
            sendBackKey();
        if (result.consume)
            return;
    }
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

bool AndroidSurfaceItem::eventFilter(QObject *watched, QEvent *event)
{
    if (watched == window() && (event->type() == QEvent::Expose
            || event->type() == QEvent::WindowStateChange
            || event->type() == QEvent::Show || event->type() == QEvent::Hide)) {
        // Wait until QWindow has applied the new exposure/visibility.
        QTimer::singleShot(0, this, [this]() { sendWindowVisibility(isVisible()); });
    }
    // Qt Quick 5.6 drops pixel-only wheels before item hit testing. Supply
    // a nominal 48 px per step and let Quick map the position through Silica
    // and pick the usual target. A nonzero angle also prevents re-entry.
    if (event->type() == QEvent::Wheel && watched == window() && isVisible()) {
        auto *wheel = static_cast<QWheelEvent *>(event);
        if (wheel->angleDelta().isNull() && !wheel->pixelDelta().isNull()) {
            const QPoint angle = (QPointF(wheel->pixelDelta())
                    * (QWheelEvent::DefaultDeltasPerStep / 48.0)).toPoint();
            const bool vertical = angle.y() != 0;
            QWheelEvent normalized(wheel->posF(), wheel->globalPosF(), wheel->pixelDelta(),
                    angle, vertical ? angle.y() : angle.x(), vertical ? Qt::Vertical : Qt::Horizontal,
                    wheel->buttons(), wheel->modifiers(), wheel->phase(), wheel->source());
            normalized.setTimestamp(wheel->timestamp());
            QCoreApplication::sendEvent(watched, &normalized);
            wheel->setAccepted(normalized.isAccepted());
            return true;
        }
    }
    return QQuickItem::eventFilter(watched, event);
}

void AndroidSurfaceItem::wheelEvent(QWheelEvent *event)
{
    const QPointF steps = QPointF(event->angleDelta()) / QWheelEvent::DefaultDeltasPerStep;
    if (!m_link || !m_surface || steps.isNull()) {
        event->ignore();
        return;
    }
    // Qt wheel deltas describe content motion. Android HSCROLL is positive
    // towards the right; VSCROLL and Qt's vertical axis are both positive up.
    const QPointF pos = event->posF();
    m_link->sendWheel(m_surface, pos.x(), pos.y(), -steps.x(), steps.y());
    event->accept();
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

void AndroidSurfaceItem::rebuildScene()
{
    std::vector<WindowComposition::Buffer> ready;
    ready.reserve(m_layerOrder.size());
    for (quint32 id : m_layerOrder) {
        const auto layer = m_layers.constFind(id);
        if (layer != m_layers.constEnd() && layer->hasFrame && layer->texture)
            ready.push_back({id, layer->parent, layer->windowRoot, layer->control,
                             layer->subLayer, layer->closing});
    }
    m_drawList.clear();
    for (const auto &layer : ready) {
        if (layer.parent)
            continue;
        const auto scene = m_windowScenes.constFind(layer.id);
        static const std::vector<WindowComposition::Plane> empty;
        WindowComposition::appendStack(layer.id, scene == m_windowScenes.constEnd() ? empty : *scene,
                                       ready, m_drawList);
        if (m_profileFrames) {
            QByteArray ids;
            for (const auto &draw : m_drawList)
                ids += QByteArray::number(draw.id) + ' ';
            qInfo("window scene activity=%u windows=%d draws=%s", layer.id,
                  scene == m_windowScenes.constEnd() ? 0 : int(scene->size()), ids.constData());
        }
    }
    m_sceneDirty = false;
}

QSGNode *AndroidSurfaceItem::updatePaintNode(QSGNode *old, UpdatePaintNodeData *)
{
    for (auto it = m_layers.begin(); it != m_layers.end(); ++it) {
        if (it->pendingValid) {
            const bool measure = m_profileFrames && it->pendingNs != 0;
            const qint64 started = measure ? profileNs() : 0;
            const bool ready = it->hasFrame && it->texture;
            const bool imported = importPending(*it);
            if (ready != bool(it->hasFrame && it->texture))
                m_sceneDirty = true;
            it->pendingValid = false;
            if (imported && it.key() == m_surface && !m_startupSwapLogged && !m_startupImportNs)
                m_startupImportNs = profileNs();
            if (measure && imported) {
                const qint64 finished = profileNs();
                FrameProfile &p = m_renderProfiles[it->control ? it.key() : 0];
                p.received += it->received;
                p.replaced += it->replaced;
                it->received = it->replaced = 0;
                p.importNs = finished;
                p.arrivalNs = it->pendingNs;
                p.importUs = (finished - started) / 1000;
                it->pendingNs = 0;
            }
        }
    }

    // Android can replace a popup's EGL surface when its system UI flags
    // change. Its logical window remains live. Don't expose the activity in
    // the gap, or drop the last good texture on a failed replacement import.
    for (auto it = m_pendingClose.begin(); it != m_pendingClose.end();) {
        const quint32 id = *it;
        auto closed = m_layers.find(id);
        if (closed != m_layers.end()) {
            const auto scene = m_windowScenes.constFind(closed->parent);
            if (holdPopupFrame(id, m_layerOrder, [this](quint32 key) -> const Layer & {
                    return *m_layers.constFind(key);
                }, scene == m_windowScenes.constEnd() ? nullptr : &scene.value())) {
                if (m_profileFrames)
                    ++closed->heldSyncs;
                ++it;
                continue;
            }
            if (closed->heldSyncs)
                qInfo("popup handoff root=%u surface=%u held_syncs=%d",
                      closed->windowRoot, id, closed->heldSyncs);
            m_layerOrder.removeAll(id);
            m_sceneDirty = true;
            releaseVideo(*closed);
            delete closed->texture;
            m_layers.erase(closed);
        }
        m_renderProfiles.remove(id);
        it = m_pendingClose.erase(it);
    }

    // Latch the new topology only after all imports and retirements. The
    // render thread sees one complete plan; moves only change geometry.
    if (m_sceneDirty)
        rebuildScene();
    auto *root = old ? static_cast<SurfaceNode *>(old) : new SurfaceNode;
    root->layers.clear();
    QSize outputSize;
    for (const auto &draw : m_drawList) {
        Layer &layer = *m_layers.find(draw.id);
        WindowComposition::Quad quad{{}, {}, draw.opacity};
        if (layer.videoLease >= 0) {
            const QRect &c = layer.videoCrop;
            const double w = layer.textureSize.width(), h = layer.textureSize.height();
            quad.uv = {c.x() / w, c.y() / h, c.width() / w, c.height() / h};
        } else if (layer.isDmabuf ? !layer.dmabufTopDown : !layer.isCpu && m_flipY) {
            quad.uv = {0, 1, 1, -1};
        }
        if (layer.parent) {
            const QSize display = m_layers.constFind(layer.parent)->textureSize;
            const QRect owner = draw.owner && draw.owner != layer.parent
                    ? m_layers.constFind(draw.owner)->rect : QRect(QPoint(), display);
            if (!WindowComposition::place(quad, pixels(layer.rect), pixels(owner),
                                          display.width(), display.height()))
                continue;
        } else {
            // During an activity transition the top root sets output resolution.
            outputSize = layer.textureSize;
        }
        root->layers.push_back({layer.texture, quad, layer.isCpu,
                                layer.videoLease >= 0 ? &layer.videoReads : nullptr});
    }

    // A single full-opacity activity is already the final texture. Otherwise
    // submit the whole latched scene in one pass, never a partial Qt stack.
    if (m_internalCompositor && !root->layers.empty()
            && (root->layers.size() > 1 || root->layers.front().quad.opacity != 255)) {
        if (!root->output)
            root->output.reset(new CompositorOutput);
        QSGTexture *frame = root->output->render(window(), outputSize, root->layers);
        if (frame) {
            root->layers.clear();
            root->layers.push_back({frame, {{}, {}, 255}, false, nullptr});
        } else {
            qWarning("PenguDroid compositor: falling back to Qt for this session");
            m_internalCompositor = false;
            root->output.reset();
        }
    }

    QSGNode *next = root->firstChild();
    const QRectF fullRect = boundingRect();
    for (const auto &layer : root->layers) {
        // Qt will sample these inputs later, so a previous internal read fence
        // is not sufficient if we switched to the fallback presentation path.
        if (layer.videoReads)
            layer.videoReads->reset();
        QSGOpacityNode *opacity;
        if (next) {
            opacity = static_cast<QSGOpacityNode *>(next);
            next = next->nextSibling();
        } else {
            opacity = new QSGOpacityNode;
            opacity->appendChildNode(new LayerNode(!m_internalCompositor && !root->firstChild()));
            root->appendChildNode(opacity);
        }
        opacity->setOpacity(layer.quad.opacity / 255.0);
        const auto &dst = layer.quad.dst;
        const auto &src = layer.quad.uv;
        const QRectF rect(fullRect.x() + dst.x * fullRect.width(),
                          fullRect.y() + dst.y * fullRect.height(),
                          dst.width * fullRect.width(), dst.height * fullRect.height());
        const QRectF uv(src.x, src.y, src.width, src.height);
        static_cast<LayerNode *>(opacity->firstChild())->setFrame(layer.texture, rect, uv);
    }
    root->layers.clear();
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

void AndroidSurfaceItem::releaseVideo(Layer &layer)
{
    if (layer.videoLease < 0)
        return;
    // The guest may dequeue and overwrite this slot as soon as it sees EOF.
    // Wait for earlier draws only when retiring a sampled video texture.
    if (layer.videoReads) {
        WindowComposition::waitForReads(layer.videoReads);
        layer.videoReads.reset();
    } else if (QOpenGLContext *gl = QOpenGLContext::currentContext()) {
        gl->functions()->glFinish();
    }
    ::close(layer.videoLease);
    layer.videoLease = -1;
}

void AndroidSurfaceItem::invalidateDmabufTextures()
{
    for (Layer &layer : m_layers) {
        if (layer.isDmabuf || layer.videoLease >= 0) {
            releaseVideo(layer);
            delete layer.texture;
            layer.texture = nullptr;
            layer.hasFrame = false;
            m_sceneDirty = true;
        }
    }
}

bool AndroidSurfaceItem::importPending(Layer &layer)
{
    GuestFrame frame = layer.pending;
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
        releaseVideo(layer);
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
            releaseVideo(layer);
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

    const int lease = frame.videoCrop.isEmpty() ? -1 : frame.fds.takeLast();
    const bool disabled = lease >= 0 && qEnvironmentVariableIsSet("PENGUDROID_QT_DISABLE_YV12");
    unsigned texture = disabled ? 0 : importGralloc(frame);
    for (int fd : frame.fds)
        ::close(fd);
    if (!texture) {
        if (lease >= 0)
            ::close(lease); // No acceptance byte: request the same frame via SHM.
        qWarning("AndroidSurface: gralloc import failed: %s",
                 disabled ? "YV12 disabled" : qPrintable(m_gralloc.lastError()));
        return false;
    }

    releaseVideo(layer);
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
    if (lease >= 0) {
        if (!layer.hasFrame || ::send(lease, "I", 1, MSG_NOSIGNAL | MSG_DONTWAIT) != 1) {
            ::close(lease);
            layer.hasFrame = false;
            return false;
        }
        layer.videoLease = lease;
        layer.videoCrop = frame.videoCrop;
        if (m_profileFrames)
            qInfo("YV12 imported surface=%u alloc=%u texture=%u stride=%u",
                  frame.surface, frame.allocId, texture, frame.stride);
    }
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
