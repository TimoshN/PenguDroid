//! PenguDroid wire protocol.
//!
//! This crate is shared by the daemon, the `pengudroid` CLI, guest processes
//! and the Bionic translation shim. It has **no external dependencies** so it
//! can be linked into an `LD_PRELOAD` shim without dragging anything along.
//!
//! # Framing
//!
//! Every message is a single frame:
//!
//! ```text
//! +---------------------+-----------+----------------------------+
//! | u32 payload_len (LE)| kind: u8  | body...                    |
//! +---------------------+-----------+----------------------------+
//! |<------------ payload_len bytes -------------- >|
//! ```
//!
//! The `payload_len` covers the kind byte and the body. File descriptors are
//! *never* placed in the body; they are passed out-of-band with `SCM_RIGHTS`
//! on the same Unix socket (see `pengudroid-daemon::ipc`).

#![forbid(unsafe_code)]

use std::fmt;

/// Protocol version negotiated during the `Hello`/`Welcome` handshake.
///
/// v2 added property/service enumeration, guest-to-guest calls, process
/// unregistration and detached launches (`QueryRun`).
/// v3 adds a mandatory per-frame source crop to `PresentShm`; v2 peers must
/// reconnect with matching binaries rather than interpreting allocation padding.
/// v4 adds `SurfaceGeometry`, so a host can ask what a surface is actually
/// showing instead of assuming the size it asked for at creation.
/// v5 adds `SetWindowState`, so the host can maximize or fullscreen a window
/// instead of only passing input to it.
/// v6 adds held hardware decoding (`VideoHeld*`): frames the guest's own
/// pipeline presents by id.
/// v7 adds `SetPointerLock` and relative pointer input (mouse-look).
/// v8 adds `SetImeState` for focus-driven system keyboard visibility.
/// v9 adds Maliit commit/preedit text events and finish-composing.
/// v10 adds plain-text clipboard set/get/clear through Wayland data-device.
/// v11 adds explicit Maliit Copy/Cut/Paste actions.
/// v13 adds Android ViewRoot/native-Surface layer metadata.
/// v14 separates the real native window identity from the WLEGL allocation id,
/// so stale-root rejection also covers asynchronous native-buffer presents.
/// v15 adds a per-EGLSurface presenter serial: Android may reuse native_window
/// addresses, so pointer identity alone cannot reject late destroyed-root frames.
/// v17 adds the Qt host's fallback text selection menu.
/// v18 adds requests to open web links through the Qt host.
/// v19 forwards local Android notifications to the Qt host.
/// v20 adds the self-managed Android Telecom ↔ Aurora Call API bridge.
/// v21 adds connection-scoped Android power requests.
/// v22 distinguishes immutable dma-buf snapshots from reusable render targets.
/// v23 adds ordered EGL SurfaceViews to the Qt host.
/// v24 scopes SurfaceView ordering and placement to its owning Android window.
/// v25 updates an existing SurfaceView destination without replacing its buffer.
/// v26 commits Android's ordered window stack and effective alpha in one message.
/// v27 transports leased, reusable YV12 gralloc frames to the Qt renderer.
/// v28 reports actual on-screen keyboard occlusion, separately from editor focus.
/// v29 carries mouse wheel position and both scroll axes in one input event.
/// v30 preserves independent touch contacts through the input subscription.
pub const PROTO_VERSION: u16 = 31;

pub const MAX_SCENE_WINDOWS: usize = 128;

/// WindowManager order is independent of buffer submission order. Root zero
/// is the hosted activity. A hidden window stays in the scene at opacity zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowPlane {
    pub root: u32,
    pub opacity: u8,
}

/// Captured on the Java thread and also passed across the shim FFI boundary.
/// The rect is in the owning window's surface pixels, not decoder pixels.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceViewLayout {
    pub sub_layer: i32,
    pub rect: [i32; 4],
    /// System.identityHashCode(ViewRootImpl) for a popup, zero for the activity.
    pub window_root: u32,
}

pub const POWER_PARTIAL_WAKE_LOCK: u8 = 1;
pub const POWER_KEEP_SCREEN_ON: u8 = 2;
pub const POWER_MASK: u8 = POWER_PARTIAL_WAKE_LOCK | POWER_KEEP_SCREEN_ON;

pub const MAX_WEB_URL_BYTES: usize = 4096;

/// The host handles only absolute HTTP(S) links. Qt checks full URL syntax
/// before handing anything to the system browser.
pub fn is_web_url(url: &str) -> bool {
    if url.len() > MAX_WEB_URL_BYTES
        || url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        && rest.split(['/', '?', '#']).next().is_some_and(|host| !host.is_empty())
}

pub const TEXT_MENU_PROBE: u8 = 0;
pub const TEXT_MENU_COPY: u8 = 1;
pub const TEXT_MENU_CUT: u8 = 2;
pub const TEXT_MENU_PASTE: u8 = 3;
pub const TEXT_MENU_SELECT_ALL: u8 = 4;
pub const TEXT_MENU_MASK: u8 = 0x0f;
pub const fn text_menu_flag(action: u8) -> u8 {
    if action >= TEXT_MENU_COPY && action <= TEXT_MENU_SELECT_ALL {
        1 << (action - 1)
    } else {
        0
    }
}

/// Marker used by the daemon's pid/heartbeat file.
pub const PROTO_MAGIC: u32 = 0x5044_5247; // "PDRG"

/// Maximum accepted frame size. Guards against a hostile peer announcing a
/// multi-gigabyte frame and forcing us to allocate it.
pub const MAX_FRAME_LEN: u32 = 16 * 1024 * 1024;

/// Discriminant for every message exchanged on the control socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MsgKind {
    Hello = 1,
    Welcome = 2,
    Error = 3,
    Ping = 4,
    Pong = 5,

    RunApk = 10,
    RunStarted = 11,
    RegisterProc = 12,

    ListProcs = 20,
    ProcList = 21,

    AllocShmem = 30,
    ShmemAllocd = 31,

    RegisterService = 40,
    ServiceRegistered = 41,

    BinderTransact = 50,
    BinderReply = 51,

    CreateSurface = 60,
    SurfaceCreated = 61,
    PresentFrame = 62,
    /// Present a GPU-rendered dma-buf on an existing surface (fd via SCM_RIGHTS).
    PresentDmabuf = 63,
    /// Create a `wl_subsurface` of an existing surface, for a child layer such
    /// as a `SurfaceView`'s video output.
    CreateSubsurface = 64,
    SubsurfaceCreated = 65,
    /// Move a subsurface inside its parent (parent-local pixels).
    SetSubsurfacePosition = 66,
    DestroySurface = 67,
    PresentShm = 68,
    SetSurfaceOptions = 69,
    SurfaceGeometry = 99,
    /// Ask the compositor to change a window's state (maximize/fullscreen).
    SetWindowState = 100,

    GetProp = 70,
    PropValue = 71,
    SetProp = 72,
    ListProps = 73,
    PropList = 74,

    ListServices = 75,
    ServiceList = 76,

    GuestCall = 77,
    GuestCallReply = 78,
    UnregisterProc = 79,

    QueryRun = 82,
    RunStatus = 83,

    GetAudioRing = 84,
    AudioRing = 85,
    AudioWrite = 86,

    SubscribeInput = 87,
    InputEvent = 88,
    SetPointerLock = 89,
    SetImeState = 106,
    ClipboardSet = 107,
    ClipboardGet = 108,
    ClipboardClear = 109,
    ClipboardText = 110,
    RegisterWindowLayer = 111,
    ResolveWindowLayer = 112,
    WindowLayer = 113,

    /// Drop only this window's cached android_wlegl buffers, without
    /// destroying the (early, shared) Wayland surface itself.
    ReleaseSurfaceBuffers = 114,
    SetSurfaceStatus = 115,
    /// Ask the host to open the system file picker for the guest.
    FilePickRequest = 116,
    /// The picker finished; `path` is empty when cancelled.
    FilePickResult = 117,

    Ack = 80,

    Shutdown = 90,
    Goodbye = 91,
    VideoDecoderOpen = 92,
    VideoDecoderReady = 93,
    VideoPacket = 94,
    VideoDecodeStatus = 95,
    VideoDecoderFlush = 96,
    VideoDecoderClose = 97,
    VideoDecoderPoll = 98,
    VideoHeldOpen = 101,
    VideoHeldDecode = 102,
    VideoHeldFrame = 103,
    VideoHeldPresent = 104,
    StreamCameraOpen = 118,
    StreamCameraDecode = 119,
    StreamCameraFrame = 120,
    StreamCameraNativeOpen = 121,
    StreamCameraNativeFrame = 122,
    StreamCameraRelease = 123,
    TextMenuState = 124,
    OpenWebUrl = 125,
    GuestNotification = 126,
    TelecomWatch = 127,
    TelecomUpdate = 128,
    TelecomAction = 129,
    GuestPower = 130,
    CreateSurfaceView = 131,
    SetSurfaceViewRect = 132,
    WindowScene = 133,
    PresentYv12 = 134,
    GuestStatusBar = 135,
}

impl MsgKind {
    pub fn from_u8(v: u8) -> Result<Self, ProtoError> {
        use MsgKind::*;
        Ok(match v {
            1 => Hello,
            2 => Welcome,
            3 => Error,
            4 => Ping,
            5 => Pong,
            10 => RunApk,
            11 => RunStarted,
            12 => RegisterProc,
            20 => ListProcs,
            21 => ProcList,
            30 => AllocShmem,
            31 => ShmemAllocd,
            40 => RegisterService,
            41 => ServiceRegistered,
            50 => BinderTransact,
            51 => BinderReply,
            60 => CreateSurface,
            61 => SurfaceCreated,
            62 => PresentFrame,
            63 => PresentDmabuf,
            64 => CreateSubsurface,
            65 => SubsurfaceCreated,
            66 => SetSubsurfacePosition,
            67 => DestroySurface,
            68 => PresentShm,
            69 => SetSurfaceOptions,
            99 => SurfaceGeometry,
            100 => SetWindowState,
            70 => GetProp,
            71 => PropValue,
            72 => SetProp,
            73 => ListProps,
            74 => PropList,
            75 => ListServices,
            76 => ServiceList,
            77 => GuestCall,
            78 => GuestCallReply,
            79 => UnregisterProc,
            82 => QueryRun,
            83 => RunStatus,
            84 => GetAudioRing,
            85 => AudioRing,
            86 => AudioWrite,
            87 => SubscribeInput,
            88 => InputEvent,
            89 => SetPointerLock,
            106 => SetImeState,
            107 => ClipboardSet,
            108 => ClipboardGet,
            109 => ClipboardClear,
            110 => ClipboardText,
            124 => TextMenuState,
            125 => OpenWebUrl,
            126 => GuestNotification,
            127 => TelecomWatch,
            128 => TelecomUpdate,
            129 => TelecomAction,
            130 => GuestPower,
            131 => CreateSurfaceView,
            132 => SetSurfaceViewRect,
            133 => WindowScene,
            134 => PresentYv12,
            135 => GuestStatusBar,
            111 => RegisterWindowLayer,
            112 => ResolveWindowLayer,
            113 => WindowLayer,
            114 => ReleaseSurfaceBuffers,
            115 => SetSurfaceStatus,
            116 => FilePickRequest,
            117 => FilePickResult,
            80 => Ack,
            90 => Shutdown,
            91 => Goodbye,
            92 => VideoDecoderOpen,
            93 => VideoDecoderReady,
            94 => VideoPacket,
            95 => VideoDecodeStatus,
            96 => VideoDecoderFlush,
            97 => VideoDecoderClose,
            98 => VideoDecoderPoll,
            101 => VideoHeldOpen,
            102 => VideoHeldDecode,
            103 => VideoHeldFrame,
            104 => VideoHeldPresent,
            118 => StreamCameraOpen,
            119 => StreamCameraDecode,
            120 => StreamCameraFrame,
            121 => StreamCameraNativeOpen,
            122 => StreamCameraNativeFrame,
            123 => StreamCameraRelease,
            other => return Err(ProtoError::BadKind(other)),
        })
    }
}

/// What kind of peer is on the other end of the socket. Used to decide which
/// messages are legal (e.g. only guests may present frames).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Role {
    Cli = 1,
    Shim = 2,
    Guest = 3,
}

impl Role {
    pub fn from_u8(v: u8) -> Result<Self, ProtoError> {
        Ok(match v {
            1 => Role::Cli,
            2 => Role::Shim,
            3 => Role::Guest,
            other => return Err(ProtoError::BadRole(other)),
        })
    }
}

/// A process tracked by the daemon's supervisor. These are the entries the
/// `pengudroid ps` subcommand prints, and they correspond 1:1 to real host
/// processes visible in `/proc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    /// Host PID of the guest.
    pub pid: i32,
    /// Android package name (e.g. `com.example.app`).
    pub package: String,
    /// Main component being run (e.g. `com.example.app/.MainActivity`).
    pub component: String,
    /// Wayland surface id if the process owns a window, else 0.
    pub surface_id: u32,
}

/// A contact's lifetime. Cancel terminates the entire gesture for the surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TouchPhase {
    Down = 0,
    Motion = 1,
    Up = 2,
    Cancel = 3,
}

impl TryFrom<u8> for TouchPhase {
    type Error = ProtoError;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Down),
            1 => Ok(Self::Motion),
            2 => Ok(Self::Up),
            3 => Ok(Self::Cancel),
            _ => Err(ProtoError::BadKind(value)),
        }
    }
}

