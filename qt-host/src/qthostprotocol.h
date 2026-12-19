/*
 * Shared wire-protocol constants and the decoded frame descriptor.
 * Mirrors crates/pengudroid-daemon/src/qthost.rs (protocol version 2).
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef QTHOST_PROTOCOL_H
#define QTHOST_PROTOCOL_H

#include <QList>
#include <QRect>
#include <QSize>
#include <QtGlobal>

namespace Protocol {

enum HostTags {
    TagHello = 0x01,
    TagStatus = 0x02,
    TagFrame = 0x03,
    TagSurfaceClosed = 0x04,
    TagShutdown = 0x05,
    TagFilePick = 0x06,
    TagImeShow = 0x07,
    TagImeHide = 0x08,
    // A popup/subsurface appeared or moved: surface, parent, x, y, w, h.
    TagSurfaceLayout = 0x09,
    TagTextMenuState = 0x0a,
    TagClipboard = 0x0b,
    TagOpenWebUrl = 0x0c,
    TagNotification = 0x0d,
    TagTelecomUpdate = 0x0e,
    TagPowerState = 0x0f,
    TagDmabufFrame = 0x10,
    TagSurfaceOrder = 0x11, // surface, Android sub-layer, SurfaceControl id, optional popup root

    TagWindowScene = 0x12, // activity, ordered (window root, effective alpha) pairs
    TagYv12Frame = 0x13, // frame + release socket after the native handle fds
    TagStatusBar = 0x14, // root surface + hidden byte

    TagReady = 0x81,
    TagTouch = 0x82,
    TagKey = 0x83,
    TagText = 0x84,
    TagGeometry = 0x85,
    TagVsync = 0x86,
    TagCloseRequest = 0x87,
    TagVisibility = 0x88,
    TagFilePicked = 0x89,
    TagTextMenuAction = 0x8a,
    TagClipboardReply = 0x8b,
    TagTelecomReady = 0x8c,
    TagTelecomAction = 0x8d,
    TagDmabufResult = 0x8e,
    TagImeGeometry = 0x8f,
    TagWheel = 0x90
};

// Mirrors the guest's TEXT_MENU_* constants. Actions 1-4 map to bits 0-3.
enum TextMenuAction {
    MenuProbe, MenuCopy, MenuCut, MenuPaste, MenuSelectAll
};

enum DmabufResult { DmabufImported, DmabufFailed, DmabufDiscarded };

enum ClipboardOperation {
    ClipboardSet, ClipboardGet, ClipboardClear
};

enum TouchPhase {
    TouchDown = 0,
    TouchMotion = 1,
    TouchUp = 2,
    TouchCancel = 3
};

enum TextKind {
    TextCommit = 0,
    TextPreedit = 1,
    TextFinish = 2,
    /// A key press: the text followed by the Qt key code as an i32.
    TextKey = 3
};

inline const char *touchPhaseName(int phase)
{
    switch (phase) {
    case TouchDown: return "down";
    case TouchMotion: return "motion";
    case TouchUp: return "up";
    case TouchCancel: return "cancel";
    default: return "?";
    }
}

} // namespace Protocol

/** One guest frame decoded from the daemon link. */
struct GuestFrame
{
    GuestFrame()
        : surface(0), width(0), height(0), stride(0), format(0)
        , usage(0), allocId(0), cpu(false) { }

    quint32 surface;
    quint32 width;
    quint32 height;
    /** Bytes per row for CPU/dma-buf frames, pixels per row for gralloc. */
    quint32 stride;
    quint32 format;
    quint32 usage;
    quint32 allocId;
    bool cpu;
    quint32 dmabufId = 0; // Nonzero only for immutable dma-buf snapshots.
    quint32 offset = 0;
    quint64 modifier = 0;
    bool topDown = false;
    QRect videoCrop; // Nonempty for leased gralloc YV12 frames only.
    QList<qint32> ints;
    /** Raw descriptors; the receiver owns them and must close every one. */
    QList<int> fds;

    QSize size() const { return QSize(int(width), int(height)); }
};

#endif // QTHOST_PROTOCOL_H
