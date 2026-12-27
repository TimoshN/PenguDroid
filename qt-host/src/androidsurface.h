/*
 * AndroidSurface: a QQuickItem that displays one guest frame as a
 * scene-graph texture.
 *
 * Gralloc frames (the Android HWUI output) are imported zero-copy through
 * the hybris gralloc / EGL-image path; CPU frames (video snapshots) are
 * uploaded from their memfd. The item also translates Qt touch/key input
 * into daemon link events and reports its geometry.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef QTHOST_ANDROIDSURFACE_H
#define QTHOST_ANDROIDSURFACE_H

#include "../../native/compositor/compositor.h"
#include "backswipe.h"
#include "gralloc.h"
#include "hostlink.h"
#include "qthostprotocol.h"

#include <QQuickItem>
#include <QByteArray>
#include <QElapsedTimer>
#include <QMap>

class QSGTexture;
class QTimer;

class AndroidSurfaceItem : public QQuickItem
{
    Q_OBJECT
    Q_PROPERTY(QString status READ status NOTIFY statusChanged)
    Q_PROPERTY(bool hasFrame READ hasFrame NOTIFY hasFrameChanged)
    Q_PROPERTY(bool flipY READ flipY WRITE setFlipY NOTIFY flipYChanged)
    Q_PROPERTY(bool keyboardVisible READ keyboardVisible WRITE setKeyboardVisible
               NOTIFY keyboardVisibleChanged)
    Q_PROPERTY(int textMenuActions READ textMenuActions NOTIFY textMenuChanged)
    Q_PROPERTY(QPointF textMenuAnchor READ textMenuAnchor NOTIFY textMenuChanged)
    Q_PROPERTY(qreal backSwipeScale MEMBER m_backSwipeScale)
    Q_PROPERTY(QPointF backSwipe READ backSwipe NOTIFY backSwipeChanged)
public:
    explicit AndroidSurfaceItem(QQuickItem *parent = nullptr);
    ~AndroidSurfaceItem();

    QString status() const { return m_status; }
    bool hasFrame() const { return m_hasFrame; }
    int textMenuActions() const { return m_textMenuActions; }
    QPointF textMenuAnchor() const { return m_textMenuAnchor; }
    QPointF backSwipe() const { return QPointF(m_backSwipe.progress(), m_backSwipe.anchorY()); }
    bool flipY() const { return m_flipY; }
    void setFlipY(bool flip);

    void setLink(HostLink *link);
    HostLink *link() const { return m_link; }

    void applyFrame(const GuestFrame &frame);
    // Opt-in host-stage timing; enabled before the first guest frame.
    void startFrameProfile();
    void startStartupTiming();
    void setWindowScene(quint32 activity, const std::vector<WindowComposition::Plane> &planes);
    /** A popup's rectangle in guest display coordinates (parent 0 = base). */
    void setSurfaceOrder(quint32 surface, qint32 subLayer, quint32 control, quint32 windowRoot);
    void setSurfaceLayout(quint32 surface, quint32 parent,
                          qint32 x, qint32 y, quint32 width, quint32 height);
    void applyStatus(quint32 surface, bool isError, const QString &text);
    void forgetSurface(quint32 surface);

    /** Run an internal gralloc pattern producer instead of the daemon link. */
    void startSelfTest();

    /** The guest asked for a file with this MIME type (empty = any). */
    void requestFilePick(quint32 surface, const QString &action, const QString &mime);
    void applyTextMenuState(quint32 surface, quint32 request, int actions, quint32 toolbar);

public slots:
    // Android's Back: dismisses the guest's popup/menu, or navigates back.
    // Distinct from requestClose(), which tears the surface down.
    void sendBackKey();
    /** Ask the daemon to close the guest window (Lipstick's swipe). */
    void requestClose();
    /** Report task-switcher visibility so the guest pauses and resumes. */
    void sendWindowVisibility(bool visible);
    /** Report the outcome of a file picker opened by `filePickRequested`. */
    void sendFilePicked(const QString &path);

    /// The on-screen keyboard: the daemon asks, the host decides how.
    bool keyboardVisible() const { return m_keyboardVisible; }
    void setKeyboardVisible(bool visible);
    /// Forward a key that the host's own input method did not consume.
    void sendKey(int qtKey, const QString &text);
    void dismissTextMenu();
    void invokeTextMenuAction(int action);

signals:
    void guestExposureChanged(bool active, bool visible);
    void statusChanged();
    void hasFrameChanged();
    void flipYChanged();
    void selfTestMessage(const QString &message);
    void dmabufResult(quint32 frame, int result);
    void keyboardVisibleChanged();
    void textMenuChanged();
    void backSwipeChanged();
    void frameProfileReport(quint32 layer, int received, int replaced, const QByteArray &samples);
    /** Forwarded from the daemon link: the guest wants a file picked. */
    void filePickRequested(const QString &action, const QString &mime);

protected:
    void geometryChanged(const QRectF &newGeometry, const QRectF &oldGeometry);
    void touchEvent(QTouchEvent *event) override;
    void touchUngrabEvent() override;
    void mousePressEvent(QMouseEvent *event);
    void mouseMoveEvent(QMouseEvent *event);
    void mouseReleaseEvent(QMouseEvent *event);
    bool eventFilter(QObject *watched, QEvent *event) override;
    void wheelEvent(QWheelEvent *event) override;
    void keyPressEvent(QKeyEvent *event);
    void keyReleaseEvent(QKeyEvent *event);
    void inputMethodEvent(QInputMethodEvent *event);
    QVariant inputMethodQuery(Qt::InputMethodQuery query) const;
    void focusInEvent(QFocusEvent *event);
    void focusOutEvent(QFocusEvent *event);
    QSGNode *updatePaintNode(QSGNode *old, UpdatePaintNodeData *data);