/// A pointer, touch or keyboard event forwarded from the compositor.
///
/// Coordinates are in surface pixels, with the origin at the top-left, which is
/// what `MotionEvent` expects.
#[derive(Debug, Clone, PartialEq)]
pub enum InputKind {
    /// A compositor slot is an opaque identifier, not an Android pointer index.
    Touch { phase: TouchPhase, slot: u32, x: f32, y: f32 },
    PointerEnter {
        x: f32,
        y: f32,
    },
    PointerLeave,
    PointerMotion {
        x: f32,
        y: f32,
    },
    /// `button` is a Linux `BTN_*` code (0x110 = left, 0x111 = right).
    PointerButton {
        button: u32,
        pressed: bool,
    },
    /// `axis` is 0 for vertical, 1 for horizontal.
    PointerAxis {
        axis: u8,
        value: f32,
    },
    /// One mouse wheel event, in guest pixels and fractional Android scroll
    /// units (positive right/up). The position is independent of touch motion.
    PointerScroll { x: f32, y: f32, horizontal: f32, vertical: f32 },
    /// `keycode` is a Linux input keycode (`KEY_*`).
    Key {
        keycode: u32,
        pressed: bool,
    },
    /// Relative pointer motion while the pointer is locked to the surface
    /// (mouse-look). There is no position: the cursor does not move.
    PointerRelative {
        dx: f32,
        dy: f32,
    },
    /// Committed Maliit text for the active Android InputConnection.
    CommitText {
        text: String,
    },
    /// Current composing text; replaces, rather than commits, the composition.
    PreeditText {
        text: String,
    },
    /// Finish/reset composition after the input method hides or loses focus.
    FinishComposing,
    /// 0=copy, 1=cut, 2=paste for the focused Android editor.
    ClipboardAction {
        action: u8,
    },
    /// Probe or invoke the Qt host's fallback editor menu.
    TextMenu {
        request: u32,
        action: u8,
    },
    /// Bottom overlap in Qt item coordinates, scaled by the guest to its display.
    ImeGeometry { covered: u32, viewport: u32 },
    /// Actual compositor visibility for a mapped Android window.
    WindowVisibility {
        visible: bool,
        active: bool,
    },
    /// One compositor frame callback: the guest's display clock is paced by
    /// this, not by a free-running timer. `vsync_time_ns` is CLOCK_MONOTONIC,
    /// `interval_ns` the measured compositor frame period.
    Vsync {
        vsync_time_ns: i64,
        interval_ns: i64,
    },
}

impl InputKind {
    fn tag(&self) -> u8 {
        match self {
            InputKind::PointerEnter { .. } => 1,
            InputKind::PointerLeave => 2,
            InputKind::PointerMotion { .. } => 3,
            InputKind::PointerButton { .. } => 4,
            InputKind::PointerAxis { .. } => 5,
            InputKind::Key { .. } => 6,
            InputKind::PointerRelative { .. } => 7,
            InputKind::CommitText { .. } => 8,
            InputKind::PreeditText { .. } => 9,
            InputKind::FinishComposing => 10,
            InputKind::ClipboardAction { .. } => 11,
            InputKind::WindowVisibility { .. } => 12,
            InputKind::Vsync { .. } => 13,
            InputKind::TextMenu { .. } => 14,
            InputKind::ImeGeometry { .. } => 15,
            InputKind::PointerScroll { .. } => 16,
            InputKind::Touch { .. } => 17,
        }
    }
}

/// InputEvent body for Connection::send_frame, which adds the length prefix.
/// Do not use into_frame here: two length words hide the InputEvent tag.
pub fn vsync_input_event(surface_id: u32, vsync_time_ns: i64, interval_ns: i64) -> Vec<u8> {
    let mut encoder = Encoder::new(MsgKind::InputEvent);
    encoder.u32(surface_id);
    encoder.u8(13); // InputKind::Vsync
    encoder.u64(vsync_time_ns as u64);
    encoder.u64(interval_ns as u64);
    encoder.buf
}

pub fn decode_input_kind(body: &[u8]) -> Option<(u32, InputKind)> {
    let mut decoder = Decoder::new(body);
    let kind = decoder.u8().ok()?;
    if MsgKind::from_u8(kind).ok()? != MsgKind::InputEvent {
        return None;
    }
    let surface_id = decoder.u32().ok()?;
    let event = match decoder.u8().ok()? {
        13 => InputKind::Vsync {
            vsync_time_ns: decoder.u64().ok()? as i64,
            interval_ns: decoder.u64().ok()? as i64,
        },
        _ => return None,
    };
    Some((surface_id, event))
}

/// Visible source pixels in allocation coordinates, with exclusive right/bottom.
/// This also matches Android's four-int32 `ARect`/`Rect` coordinate layout.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferCrop {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl BufferCrop {
    /// Full allocation bounds. Dimensions are validated before sampling, not
    /// clamped or inferred from the destination surface or pixel format.
    pub const fn full(width: i32, height: i32) -> Self {
        Self {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        }
    }

    pub fn dimensions(
        self,
        allocation_width: u32,
        allocation_height: u32,
    ) -> Result<(u32, u32), &'static str> {
        if self.left < 0
            || self.top < 0
            || self.right <= self.left
            || self.bottom <= self.top
            || self.right as u32 > allocation_width
            || self.bottom as u32 > allocation_height
        {
            return Err("software frame crop is empty or outside the allocation");
        }
        Ok((
            (self.right - self.left) as u32,
            (self.bottom - self.top) as u32,
        ))
    }
}

/// `SetWindowState` bits: the window is a normal, resizable window when none
/// are set.
pub const WINDOW_MAXIMIZED: u32 = 1 << 0;
/// Fill the output; the compositor hides decorations and expands the surface.
pub const WINDOW_FULLSCREEN: u32 = 1 << 1;
/// Every bit [`Message::SetWindowState`] understands.
pub const WINDOW_STATE_KNOWN: u32 = WINDOW_MAXIMIZED | WINDOW_FULLSCREEN;

/// Every control-plane message.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Hello {
        version: u16,
        role: Role,
        pid: i32,
    },
    Welcome {
        version: u16,
        pid: i32,
    },
    Error {
        code: i32,
        message: String,
    },
    Ping,
    Pong,

    RunApk {
        path: String,
        component: Option<String>,
        args: Vec<String>,
    },
    RunStarted {
        pid: i32,
        package: String,
        surface_id: u32,
    },
    /// Ask the daemon to track a host process as a guest (for `pengudroid ps`).
    RegisterProc {
        pid: i32,
        package: String,
        component: String,
        surface_id: u32,
    },

    ListProcs,
    ProcList {
        procs: Vec<ProcInfo>,
    },

    /// Ask the daemon to allocate an ashmem-compatible region. The resulting
    /// memfd is delivered via `SCM_RIGHTS` alongside the `ShmemAllocd` reply.
    AllocShmem {
        name: String,
        size: u64,
    },
    ShmemAllocd {
        name: String,
        size: u64,
        seam: bool,
    },

    RegisterService {
        name: String,
        iface: String,
    },
    ServiceRegistered {
        handle: u32,
    },

    /// A userspace-broker binder transaction (used when the kernel binder
    /// driver is unavailable).
    BinderTransact {
        handle: u32,
        code: u32,
        flags: u32,
        data: Vec<u8>,
    },
    BinderReply {
        status: i32,
        data: Vec<u8>,
    },

    /// Ask for a Wayland-toplevel-backed surface. The returned shm name can be
    /// mapped to write pixels translated from the guest's framebuffer.
    CreateSurface {
        width: u32,
        height: u32,
        title: String,
    },
    SurfaceCreated {
        surface_id: u32,
        shm_name: String,
        stride: u32,
        size: u64,
        format: u32,
    },
    PresentFrame {
        surface_id: u32,
    },
    /// Ask for a child layer of the surface owned by `parent_pid`.
    ///
    /// This is how a `SurfaceView`'s video output reaches the screen: Android
    /// composites it as a separate layer under the window, and the closest
    /// Wayland equivalent is a `wl_subsurface` positioned inside the parent.
    CreateSubsurface {
        parent_pid: i32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        native_window: u64,
    },
    /// A BLAST-backed SurfaceView, not an independent ViewRoot. Its display
    /// rectangle may differ from the dimensions of the EGL buffer.
    CreateSurfaceView {
        parent: u32,
        control: u32,
        layout: SurfaceViewLayout,
    },
    /// HWUI render bounds in window pixels; all zeroes mean position lost.
    SetSurfaceViewRect {
        surface_id: u32,
        rect: [i32; 4],
    },
    SubsurfaceCreated {
        surface_id: u32,
    },
    /// One bottom-to-top snapshot of the hosted Android windows.
    WindowScene {
        surface_id: u32,
        planes: Vec<WindowPlane>,
    },
    /// Native handle fds followed by a release socket. Ack means forwarded,
    /// not reusable: the renderer holds the socket while sampling the buffer.
    PresentYv12 {
        surface_id: u32,
        width: u32,
        height: u32,
        stride: u32,
        usage: u32,
        alloc_id: u32,
        crop: BufferCrop,
        ints: Vec<i32>,
    },
    /// Associate the native Surface used by HWUI with its real ViewRoot type.
    RegisterWindowLayer {
        native_window: u64,
        root_id: u64,
        window_type: i32,
        visible: bool,
        /// ViewRootImpl.mWinFrame: left, top, right, bottom.
        frame: [i32; 4],
        /// WindowManager.LayoutParams.surfaceInsets.
        surface_insets: [i32; 4],
    },
    ResolveWindowLayer {
        native_window: u64,
        presenter_serial: u64,
    },
    WindowLayer {
        native_window: u64,
        root_id: u64,
        window_type: i32,
        visible: bool,
        frame: [i32; 4],
        surface_insets: [i32; 4],
    },
    SetSubsurfacePosition {
        surface_id: u32,
        x: i32,
        y: i32,
    },
    DestroySurface {
        surface_id: u32,
    },
    ReleaseSurfaceBuffers {
        surface_id: u32,
    },
    /// Replace a surface's contents with the daemon's text placeholder.
    SetSurfaceStatus {
        surface_id: u32,
        status: String,
    },
    /// Open the system file picker. `action` is the Android intent action
    /// (`android.intent.action.OPEN_DOCUMENT`, ...) and `mime` the MIME type.
    /// Replied to with `Ack`; the selection arrives as `FilePickResult` on the
    /// same connection.
    FilePickRequest {
        surface_id: u32,
        action: String,
        mime: String,
    },
    /// The system file picker closed. An empty `path` means cancellation.
    FilePickResult {
        surface_id: u32,
        path: String,
    },
    SetSurfaceOptions {
        surface_id: u32,
        fps_meter: bool,
    },
    /// Ask what a surface is showing. `width`/`height` are the guest's own
    /// buffer (its internal resolution); `display_*` is the size the compositor
    /// currently scales that buffer into, which is what a window resize changes.
    SurfaceGeometry {
        surface_id: u32,
        width: u32,
        height: u32,
        display_width: u32,
        display_height: u32,
    },
    /// Change the window's state. The compositor answers with a `configure`,
    /// which is what actually moves `display_*` in a resize — the guest buffer
    /// keeps its internal resolution either way.
    SetWindowState {
        surface_id: u32,
        state: u32,
    },
    /// Snapshot a CPU buffer (memfd passed out-of-band), never a GPU dma-buf.
    /// `width`/`height` describe the allocation, `stride` is bytes per row, and
    /// `format` is an Android HAL pixel format. Only `crop` is displayed; even
    /// full-frame callers must supply explicit bounds for this submission.
    /// `native_window` identifies the Android root for stale-frame rejection.
    /// `alloc_id` is the independent WLEGL allocation identity (zero for SHM).
    /// `presenter_serial` identifies the EGLSurface, even when Android reuses
    /// the same native_window address for a newer root (zero for legacy SHM).
    PresentShm {
        surface_id: u32,
        width: u32,
        height: u32,
        stride: u32,
        format: u32,
        native_window: u64,
        alloc_id: u32,
        presenter_serial: u64,
        crop: BufferCrop,
    },
    /// Present a dma-buf (fd passed out-of-band) on an existing surface.
    PresentDmabuf {
        surface_id: u32,
        width: u32,
        height: u32,
        stride: u32,
        fourcc: u32,
        modifier: u64,
        offset: u32,
        top_down: bool,
        /// The producer will never write to this allocation again. The receiver
        /// may hold it after Ack; mutable render targets do not have this guarantee.
        immutable: bool,
    },

    /// One hardware decoder per connection, bound to an owned video surface.
    VideoDecoderOpen {
        surface_id: u32,
        codec: String,
        device: String,
        extra: Vec<u8>,
    },
    VideoDecoderReady,
    /// A complete access unit. EOS requires empty data; use Poll to drain.
    VideoPacket {
        pts_us: i64,
        data: Vec<u8>,
        end_of_stream: bool,
    },
    /// Counters are cumulative since Open/Flush. Presented means submitted,
    /// not proof of display; source reuse still waits for compositor release.
    VideoDecodeStatus {
        input_accepted: bool,
        decoded: u64,
        presented: u64,
        end_of_stream: bool,
        blocked: bool,
        last_pts_us: Option<i64>,
    },
    VideoDecoderFlush,
    VideoDecoderClose,
    VideoDecoderPoll,

    /// A hardware decoder whose frames are *held* by the daemon instead of
    /// being shown as they are decoded. The guest's own pipeline (Codec2 →
    /// BufferQueue) keeps deciding when, and whether, each picture is shown;
    /// it names the frame with `VideoHeldPresent` when its buffer is queued.
    /// One per connection, like `VideoDecoderOpen`; `VideoDecoderFlush` and
    /// `VideoDecoderClose` apply to it too.
    VideoHeldOpen {
        codec: String,
        device: String,
        extra: Vec<u8>,
    },
    /// One complete access unit, an empty EOS, or (empty, not EOS) a request
    /// for the next decoded frame only. Answered by `VideoHeldFrame`.
    VideoHeldDecode {
        pts_us: i64,
        data: Vec<u8>,
        end_of_stream: bool,
    },
    /// `frame` is the next decoded frame in output order, announced exactly
    /// once: `(id, pts_us, width, height)`. `drained` means EOS was sent and
    /// no frame is left.
    VideoHeldFrame {
        accepted: bool,
        frame: Option<(u64, i64, u32, u32)>,
        drained: bool,
    },
    /// Show a held frame on a video surface this process owns. A frame the
    /// daemon no longer holds is an error the guest may ignore (it was
    /// evicted because too many newer frames were decoded and never shown).
    VideoHeldPresent {
        frame_id: u64,
        surface_id: u32,
    },
    /// Open an AVC decoder that returns CPU-readable pixels to Codec2.
    StreamCameraOpen {
        width: u16,
        height: u16,
        extra: Vec<u8>,
    },
    /// Submit an access unit, poll (empty), or start draining (empty EOS).
    StreamCameraDecode {
        pts_us: u64,
        keyframe: bool,
        eos: bool,
        data: Vec<u8>,
    },
    /// A frame in output order: `(pts_us, width, height, packed I420)`.
    StreamCameraFrame {
        drained: bool,
        frame: Option<(u64, u16, u16, Vec<u8>)>,
    },
    StreamCameraNativeOpen {
        width: u16,
        height: u16,
        fps: u16,
        extra: Vec<u8>,
        /// Diagnostic only: sample the source EGLImage before exporting it.
        sample_source: bool,
    },
    /// A frame in output order. Descriptor is LE width, height, stride,
    /// HAL format (u32 each), usage (u64), and the native handle's i32 words.
    /// The handle FDs travel separately via SCM_RIGHTS; no pixels or pointers.
    /// `pts_us` is raw backend metadata, not trusted as a Codec2 work ID.
    StreamCameraNativeFrame {
        drained: bool,
        frame: Option<(u64, u64, Vec<u8>)>, // (release ID, pts_us, descriptor)
    },
    /// Release after all GPU access to this frame is complete.
    StreamCameraRelease { id: u64 },

    GetProp {
        name: String,
    },
    PropValue {
        name: String,
        value: Option<String>,
    },
    SetProp {
        name: String,
        value: String,
    },

    /// Every property the daemon holds (answers with one `PropValue` each, in
    /// `PropList` batches).
    ListProps,
    /// One batch of `ListProps` results; `more` is true when another batch follows.
    PropList {
        pairs: Vec<(String, String)>,
        more: bool,
    },

    /// Every service the broker advertises: `(name, interface, handle)`.
    ListServices,
    ServiceList {
        services: Vec<(String, String, u32)>,
    },

    /// Invoke a method on a guest-registered service. The owner receives this
    /// through its own connection; the daemon forwards the reply back to the
    /// caller.
    GuestCall {
        handle: u32,
        code: u32,
        data: Vec<u8>,
        token: u32,
    },
    /// A reply to the oldest outstanding `GuestCall` on this connection.
    GuestCallReply {
        status: i32,
        data: Vec<u8>,
    },

    /// Tell the daemon this process's guest connection is gone.
    UnregisterProc {
        pid: i32,
    },

    /// Query the exit status of a guest launched through `RunApk`.
    QueryRun {
        pid: i32,
    },
    /// Ask for the daemon's shared audio ring; the memfd is attached.
    GetAudioRing,
    AudioRing {
        rate: u32,
        channels: u16,
        size: u32,
    },
    /// Ask the daemon to forward `ring[offset .. offset+len]` to the audio sink.
    AudioWrite {
        offset: u32,
        len: u32,
    },
    /// A guest launched through `RunApk` has exited (`running` false) or is
    /// still alive.
    RunStatus {
        pid: i32,
        running: bool,
        exit_code: i32,
        signal: i32,
    },

    /// Ask the daemon to forward input for a surface on this connection.
    /// The connection then only receives `InputEvent` messages.
    SubscribeInput {
        surface_id: u32,
    },
    /// Pointer/keyboard input for a surface the receiver subscribed to.
    InputEvent {
        surface_id: u32,
        event: InputKind,
    },
    /// Lock (or release) the pointer to a surface the sender owns;
    /// `surface_id == 0` means the sender's surface that has the focus. While
    /// locked the cursor is hidden and motion arrives as `PointerRelative`.
    /// Replied to with `Ack`, or `Error` when the compositor cannot lock.
    SetPointerLock {
        surface_id: u32,
        locked: bool,
    },
    /// Show/hide the host input method after Android text-focus changes.
    SetImeState {
        surface_id: u32,
        visible: bool,
    },
    ClipboardSet {
        surface_id: u32,
        text: String,
    },
    ClipboardGet {
        surface_id: u32,
    },
    ClipboardClear {
        surface_id: u32,
    },
    ClipboardText {
        text: String,
    },
    TextMenuState {
        surface_id: u32,
        request: u32,
        actions: u8,
        /// The guest toolbar's popup, if Android created one.
        toolbar_window: u64,
    },

    /// Hand off an implicit Android web intent to the Qt host.
    OpenWebUrl {
        surface_id: u32,
        url: String,
    },

    /// Local NotificationManager operation from the guest that owns the surface.
    GuestNotification {
        surface_id: u32,
        update: NotificationUpdate,
    },

    /// Dedicated subscription for system call controls. The peer must own an
    /// Android surface; closing this connection retires all of its calls.
    TelecomWatch { surface_id: u32 },
    TelecomUpdate { call: CallUpdate },
    TelecomAction { id: u32, action: CallAction },
    /// Replace the power requirements held by this guest connection.
    /// Non-zero requests are authorized against the guest's loading/root surface.
    GuestPower { surface_id: u32, flags: u8 },
    /// Whether the active Android window wants the host status bar hidden.
    /// Scoped to the root surface and the connection that owns the request.
    GuestStatusBar { surface_id: u32, hidden: bool },

    /// Generic acknowledgement for fire-and-forget requests.
    Ack,

    Shutdown,
    Goodbye,
}

impl Message {
    /// The request form of [`Message::SurfaceGeometry`].
    ///
    /// Request and reply share one variant, so the reply-shaped fields are zero.
    pub fn query_surface_geometry(surface_id: u32) -> Message {
        Message::SurfaceGeometry {
            surface_id,
            width: 0,
            height: 0,
            display_width: 0,
            display_height: 0,
        }
    }

    pub fn kind(&self) -> MsgKind {
        use Message::*;
        match self {
            Hello { .. } => MsgKind::Hello,
            Welcome { .. } => MsgKind::Welcome,
            Error { .. } => MsgKind::Error,
            Ping => MsgKind::Ping,
            Pong => MsgKind::Pong,
            RunApk { .. } => MsgKind::RunApk,
            RunStarted { .. } => MsgKind::RunStarted,
            RegisterProc { .. } => MsgKind::RegisterProc,
            ListProcs => MsgKind::ListProcs,
            ProcList { .. } => MsgKind::ProcList,
            AllocShmem { .. } => MsgKind::AllocShmem,
            ShmemAllocd { .. } => MsgKind::ShmemAllocd,
            RegisterService { .. } => MsgKind::RegisterService,
            ServiceRegistered { .. } => MsgKind::ServiceRegistered,
            BinderTransact { .. } => MsgKind::BinderTransact,
            BinderReply { .. } => MsgKind::BinderReply,
            CreateSurface { .. } => MsgKind::CreateSurface,
            SurfaceCreated { .. } => MsgKind::SurfaceCreated,
            PresentFrame { .. } => MsgKind::PresentFrame,
            CreateSubsurface { .. } => MsgKind::CreateSubsurface,
            CreateSurfaceView { .. } => MsgKind::CreateSurfaceView,
            SetSurfaceViewRect { .. } => MsgKind::SetSurfaceViewRect,
            SubsurfaceCreated { .. } => MsgKind::SubsurfaceCreated,
            WindowScene { .. } => MsgKind::WindowScene,
            PresentYv12 { .. } => MsgKind::PresentYv12,
            RegisterWindowLayer { .. } => MsgKind::RegisterWindowLayer,
            ResolveWindowLayer { .. } => MsgKind::ResolveWindowLayer,
            WindowLayer { .. } => MsgKind::WindowLayer,
            SetSubsurfacePosition { .. } => MsgKind::SetSubsurfacePosition,
            DestroySurface { .. } => MsgKind::DestroySurface,
            ReleaseSurfaceBuffers { .. } => MsgKind::ReleaseSurfaceBuffers,
            SetSurfaceStatus { .. } => MsgKind::SetSurfaceStatus,
            FilePickRequest { .. } => MsgKind::FilePickRequest,
            FilePickResult { .. } => MsgKind::FilePickResult,
            SetSurfaceOptions { .. } => MsgKind::SetSurfaceOptions,
            SurfaceGeometry { .. } => MsgKind::SurfaceGeometry,
            SetWindowState { .. } => MsgKind::SetWindowState,
            PresentDmabuf { .. } => MsgKind::PresentDmabuf,
            PresentShm { .. } => MsgKind::PresentShm,
            VideoDecoderOpen { .. } => MsgKind::VideoDecoderOpen,
            VideoDecoderReady => MsgKind::VideoDecoderReady,
            VideoPacket { .. } => MsgKind::VideoPacket,
            VideoDecodeStatus { .. } => MsgKind::VideoDecodeStatus,
            VideoDecoderFlush => MsgKind::VideoDecoderFlush,
            VideoDecoderClose => MsgKind::VideoDecoderClose,
            VideoDecoderPoll => MsgKind::VideoDecoderPoll,
            VideoHeldOpen { .. } => MsgKind::VideoHeldOpen,
            VideoHeldDecode { .. } => MsgKind::VideoHeldDecode,
            VideoHeldFrame { .. } => MsgKind::VideoHeldFrame,
            VideoHeldPresent { .. } => MsgKind::VideoHeldPresent,
            StreamCameraOpen { .. } => MsgKind::StreamCameraOpen,
            StreamCameraDecode { .. } => MsgKind::StreamCameraDecode,
            StreamCameraFrame { .. } => MsgKind::StreamCameraFrame,
            StreamCameraNativeOpen { .. } => MsgKind::StreamCameraNativeOpen,
            StreamCameraNativeFrame { .. } => MsgKind::StreamCameraNativeFrame,
            StreamCameraRelease { .. } => MsgKind::StreamCameraRelease,
            GetProp { .. } => MsgKind::GetProp,
            PropValue { .. } => MsgKind::PropValue,
            SetProp { .. } => MsgKind::SetProp,
            ListProps => MsgKind::ListProps,
            PropList { .. } => MsgKind::PropList,
            ListServices => MsgKind::ListServices,
            ServiceList { .. } => MsgKind::ServiceList,
            GuestCall { .. } => MsgKind::GuestCall,
            GuestCallReply { .. } => MsgKind::GuestCallReply,
            UnregisterProc { .. } => MsgKind::UnregisterProc,
            QueryRun { .. } => MsgKind::QueryRun,
            RunStatus { .. } => MsgKind::RunStatus,
            GetAudioRing => MsgKind::GetAudioRing,
            AudioRing { .. } => MsgKind::AudioRing,
            AudioWrite { .. } => MsgKind::AudioWrite,
            SubscribeInput { .. } => MsgKind::SubscribeInput,
            InputEvent { .. } => MsgKind::InputEvent,
            SetPointerLock { .. } => MsgKind::SetPointerLock,
            SetImeState { .. } => MsgKind::SetImeState,
            ClipboardSet { .. } => MsgKind::ClipboardSet,
            ClipboardGet { .. } => MsgKind::ClipboardGet,
            ClipboardClear { .. } => MsgKind::ClipboardClear,
            ClipboardText { .. } => MsgKind::ClipboardText,
            TextMenuState { .. } => MsgKind::TextMenuState,
            OpenWebUrl { .. } => MsgKind::OpenWebUrl,
            GuestNotification { .. } => MsgKind::GuestNotification,
            TelecomWatch { .. } => MsgKind::TelecomWatch,
            TelecomUpdate { .. } => MsgKind::TelecomUpdate,
            TelecomAction { .. } => MsgKind::TelecomAction,
            GuestPower { .. } => MsgKind::GuestPower,
            GuestStatusBar { .. } => MsgKind::GuestStatusBar,
            Ack => MsgKind::Ack,
            Shutdown => MsgKind::Shutdown,
            Goodbye => MsgKind::Goodbye,
        }
    }