private slots:
    void produceSelfTestFrame();

private:
    quint32 m_pickerSurface = 0;
    struct Import
    {
        unsigned texture;
        void *grallocHandle;
        QList<qint32> key;
    };

    void inputPanelDismissed();
    void reportImeGeometry();
    void sendGeometryNow();
    void pushTouch(int phase, int slot, const QPointF &position);
    void pushKey(QKeyEvent *event, bool pressed);
    void trackTextMenuPress(int phase, int slot, const QPointF &position);
    void scheduleTextMenuProbe(const QPointF &position);

    void interruptBackSwipe();
    BackSwipe m_backSwipe;
    QElapsedTimer m_swipeTime;
    qreal m_backSwipeScale = 0;

    QElapsedTimer m_textPressTime;
    QPointF m_textPressStart;
    int m_textPressSlot = -1;
    quint32 m_textPressSurface = 0;
    quint32 m_textMenuRequest = 0;
    bool m_textMenuPending = false;
    int m_textMenuActions = 0;
    QPointF m_textMenuAnchor;
    quint32 m_textMenuToolbar = 0;

    // One Android window = one layer. The base window (the chat, the login
    // screen) is full-screen; popups/context menus are separate full-screen
    // windows with a translucent scrim that must blend OVER the base window
    // instead of replacing it.
    struct Layer
    {
        // Written on the main thread, consumed during scene-graph sync.
        GuestFrame pending;
        bool pendingValid = false;
        bool closing = false;
        int heldSyncs = 0;
        qint64 pendingNs = 0;
        int received = 0;
        int replaced = 0;
        // Render-thread state.
        QSGTexture *texture = nullptr;
        unsigned textureGlId = 0;
        QSize textureSize;
        bool isCpu = false;
        bool isDmabuf = false;
        bool dmabufTopDown = false;
        quint64 videoTicket = 0;
        int videoLease = -1;
        WindowComposition::Fence videoReads;
        QRect videoCrop;
        bool hasFrame = false;
        // Popup geometry in parent buffer pixels (parent == 0 for a root).
        quint32 parent = 0;
        quint32 windowRoot = 0; // popup ViewRoot and its SurfaceViews share this ID
        qint32 subLayer = 0;
        quint32 control = 0; // nonzero for a SurfaceView, not an independent popup
        QRect rect;
    };

    /** Import a layer's pending frame on the render thread. */
    bool importPending(Layer &layer);
    void discardPending(Layer &layer);
    void releaseVideo(Layer &layer);
    void invalidateDmabufTextures();
    unsigned importGralloc(const GuestFrame &frame);
    QSGTexture *importCpu(const GuestFrame &frame);

    QString m_status;
    bool m_hasFrame = false;
    bool m_flipY = true;
    bool m_keyboardVisible = false; // Requested editor session, not a measured inset.
    int m_panelHeight = 0;
    int m_panelViewport = 0;
    quint32 m_panelSurface = 0;
    quint32 m_surface = 0;

    HostLink *m_link = nullptr;
    GrallocImporter m_gralloc;
    quint64 m_videoTicket = 0;
    bool m_loggedDmabuf = false;
    bool m_internalCompositor = false;
    QMetaObject::Connection m_dmabufInvalidation;

    QMap<quint32, Layer> m_layers;
    // Arrival order is a fallback for windows not yet in the Android stack.
    QList<quint32> m_layerOrder;
    QMap<quint32, std::vector<WindowComposition::Plane>> m_windowScenes;
    std::vector<WindowComposition::Draw> m_drawList;
    bool m_sceneDirty = true;
    void rebuildScene();
    // Closed producers cannot receive new frames. A retiring popup can
    // retain its last texture until the next producer takes over at sync.
    QList<quint32> m_pendingClose;

    // Gralloc texture cache with the daemon's recycling policy.
    QList<Import> m_imports;

    // GUI counters are transferred while Qt blocks the GUI for scene-graph
    // sync. Timing samples and swap counters are render-thread-only.
    qint64 m_startupImportNs = 0;
    bool m_startupSwapLogged = false;
    QMetaObject::Connection m_startupSwapConnection;
    quint32 m_visibilitySurface = 0;
    int m_visibilityState = -1;
    quint64 m_receivedFrames = 0;
    bool m_profileFrames = false;
    struct FrameProfile
    {
        int received = 0;
        int replaced = 0;
        qint64 arrivalNs = 0;
        qint64 importNs = 0;
        qint64 importUs = 0;
        QByteArray samples;
        int count = 0;
    };
    // Key 0 preserves the original root stream across activity changes.
    QMap<quint32, FrameProfile> m_renderProfiles;

    // Self-test producer.
    QTimer *m_selfTestTimer = nullptr;
    quint32 m_selfTestWidth = 720;
    quint32 m_selfTestHeight = 1280;
    int m_selfTestTick = 0;
};

/** Qt::Key -> Linux KEY_* translation (the daemon's key path expects evdev). */
namespace QtKeymap {
quint32 linuxKeycode(int qtKey);
}

#endif // QTHOST_ANDROIDSURFACE_H