    /// Encode the full framed message (length prefix included).
    pub fn to_frame(&self) -> Vec<u8> {
        let mut e = Encoder::new(self.kind());
        use Message::*;
        match self {
            Hello { version, role, pid } => {
                e.u16(*version);
                e.u8(*role as u8);
                e.i32(*pid);
            }
            Welcome { version, pid } => {
                e.u16(*version);
                e.i32(*pid);
            }
            Error { code, message } => {
                e.i32(*code);
                e.str(message);
            }
            Ping | Pong | ListProcs | Shutdown | Goodbye | Ack => {}
            ListProps | ListServices => {}
            RunApk {
                path,
                component,
                args,
            } => {
                e.str(path);
                match component {
                    Some(c) => {
                        e.u8(1);
                        e.str(c);
                    }
                    None => e.u8(0),
                }
                e.u32(args.len() as u32);
                for a in args {
                    e.str(a);
                }
            }
            RunStarted {
                pid,
                package,
                surface_id,
            } => {
                e.i32(*pid);
                e.str(package);
                e.u32(*surface_id);
            }
            RegisterProc {
                pid,
                package,
                component,
                surface_id,
            } => {
                e.i32(*pid);
                e.str(package);
                e.str(component);
                e.u32(*surface_id);
            }
            ProcList { procs } => {
                e.u32(procs.len() as u32);
                for p in procs {
                    e.i32(p.pid);
                    e.str(&p.package);
                    e.str(&p.component);
                    e.u32(p.surface_id);
                }
            }
            AllocShmem { name, size } => {
                e.str(name);
                e.u64(*size);
            }
            ShmemAllocd { name, size, seam } => {
                e.str(name);
                e.u64(*size);
                e.u8(if *seam { 1 } else { 0 });
            }
            RegisterService { name, iface } => {
                e.str(name);
                e.str(iface);
            }
            ServiceRegistered { handle } => e.u32(*handle),
            BinderTransact {
                handle,
                code,
                flags,
                data,
            } => {
                e.u32(*handle);
                e.u32(*code);
                e.u32(*flags);
                e.bytes(data);
            }
            BinderReply { status, data } => {
                e.i32(*status);
                e.bytes(data);
            }
            CreateSurface {
                width,
                height,
                title,
            } => {
                e.u32(*width);
                e.u32(*height);
                e.str(title);
            }
            SurfaceCreated {
                surface_id,
                shm_name,
                stride,
                size,
                format,
            } => {
                e.u32(*surface_id);
                e.str(shm_name);
                e.u32(*stride);
                e.u64(*size);
                e.u32(*format);
            }
            PresentFrame { surface_id } => e.u32(*surface_id),
            CreateSubsurface {
                parent_pid,
                x,
                y,
                width,
                height,
                native_window,
            } => {
                e.i32(*parent_pid);
                e.i32(*x);
                e.i32(*y);
                e.u32(*width);
                e.u32(*height);
                e.u64(*native_window);
            }
            CreateSurfaceView { parent, control, layout } => {
                e.u32(*parent);
                e.u32(*control);
                e.i32(layout.sub_layer);
                for value in layout.rect {
                    e.i32(value);
                }
                e.u32(layout.window_root);
            }
            SetSurfaceViewRect { surface_id, rect } => {
                e.u32(*surface_id);
                for edge in rect {
                    e.i32(*edge);
                }
            }
            PresentYv12 { surface_id, width, height, stride, usage, alloc_id, crop, ints } => {
                for value in [surface_id, width, height, stride, usage, alloc_id] {
                    e.u32(*value);
                }
                for edge in [crop.left, crop.top, crop.right, crop.bottom] {
                    e.i32(edge);
                }
                e.u32(ints.len() as u32);
                for word in ints {
                    e.i32(*word);
                }
            }
            WindowScene { surface_id, planes } => {
                e.u32(*surface_id);
                e.u32(planes.len() as u32);
                for plane in planes {
                    e.u32(plane.root);
                    e.u8(plane.opacity);
                }
            }
            SubsurfaceCreated { surface_id } => e.u32(*surface_id),
            RegisterWindowLayer {
                native_window,
                root_id,
                window_type,
                visible,
                frame,
                surface_insets,
            }
            | WindowLayer {
                native_window,
                root_id,
                window_type,
                visible,
                frame,
                surface_insets,
            } => {
                e.u64(*native_window);
                e.u64(*root_id);
                e.i32(*window_type);
                e.u8(u8::from(*visible));
                for value in frame.iter().chain(surface_insets.iter()) {
                    e.i32(*value);
                }
            }
            ResolveWindowLayer {
                native_window,
                presenter_serial,
            } => {
                e.u64(*native_window);
                e.u64(*presenter_serial);
            }
            SetSubsurfacePosition { surface_id, x, y } => {
                e.u32(*surface_id);
                e.i32(*x);
                e.i32(*y);
            }
            DestroySurface { surface_id } => e.u32(*surface_id),
            ReleaseSurfaceBuffers { surface_id } => e.u32(*surface_id),
            SetSurfaceStatus { surface_id, status } => {
                e.u32(*surface_id);
                e.str(status);
            }
            FilePickRequest { surface_id, action, mime } => {
                e.u32(*surface_id);
                e.str(action);
                e.str(mime);
            }
            FilePickResult { surface_id, path } => {
                e.u32(*surface_id);
                e.str(path);
            }
            SetSurfaceOptions {
                surface_id,
                fps_meter,
            } => {
                e.u32(*surface_id);
                e.u8(u8::from(*fps_meter));
            }
            SurfaceGeometry {
                surface_id,
                width,
                height,
                display_width,
                display_height,
            } => {
                e.u32(*surface_id);
                e.u32(*width);
                e.u32(*height);
                e.u32(*display_width);
                e.u32(*display_height);
            }
            SetWindowState { surface_id, state } => {
                e.u32(*surface_id);
                e.u32(*state);
            }
            PresentShm {
                surface_id,
                width,
                height,
                stride,
                format,
                native_window,
                alloc_id,
                presenter_serial,
                crop,
            } => {
                e.u32(*surface_id);
                e.u32(*width);
                e.u32(*height);
                e.u32(*stride);
                e.u32(*format);
                e.u64(*native_window);
                e.u32(*alloc_id);
                e.u64(*presenter_serial);
                e.i32(crop.left);
                e.i32(crop.top);
                e.i32(crop.right);
                e.i32(crop.bottom);
            }
            PresentDmabuf {
                surface_id,
                width,
                height,
                stride,
                fourcc,
                modifier,
                offset,
                top_down,
                immutable,
            } => {
                e.u32(*surface_id);
                e.u32(*width);
                e.u32(*height);
                e.u32(*stride);
                e.u32(*fourcc);
                e.u64(*modifier);
                e.u32(*offset);
                e.u8(u8::from(*top_down));
                e.u8(u8::from(*immutable));
            }
            VideoDecoderOpen {
                surface_id,
                codec,
                device,
                extra,
            } => {
                e.u32(*surface_id);
                e.str(codec);
                e.str(device);
                e.bytes(extra);
            }
            VideoPacket {
                pts_us,
                data,
                end_of_stream,
            } => {
                e.u64(*pts_us as u64);
                e.bytes(data);
                e.u8(u8::from(*end_of_stream));
            }
            VideoDecodeStatus {
                input_accepted,
                decoded,
                presented,
                end_of_stream,
                blocked,
                last_pts_us,
            } => {
                e.u8(u8::from(*input_accepted));
                e.u64(*decoded);
                e.u64(*presented);
                e.u8(u8::from(*end_of_stream));
                e.u8(u8::from(*blocked));
                e.u8(u8::from(last_pts_us.is_some()));
                if let Some(pts) = last_pts_us {
                    e.u64(*pts as u64);
                }
            }
            VideoDecoderReady | VideoDecoderFlush | VideoDecoderClose | VideoDecoderPoll => {}
            VideoHeldOpen {
                codec,
                device,
                extra,
            } => {
                e.str(codec);
                e.str(device);
                e.bytes(extra);
            }
            VideoHeldDecode {
                pts_us,
                data,
                end_of_stream,
            } => {
                e.u64(*pts_us as u64);
                e.bytes(data);
                e.u8(u8::from(*end_of_stream));
            }
            VideoHeldFrame {
                accepted,
                frame,
                drained,
            } => {
                e.u8(u8::from(*accepted));
                e.u8(u8::from(*drained));
                e.u8(u8::from(frame.is_some()));
                if let Some((id, pts_us, width, height)) = frame {
                    e.u64(*id);
                    e.u64(*pts_us as u64);
                    e.u32(*width);
                    e.u32(*height);
                }
            }
            VideoHeldPresent {
                frame_id,
                surface_id,
            } => {
                e.u64(*frame_id);
                e.u32(*surface_id);
            }
            StreamCameraOpen {
                width,
                height,
                extra,
            } => {
                e.u16(*width);
                e.u16(*height);
                e.bytes(extra);
            }
            StreamCameraDecode {
                pts_us,
                keyframe,
                eos,
                data,
            } => {
                e.u64(*pts_us);
                e.u8(u8::from(*keyframe));
                e.u8(u8::from(*eos));
                e.bytes(data);
            }
            StreamCameraFrame { drained, frame } => {
                e.u8(u8::from(*drained));
                e.u8(u8::from(frame.is_some()));
                if let Some((pts, width, height, pixels)) = frame {
                    e.u64(*pts);
                    e.u16(*width);
                    e.u16(*height);
                    e.bytes(pixels);
                }
            }
            StreamCameraNativeOpen { width, height, fps, extra, sample_source } => {
                e.u16(*width);
                e.u16(*height);
                e.u16(*fps);
                e.bytes(extra);
                if *sample_source {
                    e.u8(1);
                }
            }
            StreamCameraNativeFrame { drained, frame } => {
                e.u8(u8::from(*drained));
                e.u8(u8::from(frame.is_some()));
                if let Some((id, pts, descriptor)) = frame {
                    e.u64(*id);
                    e.u64(*pts);
                    e.bytes(descriptor);
                }
            }
            StreamCameraRelease { id } => e.u64(*id),
            GetProp { name } => e.str(name),
            SetProp { name, value } => {
                e.str(name);
                e.str(value);
            }
            PropValue { name, value } => {
                e.str(name);
                match value {
                    Some(v) => {
                        e.u8(1);
                        e.str(v);
                    }
                    None => e.u8(0),
                }
            }
            UnregisterProc { pid } => e.i32(*pid),
            PropList { pairs, more } => {
                e.u32(pairs.len() as u32);
                for (k, v) in pairs {
                    e.str(k);
                    e.str(v);
                }
                e.u8(if *more { 1 } else { 0 });
            }
            ServiceList { services } => {
                e.u32(services.len() as u32);
                for (name, iface, handle) in services {
                    e.str(name);
                    e.str(iface);
                    e.u32(*handle);
                }
            }
            GuestCall {
                handle,
                code,
                data,
                token,
            } => {
                e.u32(*handle);
                e.u32(*code);
                e.bytes(data);
                e.u32(*token);
            }
            GuestCallReply { status, data } => {
                e.i32(*status);
                e.bytes(data);
            }
            QueryRun { pid } => e.i32(*pid),
            RunStatus {
                pid,
                running,
                exit_code,
                signal,
            } => {
                e.i32(*pid);
                e.u8(if *running { 1 } else { 0 });
                e.i32(*exit_code);
                e.i32(*signal);
            }
            GetAudioRing => {}
            AudioRing {
                rate,
                channels,
                size,
            } => {
                e.u32(*rate);
                e.u16(*channels);
                e.u32(*size);
            }
            AudioWrite { offset, len } => {
                e.u32(*offset);
                e.u32(*len);
            }
            SubscribeInput { surface_id } => e.u32(*surface_id),
            SetPointerLock { surface_id, locked } => {
                e.u32(*surface_id);
                e.u8(u8::from(*locked));
            }
            SetImeState {
                surface_id,
                visible,
            } => {
                e.u32(*surface_id);
                e.u8(u8::from(*visible));
            }
            ClipboardSet { surface_id, text } => {
                e.u32(*surface_id);
                e.str(text);
            }
            GuestPower { surface_id, flags } => {
                e.u32(*surface_id);
                e.u8(*flags);
            }
            GuestStatusBar { surface_id, hidden } => {
                e.u32(*surface_id);
                e.u8(u8::from(*hidden));
            }
            TelecomWatch { surface_id } => e.u32(*surface_id),
            TelecomUpdate { call } => call.encode(&mut e),
            TelecomAction { id, action } => {
                e.u32(*id);
                e.u8(*action as u8);
            }
            GuestNotification { surface_id, update } => {
                e.u32(*surface_id);
                update.encode(&mut e);
            }
            OpenWebUrl { surface_id, url } => {
                e.u32(*surface_id);
                e.str(url);
            }
            ClipboardGet { surface_id } | ClipboardClear { surface_id } => e.u32(*surface_id),
            ClipboardText { text } => e.str(text),
            TextMenuState { surface_id, request, actions, toolbar_window } => {
                e.u32(*surface_id);
                e.u32(*request);
                e.u8(*actions);
                e.u64(*toolbar_window);
            }
            InputEvent { surface_id, event } => {
                e.u32(*surface_id);
                e.u8(event.tag());
                match event {
                    InputKind::Touch { phase, slot, x, y } => {
                        e.u8(*phase as u8);
                        e.u32(*slot);
                        e.f32(*x);
                        e.f32(*y);
                    }
                    InputKind::PointerEnter { x, y } | InputKind::PointerMotion { x, y } => {
                        e.f32(*x);
                        e.f32(*y);
                    }
                    InputKind::PointerLeave => {}
                    InputKind::PointerButton { button, pressed } => {
                        e.u32(*button);
                        e.u8(if *pressed { 1 } else { 0 });
                    }
                    InputKind::PointerScroll { x, y, horizontal, vertical } => {
                        e.f32(*x);
                        e.f32(*y);
                        e.f32(*horizontal);
                        e.f32(*vertical);
                    }
                    InputKind::PointerAxis { axis, value } => {
                        e.u8(*axis);
                        e.f32(*value);
                    }
                    InputKind::Key { keycode, pressed } => {
                        e.u32(*keycode);
                        e.u8(if *pressed { 1 } else { 0 });
                    }
                    InputKind::PointerRelative { dx, dy } => {
                        e.f32(*dx);
                        e.f32(*dy);
                    }
                    InputKind::CommitText { text } | InputKind::PreeditText { text } => e.str(text),
                    InputKind::FinishComposing => {}
                    InputKind::ImeGeometry { covered, viewport } => {
                        e.u32(*covered);
                        e.u32(*viewport);
                    }
                    InputKind::ClipboardAction { action } => e.u8(*action),
                    InputKind::TextMenu { request, action } => {
                        e.u32(*request);
                        e.u8(*action);
                    }
                    InputKind::WindowVisibility { active, visible } => {
                        // Legacy receivers only read foreground eligibility.
                        e.u8(u8::from(*active && *visible));
                        if *visible && !*active {
                            e.u8(1);
                        }
                    }
                    InputKind::Vsync {
                        vsync_time_ns,
                        interval_ns,
                    } => {
                        e.u64(*vsync_time_ns as u64);
                        e.u64(*interval_ns as u64);
                    }
                }
            }
        }
        e.into_frame()
    }

    /// Decode a message body (kind byte included, length prefix already
    /// stripped by the framing layer).
    pub fn from_body(body: &[u8]) -> Result<Message, ProtoError> {
        let mut d = Decoder::new(body);
        let kind = MsgKind::from_u8(d.u8()?)?;
        use Message::*;
        use MsgKind as K;
        Ok(match kind {
            K::Hello => Hello {
                version: d.u16()?,
                role: Role::from_u8(d.u8()?)?,
                pid: d.i32()?,
            },
            K::Welcome => Welcome {
                version: d.u16()?,
                pid: d.i32()?,
            },
            K::Error => Error {
                code: d.i32()?,
                message: d.str()?,
            },
            K::Ping => Ping,
            K::Pong => Pong,
            K::RunApk => {
                let path = d.str()?;
                let component = if d.u8()? == 1 { Some(d.str()?) } else { None };
                let n = d.u32()? as usize;
                let mut args = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    args.push(d.str()?);
                }
                RunApk {
                    path,
                    component,
                    args,
                }
            }
            K::RunStarted => RunStarted {
                pid: d.i32()?,
                package: d.str()?,
                surface_id: d.u32()?,
            },
            K::RegisterProc => RegisterProc {
                pid: d.i32()?,
                package: d.str()?,
                component: d.str()?,
                surface_id: d.u32()?,
            },
            K::ListProcs => ListProcs,
            K::ProcList => {
                let n = d.u32()? as usize;
                let mut procs = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    procs.push(ProcInfo {
                        pid: d.i32()?,
                        package: d.str()?,
                        component: d.str()?,
                        surface_id: d.u32()?,
                    });
                }
                ProcList { procs }
            }
            K::AllocShmem => AllocShmem {
                name: d.str()?,
                size: d.u64()?,
            },
            K::ShmemAllocd => ShmemAllocd {
                name: d.str()?,
                size: d.u64()?,
                seam: d.u8()? != 0,
            },
            K::RegisterService => RegisterService {
                name: d.str()?,
                iface: d.str()?,
            },
            K::ServiceRegistered => ServiceRegistered { handle: d.u32()? },
            K::BinderTransact => BinderTransact {
                handle: d.u32()?,
                code: d.u32()?,
                flags: d.u32()?,
                data: d.bytes()?,
            },
            K::BinderReply => BinderReply {
                status: d.i32()?,
                data: d.bytes()?,
            },
            K::CreateSurface => CreateSurface {
                width: d.u32()?,
                height: d.u32()?,
                title: d.str()?,
            },
            K::SurfaceCreated => SurfaceCreated {
                surface_id: d.u32()?,
                shm_name: d.str()?,
                stride: d.u32()?,
                size: d.u64()?,
                format: d.u32()?,
            },
            K::PresentFrame => PresentFrame {
                surface_id: d.u32()?,
            },
            K::CreateSubsurface => CreateSubsurface {
                parent_pid: d.i32()?,
                x: d.i32()?,
                y: d.i32()?,
                width: d.u32()?,
                height: d.u32()?,
                native_window: d.u64()?,
            },
            K::CreateSurfaceView => CreateSurfaceView {
                parent: d.u32()?,
                control: d.u32()?,
                layout: SurfaceViewLayout {
                    sub_layer: d.i32()?,
                    rect: [d.i32()?, d.i32()?, d.i32()?, d.i32()?],
                    window_root: d.u32()?,
                },
            },
            K::SetSurfaceViewRect => SetSurfaceViewRect {
                surface_id: d.u32()?,
                rect: [d.i32()?, d.i32()?, d.i32()?, d.i32()?],
            },
            K::PresentYv12 => {
                let surface_id = d.u32()?;
                let width = d.u32()?;
                let height = d.u32()?;
                let stride = d.u32()?;
                let usage = d.u32()?;
                let alloc_id = d.u32()?;
                let crop = BufferCrop {
                    left: d.i32()?, top: d.i32()?, right: d.i32()?, bottom: d.i32()?,
                };
                let n = d.u32()?;
                if n > 48 {
                    return Err(ProtoError::FrameTooLarge(n.saturating_mul(4)));
                }
                let ints = (0..n).map(|_| d.i32()).collect::<Result<Vec<_>, _>>()?;
                PresentYv12 { surface_id, width, height, stride, usage, alloc_id, crop, ints }
            }
            K::WindowScene => {
                let surface_id = d.u32()?;
                let count = d.u32()?;
                if count as usize > MAX_SCENE_WINDOWS {
                    return Err(ProtoError::FrameTooLarge(count.saturating_mul(5)));
                }
                let mut planes = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    planes.push(WindowPlane { root: d.u32()?, opacity: d.u8()? });
                }
                WindowScene { surface_id, planes }
            }
            K::SubsurfaceCreated => SubsurfaceCreated {
                surface_id: d.u32()?,
            },
            K::RegisterWindowLayer => RegisterWindowLayer {
                native_window: d.u64()?,
                root_id: d.u64()?,
                window_type: d.i32()?,
                visible: d.u8()? != 0,
                frame: [d.i32()?, d.i32()?, d.i32()?, d.i32()?],
                surface_insets: [d.i32()?, d.i32()?, d.i32()?, d.i32()?],
            },
            K::ResolveWindowLayer => ResolveWindowLayer {
                native_window: d.u64()?,
                presenter_serial: d.u64()?,
            },
            K::WindowLayer => WindowLayer {
                native_window: d.u64()?,
                root_id: d.u64()?,
                window_type: d.i32()?,
                visible: d.u8()? != 0,
                frame: [d.i32()?, d.i32()?, d.i32()?, d.i32()?],
                surface_insets: [d.i32()?, d.i32()?, d.i32()?, d.i32()?],
            },
            K::SetSubsurfacePosition => SetSubsurfacePosition {
                surface_id: d.u32()?,
                x: d.i32()?,
                y: d.i32()?,
            },
            K::DestroySurface => DestroySurface {
                surface_id: d.u32()?,
            },
            K::ReleaseSurfaceBuffers => ReleaseSurfaceBuffers {
                surface_id: d.u32()?,
            },
            K::FilePickRequest => FilePickRequest {
                surface_id: d.u32()?,
                action: d.str()?,
                mime: d.str()?,
            },
            K::FilePickResult => FilePickResult {
                surface_id: d.u32()?,
                path: d.str()?,
            },
            K::SetSurfaceStatus => SetSurfaceStatus {
                surface_id: d.u32()?,
                status: d.str()?,
            },
            K::SetSurfaceOptions => SetSurfaceOptions {
                surface_id: d.u32()?,
                fps_meter: d.u8()? != 0,
            },
            K::SurfaceGeometry => SurfaceGeometry {
                surface_id: d.u32()?,
                width: d.u32()?,
                height: d.u32()?,
                display_width: d.u32()?,
                display_height: d.u32()?,
            },
            K::SetWindowState => SetWindowState {
                surface_id: d.u32()?,
                state: d.u32()?,
            },
            K::PresentShm => PresentShm {
                surface_id: d.u32()?,
                width: d.u32()?,
                height: d.u32()?,
                stride: d.u32()?,
                format: d.u32()?,
                native_window: d.u64()?,
                alloc_id: d.u32()?,
                presenter_serial: d.u64()?,
                crop: BufferCrop {
                    left: d.i32()?,
                    top: d.i32()?,
                    right: d.i32()?,
                    bottom: d.i32()?,
                },
            },
            K::PresentDmabuf => PresentDmabuf {
                surface_id: d.u32()?,
                width: d.u32()?,
                height: d.u32()?,
                stride: d.u32()?,
                fourcc: d.u32()?,
                modifier: d.u64()?,
                offset: d.u32()?,
                top_down: d.u8()? != 0,
                immutable: d.u8()? != 0,
            },
            K::VideoDecoderOpen => VideoDecoderOpen {
                surface_id: d.u32()?,
                codec: d.str()?,
                device: d.str()?,
                extra: d.bytes()?.to_vec(),
            },
            K::VideoDecoderReady => VideoDecoderReady,
            K::VideoPacket => VideoPacket {
                pts_us: d.u64()? as i64,
                data: d.bytes()?.to_vec(),
                end_of_stream: d.u8()? != 0,
            },
            K::VideoDecodeStatus => VideoDecodeStatus {
                input_accepted: d.u8()? != 0,
                decoded: d.u64()?,
                presented: d.u64()?,
                end_of_stream: d.u8()? != 0,
                blocked: d.u8()? != 0,
                last_pts_us: if d.u8()? != 0 {
                    Some(d.u64()? as i64)
                } else {
                    None
                },
            },
            K::VideoDecoderFlush => VideoDecoderFlush,
            K::VideoDecoderClose => VideoDecoderClose,
            K::VideoDecoderPoll => VideoDecoderPoll,
            K::StreamCameraOpen => StreamCameraOpen {
                width: d.u16()?,
                height: d.u16()?,
                extra: d.bytes()?,
            },
            K::StreamCameraDecode => StreamCameraDecode {
                pts_us: d.u64()?,
                keyframe: d.u8()? != 0,
                eos: d.u8()? != 0,
                data: d.bytes()?,
            },
            K::StreamCameraFrame => StreamCameraFrame {
                drained: d.u8()? != 0,
                frame: if d.u8()? != 0 {
                    Some((d.u64()?, d.u16()?, d.u16()?, d.bytes()?))
                } else {
                    None
                },
            },
            K::StreamCameraNativeOpen => StreamCameraNativeOpen {
                width: d.u16()?, height: d.u16()?, fps: d.u16()?, extra: d.bytes()?,
                sample_source: d.pos < d.buf.len() && d.u8()? != 0,
            },
            K::StreamCameraNativeFrame => StreamCameraNativeFrame {
                drained: d.u8()? != 0,
                frame: if d.u8()? != 0 { Some((d.u64()?, d.u64()?, d.bytes()?)) } else { None },
            },
            K::StreamCameraRelease => StreamCameraRelease { id: d.u64()? },
            K::VideoHeldOpen => VideoHeldOpen {
                codec: d.str()?,
                device: d.str()?,
                extra: d.bytes()?.to_vec(),
            },
            K::VideoHeldDecode => VideoHeldDecode {
                pts_us: d.u64()? as i64,
                data: d.bytes()?.to_vec(),
                end_of_stream: d.u8()? != 0,
            },
            K::VideoHeldFrame => {
                let (accepted, drained) = (d.u8()? != 0, d.u8()? != 0);
                let frame = if d.u8()? != 0 {
                    Some((d.u64()?, d.u64()? as i64, d.u32()?, d.u32()?))
                } else {
                    None
                };
                VideoHeldFrame {
                    accepted,
                    frame,
                    drained,
                }
            }
            K::VideoHeldPresent => VideoHeldPresent {
                frame_id: d.u64()?,
                surface_id: d.u32()?,
            },
            K::GetProp => GetProp { name: d.str()? },
            K::SetProp => SetProp {
                name: d.str()?,
                value: d.str()?,
            },
            K::PropValue => {
                let name = d.str()?;
                let value = if d.u8()? == 1 { Some(d.str()?) } else { None };
                PropValue { name, value }
            }
            K::Shutdown => Shutdown,
            K::Goodbye => Goodbye,
            K::Ack => Ack,
            K::ListProps => ListProps,
            K::ListServices => ListServices,
            K::UnregisterProc => UnregisterProc { pid: d.i32()? },
            K::PropList => {
                let n = d.u32()? as usize;
                let mut pairs = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    pairs.push((d.str()?, d.str()?));
                }
                PropList {
                    pairs,
                    more: d.u8()? != 0,
                }
            }
            K::ServiceList => {
                let n = d.u32()? as usize;
                let mut services = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    services.push((d.str()?, d.str()?, d.u32()?));
                }
                ServiceList { services }
            }
            K::GuestCall => GuestCall {
                handle: d.u32()?,
                code: d.u32()?,
                data: d.bytes()?,
                token: d.u32()?,
            },
            K::GuestCallReply => GuestCallReply {
                status: d.i32()?,
                data: d.bytes()?,
            },
            K::QueryRun => QueryRun { pid: d.i32()? },
            K::RunStatus => RunStatus {
                pid: d.i32()?,
                running: d.u8()? != 0,
                exit_code: d.i32()?,
                signal: d.i32()?,
            },
            K::GetAudioRing => GetAudioRing,
            K::AudioRing => AudioRing {
                rate: d.u32()?,
                channels: d.u16()?,
                size: d.u32()?,
            },
            K::AudioWrite => AudioWrite {
                offset: d.u32()?,
                len: d.u32()?,
            },
            K::SubscribeInput => SubscribeInput {
                surface_id: d.u32()?,
            },
            K::SetPointerLock => SetPointerLock {
                surface_id: d.u32()?,
                locked: d.u8()? != 0,
            },
            K::SetImeState => SetImeState {
                surface_id: d.u32()?,
                visible: d.u8()? != 0,
            },
            K::ClipboardSet => ClipboardSet {
                surface_id: d.u32()?,
                text: d.str()?,
            },
            K::ClipboardGet => ClipboardGet {
                surface_id: d.u32()?,
            },
            K::ClipboardClear => ClipboardClear {
                surface_id: d.u32()?,
            },
            K::ClipboardText => ClipboardText { text: d.str()? },
            K::GuestPower => GuestPower { surface_id: d.u32()?, flags: d.u8()? },
            K::GuestStatusBar => {
                let surface_id = d.u32()?;
                let hidden = match d.u8()? {
                    0 => false,
                    1 => true,
                    value => return Err(ProtoError::BadBool(value)),
                };
                GuestStatusBar { surface_id, hidden }
            }
            K::TelecomWatch => TelecomWatch { surface_id: d.u32()? },
            K::TelecomUpdate => TelecomUpdate { call: CallUpdate::decode(&mut d)? },
            K::TelecomAction => TelecomAction {
                id: d.u32()?,
                action: CallAction::try_from(d.u8()?)?,
            },
            K::GuestNotification => GuestNotification {
                surface_id: d.u32()?,
                update: NotificationUpdate::decode(&mut d)?,
            },
            K::OpenWebUrl => OpenWebUrl {
                surface_id: d.u32()?,
                url: d.str()?,
            },
            K::TextMenuState => TextMenuState {
                surface_id: d.u32()?,
                request: d.u32()?,
                actions: d.u8()?,
                toolbar_window: d.u64()?,
            },
            K::InputEvent => {
                let surface_id = d.u32()?;
                let event = match d.u8()? {
                    1 => InputKind::PointerEnter {
                        x: d.f32()?,
                        y: d.f32()?,
                    },
                    2 => InputKind::PointerLeave,
                    3 => InputKind::PointerMotion {
                        x: d.f32()?,
                        y: d.f32()?,
                    },
                    4 => InputKind::PointerButton {
                        button: d.u32()?,
                        pressed: d.u8()? != 0,
                    },
                    5 => InputKind::PointerAxis {
                        axis: d.u8()?,
                        value: d.f32()?,
                    },
                    6 => InputKind::Key {
                        keycode: d.u32()?,
                        pressed: d.u8()? != 0,
                    },
                    7 => InputKind::PointerRelative {
                        dx: d.f32()?,
                        dy: d.f32()?,
                    },
                    8 => InputKind::CommitText { text: d.str()? },
                    9 => InputKind::PreeditText { text: d.str()? },
                    10 => InputKind::FinishComposing,
                    11 => InputKind::ClipboardAction { action: d.u8()? },
                    14 => InputKind::TextMenu { request: d.u32()?, action: d.u8()? },
                    15 => InputKind::ImeGeometry { covered: d.u32()?, viewport: d.u32()? },
                    17 => InputKind::Touch {
                        phase: TouchPhase::try_from(d.u8()?)?,
                        slot: d.u32()?,
                        x: d.f32()?,
                        y: d.f32()?,
                    },
                    16 => InputKind::PointerScroll {
                        x: d.f32()?, y: d.f32()?, horizontal: d.f32()?, vertical: d.f32()?,
                    },
                    12 => {
                        let active = d.u8()? != 0;
                        let visible = active || (d.pos < d.buf.len() && d.u8()? != 0);
                        InputKind::WindowVisibility { visible, active }
                    }
                    13 => InputKind::Vsync {
                        vsync_time_ns: d.u64()? as i64,
                        interval_ns: d.u64()? as i64,
                    },
                    other => return Err(ProtoError::BadKind(other)),
                };
                InputEvent { surface_id, event }
            }
        })
    }
}

/// Little-endian message encoder. Body only; call [`Encoder::into_frame`] to
/// add the length prefix.
#[derive(Default)]
pub struct Encoder {
    buf: Vec<u8>,
}

impl Encoder {
    pub fn new(kind: MsgKind) -> Self {
        let mut e = Encoder {
            buf: Vec::with_capacity(64),
        };
        e.buf.push(kind as u8);
        e
    }

    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.buf.extend_from_slice(b);
    }
    pub fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }

    pub fn body(&self) -> &[u8] {
        &self.buf
    }

    /// Produce `[u32 len][body]`.
    pub fn into_frame(self) -> Vec<u8> {
        let body = self.buf;
        let mut frame = Vec::with_capacity(body.len() + 4);
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(&body);
        frame
    }
}

/// Bounds-checked little-endian decoder.
pub struct Decoder<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Decoder<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Decoder { buf, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], ProtoError> {
        let end = self.pos.checked_add(n).ok_or(ProtoError::Truncated)?;
        if end > self.buf.len() {
            return Err(ProtoError::Truncated);
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    pub fn u8(&mut self) -> Result<u8, ProtoError> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> Result<u16, ProtoError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    pub fn u32(&mut self) -> Result<u32, ProtoError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Result<u64, ProtoError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn i32(&mut self) -> Result<i32, ProtoError> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn f32(&mut self) -> Result<f32, ProtoError> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn bytes(&mut self) -> Result<Vec<u8>, ProtoError> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    pub fn str(&mut self) -> Result<String, ProtoError> {
        let b = self.bytes()?;
        String::from_utf8(b).map_err(|_| ProtoError::BadUtf8)
    }
}

pub const MAX_GUEST_CALLS: usize = 4;
pub const MAX_CALL_NAME_BYTES: usize = 512;

/// Values from Aurora's Call.Call1 status property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CallState {
    Disconnected = 1,
    Dialing = 2,
    Ringing = 3,
    Rejecting = 4,
    Accepting = 5,
    Active = 6,
    Held = 7,
}

impl TryFrom<u8> for CallState {
    type Error = ProtoError;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Ok(match value {
            1 => Self::Disconnected, 2 => Self::Dialing, 3 => Self::Ringing,
            4 => Self::Rejecting, 5 => Self::Accepting, 6 => Self::Active, 7 => Self::Held,
            other => return Err(ProtoError::BadKind(other)),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CallAction {
    Answer = 1,
    End = 2,
    Hold = 3,
    Resume = 4,
}

impl TryFrom<u8> for CallAction {
    type Error = ProtoError;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Ok(match value {
            1 => Self::Answer, 2 => Self::End, 3 => Self::Hold, 4 => Self::Resume,
            other => return Err(ProtoError::BadKind(other)),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallUpdate {
    pub id: u32,
    pub state: CallState,
    pub incoming: bool,
    pub holdable: bool,
    /// Display only: never a dial command or a URI for redial.
    pub name: String,
}

impl CallUpdate {
    pub fn disconnected(id: u32) -> Self {
        Self { id, state: CallState::Disconnected, incoming: false, holdable: false, name: String::new() }
    }

    pub fn is_valid(&self) -> bool {
        self.id != 0 && self.name.len() <= MAX_CALL_NAME_BYTES
            && !self.name.chars().any(char::is_control)
            && (self.state != CallState::Ringing || self.incoming)
    }

    pub fn encode(&self, e: &mut Encoder) {
        e.u32(self.id);
        e.u8(self.state as u8);
        e.u8(u8::from(self.incoming));
        e.u8(u8::from(self.holdable));
        e.str(&self.name);
    }

    fn decode(d: &mut Decoder<'_>) -> Result<Self, ProtoError> {
        Ok(Self {
            id: d.u32()?, state: CallState::try_from(d.u8()?)?,
            incoming: d.u8()? != 0, holdable: d.u8()? != 0, name: d.str()?,
        })
    }
}

pub const MAX_NOTIFICATION_TAG_BYTES: usize = 1024;
pub const MAX_NOTIFICATION_TITLE_BYTES: usize = 512;
pub const MAX_NOTIFICATION_BODY_BYTES: usize = 4096;

pub const NOTIFICATION_PRIVATE: u8 = 0;
pub const NOTIFICATION_PUBLIC: u8 = 1;
pub const NOTIFICATION_SECRET: u8 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationKey {
    pub id: i32,
    /// Android distinguishes a null tag from the empty tag.
    pub tag: Option<String>,
}

impl NotificationKey {
    fn encode(&self, e: &mut Encoder) {
        e.i32(self.id);
        e.u8(u8::from(self.tag.is_some()));
        if let Some(tag) = &self.tag {
            e.str(tag);
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Result<Self, ProtoError> {
        let id = d.i32()?;
        let tag = match d.u8()? {
            0 => None,
            1 => Some(d.str()?),
            other => return Err(ProtoError::BadKind(other)),
        };
        Ok(Self { id, tag })
    }

    fn is_valid(&self) -> bool {
        self.tag.as_ref().is_none_or(|tag| tag.len() <= MAX_NOTIFICATION_TAG_BYTES && !tag.contains('\0'))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationUpdate {
    Post {
        key: NotificationKey,
        title: String,
        body: String,
        visibility: u8,
        silent: bool,
    },
    Cancel(NotificationKey),
    CancelAll,
}

impl NotificationUpdate {
    pub fn encode(&self, e: &mut Encoder) {
        match self {
            Self::Post { key, title, body, visibility, silent } => {
                e.u8(0);
                key.encode(e);
                e.str(title);
                e.str(body);
                e.u8(*visibility);
                e.u8(u8::from(*silent));
            }
            Self::Cancel(key) => {
                e.u8(1);
                key.encode(e);
            }
            Self::CancelAll => e.u8(2),
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Result<Self, ProtoError> {
        Ok(match d.u8()? {
            0 => Self::Post {
                key: NotificationKey::decode(d)?,
                title: d.str()?,
                body: d.str()?,
                visibility: d.u8()?,
                silent: d.u8()? != 0,
            },
            1 => Self::Cancel(NotificationKey::decode(d)?),
            2 => Self::CancelAll,
            other => return Err(ProtoError::BadKind(other)),
        })
    }

    pub fn is_valid(&self) -> bool {
        match self {
            Self::Post { key, title, body, visibility, .. } => key.is_valid()
                && *visibility <= NOTIFICATION_SECRET
                && title.len() <= MAX_NOTIFICATION_TITLE_BYTES
                && body.len() <= MAX_NOTIFICATION_BODY_BYTES
                && !title.contains('\0')
                && !body.contains('\0')
                && (*visibility != NOTIFICATION_SECRET || (title.is_empty() && body.is_empty())),
            Self::Cancel(key) => key.is_valid(),
            Self::CancelAll => true,
        }
    }
}

pub mod package_query;

/// Well-known ABI constants that PenguDroid must speak.
pub mod abi {
    use crate::Ioctl;

    /// `BINDER_WRITE_READ` = `_IOWR('b', 1, struct binder_write_read)`.
    /// struct size is 48 bytes on 64-bit.
    pub const BINDER_WRITE_READ: Ioctl = 0xC030_6201;
    /// `BINDER_VERSION` = `_IOWR('b', 9, struct binder_version)` (4-byte struct).
    pub const BINDER_VERSION: Ioctl = 0xC004_6209;
    /// `BINDER_SET_CONTEXT_MGR` = `_IOW('b', 7, int)`.
    pub const BINDER_SET_CONTEXT_MGR: Ioctl = 0x4004_6207;

    /// Primary kernel binder device nodes, in probe order.
    pub const BINDER_DEVICES: &[&str] = &[
        "/dev/binderfs/binder",
        "/dev/binder",
        "/dev/binderfs/binder0",
    ];

    /// ashmem ioctls (kept for ABI completeness; the shim maps these to
    /// `memfd_create` + seals instead of the legacy ashmem driver).
    pub const ASHMEM_SET_NAME: Ioctl = 0x4010_6101;
    pub const ASHMEM_SET_SIZE: Ioctl = 0x4008_6103;
    pub const ASHMEM_GET_SIZE: Ioctl = 0x8008_6104;
    pub const ASHMEM_PIN: Ioctl = 0x4008_6107;
    pub const ASHMEM_UNPIN: Ioctl = 0x4008_6108;

    /// `PROT_EXEC`-safe sealing we apply to emulate ashmem's pin semantics.
    pub const F_SEAL_SHRINK_MASK: u32 = 0x0002;
    pub const F_SEAL_GROW_MASK: u32 = 0x0004;
    pub const F_SEAL_WRITE_MASK: u32 = 0x0008;
    pub const F_SEAL_SEAL_MASK: u32 = 0x0010;

    /// DRM fourcc for `ARGB8888` = `'A','R','2','4'`-style little-endian.
    pub const WL_DRM_FORMAT_ARGB8888: u32 = 0x3432_5241;
    /// The Android `HAL_PIXEL_FORMAT_RGBA_8888` value.
    pub const ANDROID_RGBA_8888: u32 = 1;
    /// PresentShm carries a linear native/gralloc fd, not a CPU memfd image.
    pub const NATIVE_FD_FLAG: u32 = 0x8000_0000;
    /// PresentShm fd count: the native handle holds all its fds, not just one.
    /// Next comes `native_handle_ints` (u32 count + int32 words), matching the
    /// wire format `android_wlegl.create_handle` expects.
    pub const WLEGL_FD_FLAG: u32 = 0x4000_0000;
    /// HAL_PIXEL_FORMAT_BGRA_8888, the format android_wlegl/gralloc speaks.
    pub const HAL_BGRA_8888: i32 = 5;
    /// GRALLOC_USAGE_SW_READ_OFTEN|SW_WRITE_OFTEN|HW_TEXTURE|HW_RENDER.
    pub const GRALLOC_USAGE_LINEAR_TEXTURE: i32 = 0x303;

    /// Android 17 (API 37) runtime identity.
    pub const ANDROID_API_LEVEL: i32 = 37;
    pub const ANDROID_RELEASE: &str = "17";

    #[cfg(target_arch = "x86_64")]
    pub const HOST_RUNTIME_ARCH: &str = "x86_64";
    #[cfg(target_arch = "aarch64")]
    pub const HOST_RUNTIME_ARCH: &str = "arm64";
    #[cfg(target_arch = "arm")]
    pub const HOST_RUNTIME_ARCH: &str = "arm";
    #[cfg(target_arch = "x86_64")]
    pub const HOST_CPU_ABI: &str = "x86_64";
    #[cfg(target_arch = "aarch64")]
    pub const HOST_CPU_ABI: &str = "arm64-v8a";
    #[cfg(target_arch = "arm")]
    pub const HOST_CPU_ABI: &str = "armeabi-v7a";
    #[cfg(target_arch = "arm")]
    pub const HOST_CPU_ABI64: &str = "";
    #[cfg(not(target_arch = "arm"))]
    pub const HOST_CPU_ABI64: &str = HOST_CPU_ABI;
    #[cfg(target_arch = "arm")]
    pub const HOST_CPU_ABI32: &str = HOST_CPU_ABI;
    #[cfg(not(target_arch = "arm"))]
    pub const HOST_CPU_ABI32: &str = "";

    /// Guard generic overrides against changing an already validated platform
    /// identity. `current` must come from the raw property store, not its
    /// appcompat view. Protected properties may only be written identically;
    /// an absent protected property (including an appcompat alias) stays absent.
    ///
    /// Trusted defaults/image ingestion validate the platform separately before
    /// using this guard. Application target-SDK metadata is not platform identity.
    pub fn validate_platform_property_override(
        name: &str,
        value: &str,
        current: Option<&str>,
    ) -> Result<(), String> {
        let mut base = name;
        while let Some(unwrapped) = base.strip_prefix("ro.appcompat_override.") {
            base = unwrapped;
        }
        let protected = base.starts_with("ro.build.version.")
            || base.starts_with("ro.product.cpu.")
            || matches!(base, "ro.build.fingerprint" | "ro.system.build.fingerprint")
            || pengudroid_device::is_protected_profile_key(base);
        if protected && current != Some(value) {
            return Err(format!(
                "immutable Android {ANDROID_RELEASE} / API {ANDROID_API_LEVEL} {HOST_RUNTIME_ARCH} platform property {name}: current {current:?}, requested {value:?}"
            ));
        }
        Ok(())
    }
}

/// `ioctl` request numbers are `unsigned long` on Linux.
pub type Ioctl = std::os::raw::c_ulong;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    Truncated,
    BadKind(u8),
    BadRole(u8),
    BadBool(u8),
    BadUtf8,
    FrameTooLarge(u32),
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProtoError::Truncated => write!(f, "message truncated"),
            ProtoError::BadKind(k) => write!(f, "unknown message kind {k}"),
            ProtoError::BadRole(r) => write!(f, "unknown role {r}"),
            ProtoError::BadBool(b) => write!(f, "invalid boolean {b}"),
            ProtoError::BadUtf8 => write!(f, "string field was not valid UTF-8"),
            ProtoError::FrameTooLarge(n) => write!(f, "frame of {n} bytes exceeds limit"),
        }
    }
}

impl std::error::Error for ProtoError {}

/// Where the daemon's control socket lives. An explicit PENGUDROID_SOCKET
/// isolates a broker without replacing XDG_RUNTIME_DIR: PipeWire and Wayland
/// must still see the real desktop session. Without it retain the runtime-dir
/// and per-uid /tmp fallback used by existing installations.
pub fn default_socket_path() -> std::path::PathBuf {
    socket_path(
        std::env::var_os("PENGUDROID_SOCKET").as_deref(),
        std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
        uid(),
    )
}

/// The XKB keymap of the desktop's keyboard, written by the daemon next to its
/// socket whenever the compositor sends one. A guest builds its Android
/// `KeyCharacterMap` from it, so keys type the user's layout (Turkish `ı`,
/// AltGr symbols) through the ordinary key path.
pub fn keymap_path() -> std::path::PathBuf {
    default_socket_path().with_extension("keymap")
}

fn socket_path(
    explicit: Option<&std::ffi::OsStr>,
    runtime: Option<&std::ffi::OsStr>,
    uid: u32,
) -> std::path::PathBuf {
    if let Some(path) = explicit.filter(|s| !s.is_empty()) {
        return std::path::PathBuf::from(path);
    }
    if let Some(dir) = runtime.filter(|s| !s.is_empty()) {
        return std::path::PathBuf::from(dir).join("pengudroid/daemon.sock");
    }
    std::path::PathBuf::from(format!("/tmp/pengudroid-{uid}/daemon.sock"))
}

/// Current effective uid, read via `std` metadata (no `unsafe`, no `libc`
/// dependency in this crate).
fn uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self")
        .map(|m| m.uid())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(m: Message) {
        let frame = m.to_frame();
        let len = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
        assert_eq!(len, frame.len() - 4, "length prefix must match body");
        let decoded = Message::from_body(&frame[4..]).unwrap();
        assert_eq!(m, decoded);
    }

    #[test]
    fn touch_preserves_slot_phase_and_coordinates() {
        for phase in [TouchPhase::Down, TouchPhase::Motion, TouchPhase::Up, TouchPhase::Cancel] {
            roundtrip(Message::InputEvent {
                surface_id: 7,
                event: InputKind::Touch { phase, slot: 0xf000_0001, x: 0.125, y: 911.75 },
            });
        }
        assert!(TouchPhase::try_from(4).is_err());
    }

    #[test]
    fn wheel_preserves_fractional_axes_and_location() {
        roundtrip(Message::InputEvent {
            surface_id: 3,
            event: InputKind::PointerScroll {
                x: 243.5, y: 911.75, horizontal: -0.5, vertical: 1.25,
            },
        });
    }

    #[test]
    fn maliit_text_events_roundtrip_without_pointer_packing() {
        for event in [
            InputKind::CommitText { text: "123".into() },
            InputKind::PreeditText {
                text: " composing ".into(),
            },
            InputKind::FinishComposing,
            InputKind::ImeGeometry { covered: 0, viewport: 1200 },
            InputKind::ImeGeometry { covered: 385, viewport: 1200 },
            InputKind::WindowVisibility { visible: true, active: true },
            InputKind::WindowVisibility { visible: true, active: false },
            InputKind::WindowVisibility { visible: false, active: false },
        ] {
            roundtrip(Message::InputEvent {
                surface_id: 7,
                event,
            });
        }
    }

    #[test]
    fn text_menu_roundtrips_actions_and_popup_identity() {
        roundtrip(Message::InputEvent {
            surface_id: 7,
            event: InputKind::TextMenu { request: u32::MAX, action: TEXT_MENU_PASTE },
        });
        roundtrip(Message::TextMenuState {
            surface_id: 7,
            request: u32::MAX,
            actions: text_menu_flag(TEXT_MENU_PASTE) | text_menu_flag(TEXT_MENU_SELECT_ALL),
            toolbar_window: 0x7f_0123_4567,
        });
        assert_eq!(text_menu_flag(TEXT_MENU_PROBE), 0);
        assert_eq!(text_menu_flag(TEXT_MENU_PASTE), 4);
    }

    #[test]
    fn guest_status_bar_roundtrips_both_transitions() {
        for hidden in [false, true] {
            roundtrip(Message::GuestStatusBar { surface_id: 7, hidden });
        }
        assert!(Message::from_body(&[MsgKind::GuestStatusBar as u8, 7, 0, 0, 0, 2]).is_err());
    }

    #[test]
    fn guest_power_roundtrips_independent_cpu_and_display_bits() {
        for flags in [0, POWER_PARTIAL_WAKE_LOCK, POWER_KEEP_SCREEN_ON, POWER_MASK] {
            roundtrip(Message::GuestPower { surface_id: 7, flags });
        }
    }

    #[test]
    fn telecom_lifecycle_messages_roundtrip() {
        roundtrip(Message::TelecomWatch { surface_id: 7 });
        let call = CallUpdate {
            id: 8, state: CallState::Ringing, incoming: true, holdable: false, name: "Тест 🐧".into(),
        };
        assert!(call.is_valid());
        assert!(!CallUpdate { incoming: false, ..call.clone() }.is_valid());
        assert!(!CallUpdate { name: "bad\0name".into(), ..call.clone() }.is_valid());
        roundtrip(Message::TelecomUpdate { call });
        roundtrip(Message::TelecomUpdate { call: CallUpdate::disconnected(8) });
        roundtrip(Message::TelecomAction { id: 8, action: CallAction::Answer });
        assert!(CallAction::try_from(0).is_err());
    }

    #[test]
    fn notifications_roundtrip_with_distinct_tags_and_bounded_content() {
        for tag in [None, Some(String::new()), Some("💬".into())] {
            let key = NotificationKey { id: -7, tag };
            for update in [
                NotificationUpdate::Post {
                    key: key.clone(),
                    title: "Заголовок".into(),
                    body: "<body> 🐧".into(),
                    visibility: NOTIFICATION_PRIVATE,
                    silent: true,
                },
                NotificationUpdate::Cancel(key),
                NotificationUpdate::CancelAll,
            ] {
                assert!(update.is_valid());
                roundtrip(Message::GuestNotification { surface_id: 17, update });
            }
        }
        let key = NotificationKey { id: 1, tag: None };
        assert!(!NotificationUpdate::Post {
            key: key.clone(), title: "secret".into(), body: "".into(),
            visibility: NOTIFICATION_SECRET, silent: true,
        }.is_valid());
        assert!(!NotificationUpdate::Post {
            key, title: "".into(), body: "a".repeat(MAX_NOTIFICATION_BODY_BYTES + 1),
            visibility: NOTIFICATION_PUBLIC, silent: false,
        }.is_valid());
    }

    #[test]
    fn web_url_roundtrips_and_excludes_non_browser_schemes() {
        let url = "HTTPS://example.org/путь?q=%2F#test";
        assert!(is_web_url(url));
        assert!(is_web_url("http://[::1]:8080/"));
        roundtrip(Message::OpenWebUrl { surface_id: 7, url: url.into() });
        for invalid in [
            "file:///tmp/pengudroid",
            "intent://example.org",
            "javascript:alert(1)",
            "mailto:me@example.org",
            "//example.org",
            "https:/example.org",
            "https:///example.org",
            "https://?q=1",
            "https://example.org/\0",
            "https://example.org/ x",
            "https://example.org\\path",
        ] {
            assert!(!is_web_url(invalid), "{invalid:?}");
        }
        assert!(!is_web_url(&format!("https://example.org/{}", "x".repeat(MAX_WEB_URL_BYTES))));
    }

    #[test]
    fn platform_identity_is_android_17_api_37() {
        assert_eq!(abi::ANDROID_API_LEVEL, 37);
        assert_eq!(abi::ANDROID_RELEASE, "17");
    }

    #[test]
    fn platform_contract_rejects_identity_changes_but_accepts_identical_values() {
        for (name, current, replacement) in [
            ("ro.build.version.sdk", "37", "33"),
            ("ro.build.version.release", "17", "13"),
            ("ro.build.version.sdk_full", "37.1", "37.0"),
            ("ro.build.version.release_or_codename", "17", "16"),
            ("ro.build.version.release_or_preview_display", "17", "16"),
            ("ro.build.version.codename", "REL", "OldCodename"),
            ("ro.build.fingerprint", "current-image", "old-image"),
            ("ro.system.build.fingerprint", "current-image", "old-image"),
            ("ro.product.cpu.abi", "x86_64", "x86"),
            ("ro.product.cpu.abi2", "", "x86"),
            ("ro.product.cpu.abilist", "x86_64", "x86_64,x86"),
            ("ro.product.cpu.abilist64", "x86_64", "arm64-v8a"),
            ("ro.product.cpu.abilist32", "", "x86"),
        ] {
            let error = abi::validate_platform_property_override(name, replacement, Some(current))
                .unwrap_err();
            assert!(error.contains(name), "{error}");
            assert!(error.contains("immutable"), "{error}");
            assert!(abi::validate_platform_property_override(name, current, Some(current)).is_ok());
            assert!(abi::validate_platform_property_override(name, current, None).is_err());
            for prefix in [
                "ro.appcompat_override.",
                "ro.appcompat_override.ro.appcompat_override.",
            ] {
                let alias = format!("{prefix}{name}");
                assert!(
                    abi::validate_platform_property_override(&alias, replacement, None).is_err()
                );
                assert!(abi::validate_platform_property_override(&alias, current, None).is_err());
            }
        }
    }

    #[test]
    fn platform_contract_leaves_application_metadata_and_other_properties_writable() {
        for name in [
            "pengudroid.app.target_sdk",
            "ro.app.target_sdk",
            "debug.stagefright.c2-poolmask",
            "persist.pengu.compat_probe",
            "ro.appcompat_override.persist.pengu.compat_probe",
        ] {
            assert!(abi::validate_platform_property_override(name, "33", None).is_ok());
            assert!(abi::validate_platform_property_override(name, "33", Some("37")).is_ok());
        }
    }

    #[test]
    fn hardware_video_commands_preserve_timestamps_configuration_and_status() {
        roundtrip(Message::VideoDecoderOpen {
            surface_id: 42,
            codec: "h264".into(),
            device: "/dev/dri/renderD128".into(),
            extra: vec![0, 1, 0, 255],
        });
        roundtrip(Message::VideoDecoderReady);
        for pts_us in [i64::MIN, -123456, 0, i64::MAX] {
            roundtrip(Message::VideoPacket {
                pts_us,
                data: vec![0, 0, 1, 0x65],
                end_of_stream: false,
            });
            roundtrip(Message::VideoDecodeStatus {
                input_accepted: true,
                decoded: 9,
                presented: 7,
                end_of_stream: false,
                blocked: true,
                last_pts_us: Some(pts_us),
            });
        }
        roundtrip(Message::VideoPacket {
            pts_us: 0,
            data: vec![],
            end_of_stream: true,
        });
        roundtrip(Message::VideoDecodeStatus {
            input_accepted: false,
            decoded: 0,
            presented: 0,
            end_of_stream: true,
            blocked: false,
            last_pts_us: None,
        });
        roundtrip(Message::VideoDecoderFlush);
        roundtrip(Message::VideoDecoderClose);
        roundtrip(Message::VideoDecoderPoll);
        roundtrip(Message::VideoHeldOpen {
            codec: "h264".into(),
            device: "/dev/dri/renderD128".into(),
            extra: vec![],
        });
        roundtrip(Message::VideoHeldDecode {
            pts_us: -5,
            data: vec![0, 0, 1, 0x65],
            end_of_stream: false,
        });
        roundtrip(Message::VideoHeldDecode {
            pts_us: 0,
            data: vec![],
            end_of_stream: true,
        });
        roundtrip(Message::VideoHeldFrame {
            accepted: true,
            frame: Some((u64::MAX, i64::MIN, 1920, 1080)),
            drained: false,
        });
        roundtrip(Message::VideoHeldFrame {
            accepted: false,
            frame: None,
            drained: true,
        });
        roundtrip(Message::VideoHeldPresent {
            frame_id: 7,
            surface_id: 4,
        });
    }

    #[test]
    fn streamcamera_native_protocol_roundtrips_open_frame_and_release() {
        for sample_source in [false, true] {
            roundtrip(Message::StreamCameraNativeOpen {
                width: 320, height: 192, fps: 25, extra: vec![], sample_source,
            });
        }
        roundtrip(Message::StreamCameraNativeFrame { drained: false, frame: Some((7, 40_000, vec![1; 32])) });
        roundtrip(Message::StreamCameraNativeFrame { drained: true, frame: None });
        roundtrip(Message::StreamCameraRelease { id: 7 });
    }

    #[test]
    fn streamcamera_video_protocol_roundtrips_frames_and_eos() {
        roundtrip(Message::StreamCameraOpen {
            width: 3,
            height: 3,
            extra: vec![0, 0, 1, 0x67],
        });
        roundtrip(Message::StreamCameraDecode {
            pts_us: 1 << 41,
            keyframe: true,
            eos: false,
            data: vec![0, 0, 1, 0x65],
        });
        roundtrip(Message::StreamCameraDecode {
            pts_us: 0,
            keyframe: false,
            eos: true,
            data: vec![],
        });
        roundtrip(Message::StreamCameraFrame {
            drained: false,
            frame: Some((1 << 41, 3, 3, vec![8; 17])),
        });
        roundtrip(Message::StreamCameraFrame {
            drained: true,
            frame: None,
        });
    }

    #[test]
    fn explicit_control_socket_preserves_the_host_runtime_contract() {
        use std::ffi::OsStr;
        assert_eq!(
            socket_path(
                Some(OsStr::new("/tmp/private/daemon.sock")),
                Some(OsStr::new("/run/user/1000")),
                1000
            ),
            std::path::PathBuf::from("/tmp/private/daemon.sock")
        );
        assert_eq!(
            socket_path(
                Some(OsStr::new("")),
                Some(OsStr::new("/run/user/1000")),
                1000
            ),
            std::path::PathBuf::from("/run/user/1000/pengudroid/daemon.sock")
        );
        assert_eq!(
            socket_path(None, None, 1000),
            std::path::PathBuf::from("/tmp/pengudroid-1000/daemon.sock")
        );
    }

    #[test]
    fn roundtrip_simple() {
        roundtrip(Message::Ping);
        roundtrip(Message::Shutdown);
        roundtrip(Message::Hello {
            version: PROTO_VERSION,
            role: Role::Guest,
            pid: 4242,
        });
    }

    #[test]
    fn software_frame_crop_roundtrip_and_v2_body_rejection() {
        for crop in [
            BufferCrop::full(512, 240),
            BufferCrop::full(426, 240),
            BufferCrop {
                left: 3,
                top: 5,
                right: 129,
                bottom: 117,
            },
            BufferCrop {
                left: i32::MIN,
                top: -1,
                right: i32::MAX,
                bottom: 0,
            },
        ] {
            let message = Message::PresentShm {
                surface_id: 4,
                width: 512,
                height: 240,
                stride: 512,
                format: 0x3231_5659,
                native_window: 0x1234,
                alloc_id: 77,
                presenter_serial: 9,
                crop,
            };
            roundtrip(message.clone());
            let frame = message.to_frame();
            // A v2 PresentShm body ended after the original five u32 fields.
            assert!(matches!(
                Message::from_body(&frame[4..4 + 1 + 5 * 4]),
                Err(ProtoError::Truncated)
            ));
            for missing in 1..=20 {
                assert!(matches!(
                    Message::from_body(&frame[4..frame.len() - missing]),
                    Err(ProtoError::Truncated)
                ));
            }
        }
    }

    #[test]
    fn software_crop_bounds_are_checked_before_subtraction() {
        assert_eq!(
            BufferCrop::full(426, 240).dimensions(512, 240),
            Ok((426, 240))
        );
        assert_eq!(
            BufferCrop {
                left: 3,
                top: 5,
                right: 129,
                bottom: 117
            }
            .dimensions(512, 240),
            Ok((126, 112))
        );
        for crop in [
            BufferCrop {
                left: -1,
                top: 0,
                right: 4,
                bottom: 4,
            },
            BufferCrop {
                left: 0,
                top: -1,
                right: 4,
                bottom: 4,
            },
            BufferCrop {
                left: 4,
                top: 0,
                right: 4,
                bottom: 4,
            },
            BufferCrop {
                left: 0,
                top: 4,
                right: 4,
                bottom: 4,
            },
            BufferCrop {
                left: 3,
                top: 0,
                right: 2,
                bottom: 4,
            },
            BufferCrop {
                left: 0,
                top: 3,
                right: 4,
                bottom: 2,
            },
            BufferCrop::full(5, 4),
            BufferCrop::full(4, 5),
            BufferCrop {
                left: i32::MIN,
                top: 0,
                right: i32::MAX,
                bottom: 4,
            },
            BufferCrop::full(i32::MAX, i32::MAX),
        ] {
            assert!(crop.dimensions(4, 4).is_err(), "accepted {crop:?}");
        }
    }

    #[test]
    fn roundtrip_complex() {
        roundtrip(Message::PresentShm {
            surface_id: 4,
            width: 426,
            height: 240,
            stride: 852,
            format: 4,
            native_window: 0x1234,
            alloc_id: 0,
            presenter_serial: 0,
            crop: BufferCrop::full(426, 240),
        });
        roundtrip(Message::SetSurfaceOptions {
            surface_id: 4,
            fps_meter: true,
        });
        roundtrip(Message::SetSurfaceOptions {
            surface_id: 4,
            fps_meter: false,
        });
        roundtrip(Message::SetSurfaceStatus {
            surface_id: 4,
            status: "ART CRASH: SIGSEGV (11)".into(),
        });
        roundtrip(Message::RegisterWindowLayer {
            native_window: 0x1234_5678,
            root_id: 77,
            window_type: 1000,
            visible: true,
            frame: [-60, -60, 780, 1660],
            surface_insets: [60, 60, 60, 60],
        });
        roundtrip(Message::ResolveWindowLayer {
            native_window: 0x1234_5678,
            presenter_serial: 42,
        });
        roundtrip(Message::WindowLayer {
            native_window: 0x1234_5678,
            root_id: 77,
            window_type: 1,
            visible: false,
            frame: [0, 0, 720, 1600],
            surface_insets: [0, 0, 0, 0],
        });
        roundtrip(Message::PresentYv12 {
            surface_id: 7, width: 736, height: 1280, stride: 736, usage: 0x133,
            alloc_id: 4, crop: BufferCrop::full(720, 1280), ints: vec![-1, 0, i32::MAX],
        });
        roundtrip(Message::WindowScene {
            surface_id: 7,
            planes: vec![
                WindowPlane { root: 91, opacity: 0 },
                WindowPlane { root: 0, opacity: 255 },
                WindowPlane { root: 37, opacity: 128 },
            ],
        });
        roundtrip(Message::SetSurfaceViewRect {
            surface_id: 14,
            rect: [-60, 127, 1000, 2047],
        });
        roundtrip(Message::CreateSurfaceView {
            parent: 1,
            control: 51,
            layout: SurfaceViewLayout {
                sub_layer: -2,
                rect: [-8, 24, 1080, 2460],
                window_root: 0x8456_1234,
            },
        });
        roundtrip(Message::CreateSubsurface {
            parent_pid: 42,
            x: -2,
            y: 9,
            width: 640,
            height: 360,
            native_window: 0x1234_5678,
        });
        roundtrip(Message::SurfaceGeometry {
            surface_id: 4,
            width: 720,
            height: 1280,
            display_width: 1600,
            display_height: 900,
        });
        for state in [0, WINDOW_MAXIMIZED, WINDOW_FULLSCREEN, WINDOW_STATE_KNOWN] {
            roundtrip(Message::SetWindowState {
                surface_id: 9,
                state,
            });
        }
        roundtrip(Message::SetPointerLock {
            surface_id: 4,
            locked: true,
        });
        roundtrip(Message::SetPointerLock {
            surface_id: 4,
            locked: false,
        });
        roundtrip(Message::InputEvent {
            surface_id: 4,
            event: InputKind::PointerRelative {
                dx: -3.5,
                dy: 12.25,
            },
        });

        roundtrip(Message::RunApk {
            path: "/tmp/app.apk".into(),
            component: Some("com.x/.Main".into()),
            args: vec!["a".into(), "b".into()],
        });
        roundtrip(Message::ProcList {
            procs: vec![ProcInfo {
                pid: 7,
                package: "com.x".into(),
                component: "com.x/.Main".into(),
                surface_id: 3,
            }],
        });
        roundtrip(Message::BinderTransact {
            handle: 1,
            code: 2,
            flags: 3,
            data: vec![1, 2, 3, 4],
        });
    }

    #[test]
    fn dmabuf_snapshot_roundtrip() {
        for immutable in [false, true] {
            roundtrip(Message::PresentDmabuf {
                surface_id: 1,
                width: 320,
                height: 200,
                stride: 1280,
                fourcc: 0x3432_4241,
                modifier: 0x0102_0304_0506_0708,
                offset: 4096,
                top_down: true,
                immutable,
            });
        }
    }

    #[test]
    fn roundtrip_status_messages() {
        roundtrip(Message::ListProps);
        roundtrip(Message::ListServices);
        roundtrip(Message::PropList {
            pairs: vec![(
                "ro.build.version.sdk".into(),
                abi::ANDROID_API_LEVEL.to_string(),
            )],
            more: true,
        });
        roundtrip(Message::ServiceList {
            services: vec![("activity".into(), "android.app.IActivityManager".into(), 1)],
        });
        roundtrip(Message::UnregisterProc { pid: 99 });
        roundtrip(Message::QueryRun { pid: 12 });
        roundtrip(Message::RunStatus {
            pid: 12,
            running: false,
            exit_code: 0,
            signal: 9,
        });
        roundtrip(Message::GuestCall {
            handle: 3,
            code: 7,
            data: vec![9, 8],
            token: 11,
        });
        roundtrip(Message::GuestCallReply {
            status: -38,
            data: vec![],
        });
    }

    #[test]
    fn decode_rejects_truncation() {
        let frame = Message::RunApk {
            path: "x".into(),
            component: None,
            args: vec![],
        }
        .to_frame();
        assert!(Message::from_body(&frame[4..frame.len() - 2]).is_err());
    }

    #[test]
    fn bad_kind_is_rejected() {
        assert_eq!(Message::from_body(&[0xFF]), Err(ProtoError::BadKind(0xFF)));
    }
}
