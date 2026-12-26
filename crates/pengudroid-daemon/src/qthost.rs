//! The Qt/Silica host link: an alternative presentation path for Aurora.
//!
//! When `PENGUDROID_QT_HOST=1`, the daemon keeps every broker responsibility
//! (binder, audio, surfaces, input routing) but no longer owns the visible
//! Wayland window for guest surfaces. A Qt application ("the Qt host") owns
//! the window instead: it receives each guest frame as the Android native
//! handle (fds + int words) over this link, imports it as an EGLImage in its
//! own scene-graph context, and displays it full-screen. Input events travel
//! the opposite direction and are injected into the same input queue the
//! Wayland `wl_touch`/`wl_pointer`/`wl_keyboard` handlers feed.
//!
//! The wire protocol is deliberately small and independent of
//! `pengudroid-proto`: the Qt host is a C++/QML application and should not have
//! to reimplement the full broker protocol. Frames use the same framing as the
//! main socket (u32 little-endian length prefix + body, fds passed as
//! SCM_RIGHTS ancillary data attached to the same sendmsg), so the C++ side
//! only needs one small framing helper.
//!
//! Tags (first body byte):
//!   daemon -> host:
//!     0x01 HELLO    { u16 proto }
//!     0x02 STATUS   { u32 surface, u8 is_error, u16 len, text }
//!     0x03 FRAME    { u32 surface, u32 width, u32 height, u32 stride,
//!                     u32 format, u32 usage, u32 alloc_id, u8 cpu,
//!                     i16 crop_l, i16 crop_t, i16 crop_r, i16 crop_b,
//!                     u16 int_count, i32 ints[..] } + fds
//!     0x10 DMABUF_FRAME { u32 frame_id, u32 surface, u32 width, u32 height,
//!                         u32 stride, u32 fourcc, u32 offset, u64 modifier,
//!                         u8 top_down } + one fd (immutable single-plane RGB)
//!     0x04 SURFACE_CLOSED { u32 surface }
//!     0x05 SHUTDOWN { }
//!     0x06 FILE_PICK   { u32 surface, u16 action_len, u16 mime_len, action, mime }
//!     0x07 IME_SHOW    { u32 surface }
//!     0x08 IME_HIDE    { u32 surface }
//!     0x09 SURFACE_LAYOUT { u32 surface, u32 parent, i32 x, i32 y, u32 w, u32 h }
//!     0x11 SURFACE_ORDER { u32 surface, i32 sub_layer, u32 control, [u32 window_root] }
//!     0x12 WINDOW_SCENE { u32 activity, (u32 window_root, u8 opacity)* }
//!     0x0a TEXT_MENU_STATE { u32 surface, u32 request, u8 actions, u32 toolbar_surface }
//!     0x0b CLIPBOARD { u32 request, u8 operation, utf8 text to end of frame }
//!   host -> daemon:
//!     0x81 READY    { u16 proto }
//!     0x8e DMABUF_RESULT { u32 frame_id, u8 result }
//!     0x8f IME_GEOMETRY { u32 surface, u32 covered, u32 viewport }
//!     0x90 WHEEL { u32 surface, f32 x, f32 y, f32 horizontal, f32 vertical }
//!          (0=imported, 1=failed, 2=discarded)
//!     0x82 TOUCH    { u32 surface, u8 phase, u32 slot, f32 x, f32 y }
//!                   (x/y are local to the Qt item; the daemon scales them
//!                   from its display size to the guest buffer size)
//!     0x83 KEY      { u32 surface, u32 linux_keycode, u8 pressed }
//!     0x84 TEXT     { u32 surface, u8 kind, u16 len, text }
//!                   kind 0=commit, 1=preedit, 2=finish composing, 3=key
//!                   (`text` = the key's text; the Qt key code follows as i32)
//!     0x85 GEOMETRY { u32 surface, u32 width, u32 height }
//!     0x86 VSYNC    { }
//!     0x87 CLOSE_REQUEST { u32 surface }
//!     0x88 VISIBILITY    { u32 surface, u8 active, [u8 still_visible] }
//!     0x8a TEXT_MENU_ACTION { u32 surface, u32 request, u8 action }
//!     0x8b CLIPBOARD_REPLY { u32 request, u8 ok, utf8 text to end of frame }
//!
//! `stride` is bytes per row for CPU frames (`cpu = 1`, one fd, HAL pixel
//! format, rows already cropped top-first) and pixels per row for gralloc
//! frames (`cpu = 0`, the full native handle as fds + int words, exactly what
//! `PresentShm` with `WLEGL_FD_FLAG` carries).

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::io;
use std::os::fd::RawFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::Thread;
use std::time::Duration;

use pengudroid_socket::{Connection, Listener};

use crate::{debug, info, warn};

pub const PROTO_VERSION: u16 = 2;
const DMABUF_PROTOCOL_VERSION: u16 = 2;
const MAX_PENDING_DMABUF: usize = 16;
const DMABUF_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
pub const DMABUF_UNAVAILABLE: &str = "Qt host dma-buf import unavailable; use SHM";

const TAG_HELLO: u8 = 0x01;
const TAG_STATUS: u8 = 0x02;
const TAG_FRAME: u8 = 0x03;
const TAG_SURFACE_CLOSED: u8 = 0x04;
const TAG_SHUTDOWN: u8 = 0x05;
/// Ask the host to open the system file picker.
/// `0x06 { u32 surface, u16 action_len, u16 mime_len, action, mime }`
const TAG_FILE_PICK: u8 = 0x06;
/// Show / hide the on-screen keyboard for a guest surface.
const TAG_IME_SHOW: u8 = 0x07;
const TAG_IME_HIDE: u8 = 0x08;
/// An Android popup/subsurface appeared or moved: the host composites it as
/// its own layer at this position (guest display coordinates).
const TAG_SURFACE_LAYOUT: u8 = 0x09;
const TAG_TEXT_MENU_STATE: u8 = 0x0a;
const TAG_CLIPBOARD: u8 = 0x0b;
/// `0x0c { UTF-8 web URL }`; the packet length delimits the URL.
const TAG_OPEN_WEB_URL: u8 = 0x0c;
/// `0x0d { i32 verified guest pid, NotificationUpdate }`
const TAG_NOTIFICATION: u8 = 0x0d;
const TAG_TELECOM_UPDATE: u8 = 0x0e;
const TAG_POWER_STATE: u8 = 0x0f;
const TAG_DMABUF_FRAME: u8 = 0x10;
const TAG_SURFACE_ORDER: u8 = 0x11;
const TAG_WINDOW_SCENE: u8 = 0x12;
const TAG_STATUS_BAR: u8 = 0x14;
// Same header as FRAME, last descriptor is a lease, not part of the handle.
const TAG_YV12_FRAME: u8 = 0x13;
const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;

const TAG_READY: u8 = 0x81;
const TAG_TOUCH: u8 = 0x82;
const TAG_KEY: u8 = 0x83;
const TAG_TEXT: u8 = 0x84;
const TAG_GEOMETRY: u8 = 0x85;
const TAG_VSYNC: u8 = 0x86;
const TAG_CLOSE_REQUEST: u8 = 0x87;
const TAG_VISIBILITY: u8 = 0x88;
/// The picker finished. `0x89 { u32 surface, u8 cancelled, u16 len, path }`.
const TAG_FILE_PICKED: u8 = 0x89;
const TAG_TEXT_MENU_ACTION: u8 = 0x8a;
const TAG_CLIPBOARD_REPLY: u8 = 0x8b;
const TAG_TELECOM_READY: u8 = 0x8c;
const TAG_TELECOM_ACTION: u8 = 0x8d;
const TAG_DMABUF_RESULT: u8 = 0x8e;
const TAG_IME_GEOMETRY: u8 = 0x8f;
const TAG_WHEEL: u8 = 0x90;

pub(crate) enum ClipboardOp<'a> {
    Set(&'a str),
    Get,
    Clear,
}

/// Touch phases, mirrored on the C++ side.
pub const TOUCH_DOWN: u8 = pengudroid_proto::TouchPhase::Down as u8;
pub const TOUCH_MOTION: u8 = pengudroid_proto::TouchPhase::Motion as u8;
pub const TOUCH_UP: u8 = pengudroid_proto::TouchPhase::Up as u8;
pub const TOUCH_CANCEL: u8 = pengudroid_proto::TouchPhase::Cancel as u8;

/// Text kinds: 0 = commit, 1 = preedit, 2 = finish composing.
pub const TEXT_COMMIT: u8 = 0;
pub const TEXT_PREEDIT: u8 = 1;
pub const TEXT_FINISH: u8 = 2;
/// A key press: `text` carries the typed text (may be empty), followed by
/// the Qt key code as an `i32`.
pub const TEXT_KEY: u8 = 3;

/// One event received from the Qt host, applied by the daemon's main loop.
#[derive(Debug, Clone)]
pub enum HostEvent {
    Ready {
        version: u16,
    },
    Touch {
        surface_id: u32,
        phase: u8,
        slot: u32,
        x: f32,
        y: f32,
    },
    Wheel {
        surface_id: u32,
        x: f32,
        y: f32,
        horizontal: f32,
        vertical: f32,
    },
    Key {
        surface_id: u32,
        keycode: u32,
        pressed: bool,
    },
    Text {
        surface_id: u32,
        kind: u8,
        text: String,
        /// Qt key code for `TEXT_KEY`, otherwise 0.
        key: i32,
    },
    ImeGeometry {
        surface_id: u32,
        covered: u32,
        viewport: u32,
    },
    Geometry {
        surface_id: u32,
        width: u32,
        height: u32,
    },
    Vsync,
    CloseRequest {
        surface_id: u32,
    },
    Visibility {
        surface_id: u32,
        active: bool,
        visible: bool,
    },
    TextMenuAction {
        surface_id: u32,
        request: u32,
        action: u8,
    },
    TelecomAction { pid: i32, id: u32, action: pengudroid_proto::CallAction },
    /// The system file picker closed. `path` is empty when cancelled.
    FilePicked {
        surface_id: u32,
        cancelled: bool,
        path: String,
    },
}

/// A guest frame handed to the Qt host for display.
///
/// `fds` are raw descriptors owned by the caller: `send_frame` duplicates them
/// into the socket at `sendmsg` time, so they may be closed as soon as the
/// call returns.
#[derive(Debug, Clone)]
pub struct HostFrame<'a> {
    pub surface_id: u32,
    pub width: u32,
    pub height: u32,
    /// Bytes per row (`cpu = 1`) or pixels per row (`cpu = 0`).
    pub stride: u32,
    pub format: u32,
    pub usage: u32,
    pub alloc_id: u32,
    pub cpu: bool,
    pub crop: (i16, i16, i16, i16),
    pub ints: &'a [i32],
    pub fds: &'a [RawFd],
}

/// An immutable single-plane DMA-BUF, synchronized by its producer.
#[derive(Debug)]
pub struct HostDmabufFrame {
    pub surface_id: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub fourcc: u32,
    pub offset: u32,
    pub modifier: u64,
    pub top_down: bool,
}

impl HostDmabufFrame {
    fn encode(&self, id: u32) -> Vec<u8> {
        let mut body = Vec::with_capacity(38);
        body.push(TAG_DMABUF_FRAME);
        for value in [
            id, self.surface_id, self.width, self.height, self.stride, self.fourcc, self.offset,
        ] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        body.extend_from_slice(&self.modifier.to_le_bytes());
        body.push(u8::from(self.top_down));
        body
    }

    fn valid(&self) -> bool {
        let max = i32::MAX as u32;
        self.surface_id != 0
            && (1..=max).contains(&self.width)
            && (1..=max).contains(&self.height)
            && (1..=max).contains(&self.stride)
            && self.offset <= max
            && self.fourcc != 0
    }
}

type DmabufFormat = (u32, u64);

struct PendingDmabuf {
    surface_id: u32,
    format: DmabufFormat,
    probe: Option<std::sync::mpsc::Sender<u8>>,
}

#[derive(Default)]
struct DmabufLink {
    enabled: bool,
    next_id: u32,
    pending: std::collections::HashMap<u32, PendingDmabuf>,
    imported: std::collections::HashSet<DmabufFormat>,
}

pub struct DmabufSubmission(Option<std::sync::mpsc::Receiver<u8>>);

impl DmabufSubmission {
    /// Wait only on the first import of a format/modifier, outside the
    /// graphics lock. This lets a static single-swap guest fall back too.
    pub fn check_first_import(self) -> Result<(), String> {
        let Some(probe) = self.0 else {
            return Ok(());
        };
        match probe.recv_timeout(DMABUF_PROBE_TIMEOUT) {
            Ok(0 | 2) => Ok(()),
            Ok(_) => Err(DMABUF_UNAVAILABLE.into()),
            Err(_) => Err("Qt host did not report the first dma-buf import in time".into()),
        }
    }
}

/// The keyboard as implemented by the presentation host.
///
/// The daemon tells the host to show or hide its keyboard and receives the
/// typed text over the same link as every other host event; nothing here
/// knows how the host produces the keyboard. Events queued for this backend
/// are claimed by [`QtImeBackend::take_events`] before the generic
/// `apply_qt_host_event` path ever sees them.
pub struct QtImeBackend {
    link: Arc<QtHostLink>,
    visible: bool,
    surface: u32,
}

impl QtImeBackend {
    pub fn new(link: Arc<QtHostLink>) -> Self {
        Self {
            link,
            visible: false,
            surface: 0,
        }
    }
}

impl crate::ime::ImeBackend for QtImeBackend {
    fn set_visible(&mut self, visible: bool) -> Result<(), String> {
        if visible {
            // Explicit show requests must reach the platform input method,
            // even if its previous visibility notification is still in flight.
            self.link.send_ime_show(self.surface)?;
        } else if !visible && self.visible {
            let _ = self.link.send_ime_hide(self.surface);
        }
        self.visible = visible;
        Ok(())
    }

    fn is_visible(&self) -> bool {
        self.visible
    }

    fn take_events(&mut self) -> Vec<crate::ime::ImeEvent> {
        // Text events arrive through the link's queue; the daemon main loop
        // routes them with `take_ime_events` right before draining the rest.
        let events = std::mem::take(&mut *IME_EVENTS.lock().unwrap_or_else(|e| e.into_inner()));
        if events
            .iter()
            .any(|e| matches!(e, crate::ime::ImeEvent::FinishComposing))
        {
            self.visible = false;
        }
        events
    }
}

/// Text events pulled out of the host link by [`take_ime_events`].
static IME_EVENTS: Mutex<Vec<crate::ime::ImeEvent>> = Mutex::new(Vec::new());

/// Split the IME text events out of the host's event stream so they are fed
/// to the guest as keyboard input rather than through the generic handler.
pub fn take_ime_events(events: &mut Vec<HostEvent>) {
    let mut sink = IME_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    events.retain(|event| match event {
        HostEvent::Text { kind, text, key, .. } => {
            match *kind {
                TEXT_COMMIT => sink.push(crate::ime::ImeEvent::Commit(text.clone())),
                TEXT_PREEDIT => sink.push(crate::ime::ImeEvent::Preedit(text.clone())),
                TEXT_FINISH => sink.push(crate::ime::ImeEvent::FinishComposing),
                TEXT_KEY => sink.push(crate::ime::ImeEvent::Key {
                    key: *key,
                    text: text.clone(),
                }),
                _ => return true,
            }
            false
        }
        _ => true,
    });
}

type ClipboardReply = Result<String, String>;

#[derive(Default)]
struct ClipboardRequests {
    next_id: AtomicU32,
    pending: Mutex<HashMap<u32, mpsc::SyncSender<ClipboardReply>>>,
}

/// The link between the daemon and the Qt host application.
///
/// The listener thread accepts one connection at a time (the Qt host
/// reconnects after a restart). Sending happens from whatever thread presents
/// a guest frame; receiving pushes events into a queue drained by the daemon's
/// main loop.
pub struct QtHostLink {
    path: PathBuf,
    writer: Mutex<Option<Connection>>,
    events: Mutex<VecDeque<HostEvent>>,
    dispatcher: OnceLock<Thread>,
    clipboard: ClipboardRequests,
    telecom_ready: AtomicBool,
    // Take after the writer lock when both are needed.
    dmabuf: Mutex<DmabufLink>,
    // Take this before the writer lock so a newly connected host gets the latest state.
    power_state: Mutex<u8>,
}

impl QtHostLink {
    /// Is the Qt host mode requested for this daemon?
    pub fn requested() -> bool {
        std::env::var("PENGUDROID_QT_HOST")
            .map(|v| {
                let v = v.trim();
                v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
            })
            .unwrap_or(false)
    }

    /// Where the daemon should listen for the Qt host.
    pub fn socket_path() -> PathBuf {
        if let Some(path) = std::env::var_os("PENGUDROID_QT_HOST_SOCK") {
            if !path.is_empty() {
                return PathBuf::from(path);
            }
        }
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        runtime.join("pengudroid-qt-host.sock")
    }

    /// Bind the listener and start serving. `None` when the mode is off.
    pub fn start() -> Option<Arc<QtHostLink>> {
        if !Self::requested() {
            return None;
        }
        let path = Self::socket_path();
        let listener = match Listener::bind_or_abstract(&path) {
            Ok(l) => l,
            Err(e) => {
                warn!(
                    "cannot bind the Qt host socket {}: {e}; PENGUDROID_QT_HOST ignored",
                    path.display()
                );
                return None;
            }
        };
        info!(
            "Qt host mode: waiting for the Silica host on {}",
            listener.display_path().display()
        );
        let link = Arc::new(QtHostLink {
            path,
            writer: Mutex::new(None),
            events: Mutex::new(VecDeque::new()),
            dispatcher: OnceLock::new(),
            clipboard: ClipboardRequests::default(),
            telecom_ready: AtomicBool::new(false),
            dmabuf: Mutex::default(),
            power_state: Mutex::new(0),
        });
        let accept_link = Arc::clone(&link);
        std::thread::Builder::new()
            .name("qt-host-accept".into())
            .spawn(move || accept_loop(accept_link, listener))
            .expect("spawn qt-host accept thread");
        Some(link)
    }

    #[cfg(all(test, feature = "wayland"))]
    pub(crate) fn test_pair() -> (Arc<Self>, Connection) {
        let (writer, reader) = std::os::unix::net::UnixStream::pair().unwrap();
        let link = Arc::new(Self {
            path: PathBuf::from("qt-test"),
            writer: Mutex::new(Some(Connection::from_stream(writer))),
            events: Mutex::new(VecDeque::new()),
            dispatcher: OnceLock::new(),
            clipboard: ClipboardRequests::default(),
            telecom_ready: AtomicBool::new(false),
            dmabuf: Mutex::default(),
            power_state: Mutex::new(0),
        });
        let reader = Connection::from_stream(reader);
        reader.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        (link, reader)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn is_connected(&self) -> bool {
        self.writer.lock().unwrap().is_some()
    }

    /// Forward one guest frame. Dropped with a warning when the host is not
    /// connected: the guest keeps rendering and a later frame succeeds.
    pub fn send_frame(&self, frame: &HostFrame<'_>) -> Result<(), String> {
        self.send_tagged_frame(TAG_FRAME, frame)
    }

    pub fn send_yv12(&self, frame: &HostFrame<'_>) -> Result<(), String> {
        self.send_tagged_frame(TAG_YV12_FRAME, frame)
    }

    fn send_tagged_frame(&self, tag: u8, frame: &HostFrame<'_>) -> Result<(), String> {
        let guard = self.writer.lock().unwrap();
        let Some(conn) = guard.as_ref() else {
            return Err("Qt host is not connected".into());
        };
        let mut body = Vec::with_capacity(40 + frame.ints.len() * 4);
        body.push(tag);
        body.extend_from_slice(&frame.surface_id.to_le_bytes());
        body.extend_from_slice(&frame.width.to_le_bytes());
        body.extend_from_slice(&frame.height.to_le_bytes());
        body.extend_from_slice(&frame.stride.to_le_bytes());
        body.extend_from_slice(&frame.format.to_le_bytes());
        body.extend_from_slice(&frame.usage.to_le_bytes());
        body.extend_from_slice(&frame.alloc_id.to_le_bytes());
        body.push(u8::from(frame.cpu));
        body.extend_from_slice(&frame.crop.0.to_le_bytes());
        body.extend_from_slice(&frame.crop.1.to_le_bytes());
        body.extend_from_slice(&frame.crop.2.to_le_bytes());
        body.extend_from_slice(&frame.crop.3.to_le_bytes());
        body.extend_from_slice(&(frame.ints.len() as u16).to_le_bytes());
        for word in frame.ints {
            body.extend_from_slice(&word.to_le_bytes());
        }
        conn.send_frame(&body, frame.fds)
            .map_err(|e| format!("Qt host frame send failed: {e}"))
    }

    /// Bound outstanding snapshots even when the Qt scene graph is suspended.
    /// `Ok(None)` is a drop, not a reason to run the CPU fallback.
    pub fn send_dmabuf(
        &self,
        frame: &HostDmabufFrame,
        fd: RawFd,
    ) -> Result<Option<DmabufSubmission>, String> {
        if !frame.valid() {
            return Err("invalid Qt host dma-buf metadata".into());
        }
        let writer = self.writer.lock().unwrap();
        let Some(conn) = writer.as_ref() else {
            return Ok(None);
        };
        let mut state = self.dmabuf.lock().unwrap();
        if !state.enabled {
            return Err(DMABUF_UNAVAILABLE.into());
        }
        if state.pending.len() >= MAX_PENDING_DMABUF
            || state.pending.values().filter(|entry| entry.surface_id == frame.surface_id).count() >= 2
        {
            return Ok(None);
        }
        let id = loop {
            state.next_id = state.next_id.wrapping_add(1);
            if state.next_id != 0 && !state.pending.contains_key(&state.next_id) {
                break state.next_id;
            }
        };
        conn.send_frame(&frame.encode(id), &[fd])
            .map_err(|e| format!("Qt host dma-buf send failed: {e}"))?;
        let format = (frame.fourcc, frame.modifier);
        let (sender, receiver) = if state.imported.contains(&format) {
            (None, None)
        } else {
            let (sender, receiver) = std::sync::mpsc::channel();
            (Some(sender), Some(receiver))
        };
        state.pending.insert(id, PendingDmabuf {
            surface_id: frame.surface_id,
            format,
            probe: sender,
        });
        Ok(Some(DmabufSubmission(receiver)))
    }

    fn complete_dmabuf(&self, id: u32, result: u8) {
        let mut state = self.dmabuf.lock().unwrap();
        let Some(entry) = state.pending.remove(&id) else {
            return;
        };
        if result == 0 {
            state.imported.insert(entry.format);
        } else if result == 1 && state.enabled {
            state.enabled = false;
            warn!("Qt host dma-buf import failed; falling back to SHM");
        }
        if let Some(probe) = entry.probe {
            let _ = probe.send(result);
        }
    }

    /// Loading or error text for the host's overlay.
    pub fn send_status(&self, surface_id: u32, is_error: bool, text: &str) {
        let guard = self.writer.lock().unwrap();
        let Some(conn) = guard.as_ref() else {
            return;
        };
        let bytes = text.as_bytes();
        let mut body = Vec::with_capacity(7 + bytes.len());
        body.push(TAG_STATUS);
        body.extend_from_slice(&surface_id.to_le_bytes());
        body.push(u8::from(is_error));
        body.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        body.extend_from_slice(bytes);
        if let Err(e) = conn.send_frame(&body, &[]) {
            warn!("Qt host status send failed: {e}");
        }
    }

    /// A surface went away; the host should drop its textures for it.
    pub fn send_surface_closed(&self, surface_id: u32) {
        let guard = self.writer.lock().unwrap();
        let Some(conn) = guard.as_ref() else {
            return;
        };
        let mut body = Vec::with_capacity(5);
        body.push(TAG_SURFACE_CLOSED);
        body.extend_from_slice(&surface_id.to_le_bytes());
        if let Err(e) = conn.send_frame(&body, &[]) {
            warn!("Qt host close send failed: {e}");
        }
    }

    /// Ask the host to show the on-screen keyboard for a guest surface.
    /// `parent` is the base window the popup belongs to; (x, y, width,
    /// height) are in the guest's display pixels and may be negative or
    /// larger than the display (a scrim draws past the edges for its blur).
    pub fn send_surface_layout(
        &self,
        surface_id: u32,
        parent: u32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) {
        let guard = self.writer.lock().unwrap();
        let Some(conn) = guard.as_ref() else {
            return;
        };
        let mut body = vec![TAG_SURFACE_LAYOUT];
        body.extend_from_slice(&surface_id.to_le_bytes());
        body.extend_from_slice(&parent.to_le_bytes());
        body.extend_from_slice(&x.to_le_bytes());
        body.extend_from_slice(&y.to_le_bytes());
        body.extend_from_slice(&width.to_le_bytes());
        body.extend_from_slice(&height.to_le_bytes());
        if let Err(e) = conn.send_frame(&body, &[]) {
            crate::warn!("Qt host surface layout failed: {e}");
        }
    }

    pub fn send_surface_order(&self, surface: u32, sub_layer: i32, control: u32, window_root: u32) {
        let guard = self.writer.lock().unwrap();
        let Some(conn) = guard.as_ref() else { return };
        let mut body = vec![TAG_SURFACE_ORDER];
        body.extend_from_slice(&surface.to_le_bytes());
        body.extend_from_slice(&sub_layer.to_le_bytes());
        body.extend_from_slice(&control.to_le_bytes());
        if window_root != 0 {
            body.extend_from_slice(&window_root.to_le_bytes());
        }
        if let Err(e) = conn.send_frame(&body, &[]) {
            crate::warn!("Qt host surface order failed: {e}");
        }
    }

    pub(crate) fn send_window_scene(
        &self,
        activity: u32,
        planes: &[pengudroid_proto::WindowPlane],
    ) -> Result<(), String> {
        let mut body = vec![TAG_WINDOW_SCENE];
        body.extend_from_slice(&activity.to_le_bytes());
        for plane in planes {
            body.extend_from_slice(&plane.root.to_le_bytes());
            body.push(plane.opacity);
        }
        self.send_payload(&body)
    }

    pub fn send_ime_show(&self, surface_id: u32) -> Result<(), String> {
        self.send_tagged_surface(TAG_IME_SHOW, surface_id)
    }

    /// Ask the host to hide the on-screen keyboard.
    pub fn send_ime_hide(&self, surface_id: u32) -> Result<(), String> {
        self.send_tagged_surface(TAG_IME_HIDE, surface_id)
    }

    fn send_tagged_surface(&self, tag: u8, surface_id: u32) -> Result<(), String> {
        let guard = self.writer.lock().unwrap();
        let Some(conn) = guard.as_ref() else {
            return Err("Qt host is not connected".into());
        };
        let mut body = Vec::with_capacity(5);
        body.push(tag);
        body.extend_from_slice(&surface_id.to_le_bytes());
        conn.send_frame(&body, &[])
            .map_err(|e| format!("Qt host ime send failed: {e}"))
    }

    /// Ask the host to open the system file picker for a guest.
    pub fn send_file_pick(&self, surface_id: u32, action: &str, mime: &str) -> Result<(), String> {
        let guard = self.writer.lock().unwrap();
        let Some(conn) = guard.as_ref() else {
            return Err("Qt host is not connected".into());
        };
        let mut body = Vec::with_capacity(9 + action.len() + mime.len());
        body.push(TAG_FILE_PICK);
        body.extend_from_slice(&surface_id.to_le_bytes());
        body.extend_from_slice(&(action.len() as u16).to_le_bytes());
        body.extend_from_slice(&(mime.len() as u16).to_le_bytes());
        body.extend_from_slice(action.as_bytes());
        body.extend_from_slice(mime.as_bytes());
        conn.send_frame(&body, &[])
            .map_err(|e| format!("Qt host file-pick send failed: {e}"))
    }

    fn send_payload(&self, body: &[u8]) -> Result<(), String> {
        self.writer.lock().unwrap().as_ref()
            .ok_or_else(|| "Qt host is not connected".to_string())?
            .send_frame(body, &[])
            .map_err(|e| format!("Qt host send failed: {e}"))
    }

    pub(crate) fn send_text_menu_state(
        &self, surface: u32, request: u32, actions: u8, toolbar_surface: u32,
    ) -> Result<(), String> {
        let mut body = vec![TAG_TEXT_MENU_STATE];
        body.extend_from_slice(&surface.to_le_bytes());
        body.extend_from_slice(&request.to_le_bytes());
        body.push(actions);
        body.extend_from_slice(&toolbar_surface.to_le_bytes());
        self.send_payload(&body)
    }

    pub(crate) fn send_open_web_url(&self, url: &str) -> Result<(), String> {
        if !pengudroid_proto::is_web_url(url) {
            return Err("unsupported web URL".into());
        }
        let mut body = Vec::with_capacity(1 + url.len());
        body.push(TAG_OPEN_WEB_URL);
        body.extend_from_slice(url.as_bytes());
        self.send_payload(&body)
    }

    #[cfg(all(test, feature = "wayland"))]
    pub(crate) fn test_enable_telecom(&self) {
        self.telecom_ready.store(true, Ordering::Release);
    }

    pub(crate) fn telecom_ready(&self) -> bool {
        self.telecom_ready.load(Ordering::Acquire)
    }

    pub(crate) fn send_telecom_update(&self, pid: i32, call: &pengudroid_proto::CallUpdate) -> Result<(), String> {
        let mut wire = pengudroid_proto::Encoder::default();
        wire.u8(TAG_TELECOM_UPDATE);
        wire.i32(pid);
        call.encode(&mut wire);
        self.send_payload(wire.body())
    }

    pub(crate) fn send_status_bar(&self, surface: u32, hidden: bool) -> Result<(), String> {
        let mut body = vec![TAG_STATUS_BAR];
        body.extend_from_slice(&surface.to_le_bytes());
        body.push(u8::from(hidden));
        self.send_payload(&body)
    }

    pub(crate) fn set_power_state(&self, flags: u8) {
        let mut state = self.power_state.lock().unwrap();
        if *state != flags {
            *state = flags;
            let _ = self.send_payload(&[TAG_POWER_STATE, flags]);
        }
    }

    pub(crate) fn send_notification(
        &self, pid: i32, update: &pengudroid_proto::NotificationUpdate,
    ) -> Result<(), String> {
        if !update.is_valid() {
            return Err("invalid or oversized notification".into());
        }
        let mut wire = pengudroid_proto::Encoder::default();
        wire.u8(TAG_NOTIFICATION);
        wire.i32(pid);
        update.encode(&mut wire);
        self.send_payload(wire.body())
    }

    pub(crate) fn clipboard(&self, operation: ClipboardOp<'_>) -> Result<String, String> {
        let (op, text) = match operation {
            ClipboardOp::Set(text) => (0, text),
            ClipboardOp::Get => (1, ""),
            ClipboardOp::Clear => (2, ""),
        };
        if text.len() > MAX_CLIPBOARD_BYTES {
            return Err("Qt clipboard text exceeds 1 MiB".into());
        }
        let request = self.clipboard.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut pending = self.clipboard.pending.lock().unwrap();
            if pending.len() >= 16 {
                return Err("Qt clipboard is busy".into());
            }
            pending.insert(request, tx);
        }
        let mut body = vec![TAG_CLIPBOARD];
        body.extend_from_slice(&request.to_le_bytes());
        body.push(op);
        body.extend_from_slice(text.as_bytes());
        // Never hold the graphics or link writer lock while waiting. The link's
        // reader completes this directly, even while the daemon handles input.
        let result = self.send_payload(&body).and_then(|_| {
            rx.recv_timeout(Duration::from_millis(500))
                .map_err(|e| format!("Qt clipboard reply: {e}"))?
        });
        self.clipboard.pending.lock().unwrap().remove(&request);
        result
    }

    fn complete_clipboard_request(&self, body: &[u8]) {
        let Some(id) = body.get(1..5) else { return };
        let request = u32::from_le_bytes(id.try_into().unwrap());
        let result = match body.get(5..) {
            Some([1, text @ ..]) if text.len() <= MAX_CLIPBOARD_BYTES => {
                String::from_utf8(text.to_vec()).map_err(|_| "invalid Qt clipboard UTF-8".into())
            }
            _ => Err("Qt clipboard unavailable".into()),
        };
        if let Some(tx) = self.clipboard.pending.lock().unwrap().remove(&request) {
            let _ = tx.send(result);
        }
    }

    pub(crate) fn wake_current_thread_on_input(&self) {
        let _ = self.dispatcher.set(std::thread::current());
    }

    fn enqueue(&self, event: HostEvent) {
        let mut events = self.events.lock().unwrap();
        let was_empty = events.is_empty();
        events.push_back(event);
        drop(events);
        if was_empty {
            if let Some(dispatcher) = self.dispatcher.get() {
                // The token is retained if input arrives before park_timeout.
                dispatcher.unpark();
            }
        }
    }

    /// Drain received events for the daemon main loop.
    pub fn drain(&self) -> Vec<HostEvent> {
        let mut guard = self.events.lock().unwrap();
        guard.drain(..).collect()
    }

    fn hello(&self, conn: &Connection) -> Result<(), String> {
        let mut body = Vec::with_capacity(3);
        body.push(TAG_HELLO);
        body.extend_from_slice(&PROTO_VERSION.to_le_bytes());
        conn.send_frame(&body, &[])
            .map_err(|e| format!("Qt host hello send failed: {e}"))
    }
}

impl Drop for QtHostLink {
    fn drop(&mut self) {
        let guard = self.writer.lock().unwrap();
        if let Some(conn) = guard.as_ref() {
            let mut body = Vec::with_capacity(1);
            body.push(TAG_SHUTDOWN);
            let _ = conn.send_frame(&body, &[]);
        }
    }
}

fn accept_loop(link: Arc<QtHostLink>, listener: Listener) {
    loop {
        let conn = match listener.accept() {
            Ok(conn) => conn,
            Err(e) => {
                warn!("Qt host accept failed: {e}");
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        };
        if let Err(e) = conn.set_read_timeout(Some(Duration::from_millis(250))) {
            warn!("Qt host socket timeout setup failed: {e}");
        }
        if let Err(e) = link.hello(&conn) {
            warn!("{e}");
            continue;
        }
        info!("Qt host connected");
        {
            let flags = link.power_state.lock().unwrap();
            if *flags != 0 && conn.send_frame(&[TAG_POWER_STATE, *flags], &[]).is_err() {
                continue;
            }
            *link.writer.lock().unwrap() = Some(conn);
        }
        serve_connection(&link);
        *link.writer.lock().unwrap() = None;
        *link.dmabuf.lock().unwrap() = DmabufLink::default();
        link.clipboard.pending.lock().unwrap().clear();
        link.telecom_ready.store(false, Ordering::Release);
        info!("Qt host disconnected; accepting a new connection");
    }
}

/// Read frames until the peer goes away. The 250 ms read timeout keeps the
/// thread responsive to a dropped connection without a poll loop.
fn serve_connection(link: &Arc<QtHostLink>) {
    // A duplicate lets the reader and the writer share one endpoint lifetime.
    let reader = link
        .writer
        .lock()
        .unwrap()
        .as_ref()
        .map(Connection::try_clone)
        .transpose()
        .ok()
        .flatten();
    let Some(reader) = reader else {
        return;
    };
    loop {
        match reader.recv_frame() {
            Ok((body, fds)) => {
                if !fds.is_empty() {
                    for fd in fds {
                        unsafe {
                            libc::close(fd);
                        }
                    }
                    // Host -> daemon frames never carry fds today.
                    debug!("Qt host sent unexpected ancillary fds; closed");
                }
                if body.first() == Some(&TAG_CLIPBOARD_REPLY) {
                    link.complete_clipboard_request(&body);
                    continue;
                }
                if let [TAG_TELECOM_READY, ready @ (0 | 1)] = body.as_slice() {
                    link.telecom_ready.store(*ready != 0, Ordering::Release);
                    continue;
                }
                if let [TAG_DMABUF_RESULT, a, b, c, d, result @ (0..=2)] = body.as_slice() {
                    link.complete_dmabuf(u32::from_le_bytes([*a, *b, *c, *d]), *result);
                    continue;
                }
                match parse_event(&body) {
                    Ok(HostEvent::Ready { version }) => {
                        link.dmabuf.lock().unwrap().enabled = version >= DMABUF_PROTOCOL_VERSION;
                        link.enqueue(HostEvent::Ready { version });
                    }
                    Ok(event) => link.enqueue(event),
                    Err(e) => warn!("Qt host sent a malformed frame: {e}"),
                }
            }
            Err(e) if is_would_block(&e) => continue,
            Err(_) => return,
        }
    }
}

fn is_would_block(error: &pengudroid_socket::SocketError) -> bool {
    match error {
        pengudroid_socket::SocketError::Io(e) => e.kind() == io::ErrorKind::WouldBlock,
        _ => false,
    }
}

fn parse_event(body: &[u8]) -> Result<HostEvent, String> {
    let Some((&tag, rest)) = body.split_first() else {
        return Err("empty frame".into());
    };
    let take_u8 = |off: usize| -> Result<u8, String> {
        rest.get(off)
            .copied()
            .ok_or_else(|| "truncated frame".to_string())
    };
    let take_u16 = |off: usize| -> Result<u16, String> {
        let bytes = rest
            .get(off..off + 2)
            .ok_or_else(|| "truncated frame".to_string())?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    };
    let take_u32 = |off: usize| -> Result<u32, String> {
        let bytes = rest
            .get(off..off + 4)
            .ok_or_else(|| "truncated frame".to_string())?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    let take_i32 = |off: usize| -> Result<i32, String> {
        let bytes = rest
            .get(off..off + 4)
            .ok_or_else(|| "truncated frame".to_string())?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    let take_f32 = |off: usize| -> Result<f32, String> {
        Ok(f32::from_bits(take_u32(off)?))
    };
    let take_str = |off: usize, len: usize| -> Result<String, String> {
        let bytes = rest
            .get(off..off + len)
            .ok_or_else(|| "truncated string".to_string())?;
        String::from_utf8(bytes.to_vec()).map_err(|_| "invalid utf-8".to_string())
    };
    match tag {
        TAG_TELECOM_ACTION => {
            if rest.len() != 9 {
                return Err("invalid Telecom action length".into());
            }
            let pid = i32::from_le_bytes(rest[..4].try_into().unwrap());
            let id = u32::from_le_bytes(rest[4..8].try_into().unwrap());
            let action = pengudroid_proto::CallAction::try_from(rest[8]).map_err(|e| e.to_string())?;
            if pid <= 0 || id == 0 {
                return Err("invalid Telecom call identity".into());
            }
            Ok(HostEvent::TelecomAction { pid, id, action })
        }
        TAG_READY => Ok(HostEvent::Ready {
            version: take_u16(0)?,
        }),
        TAG_TOUCH => Ok(HostEvent::Touch {
            surface_id: take_u32(0)?,
            phase: take_u8(4)?,
            slot: take_u32(5)?,
            x: take_f32(9)?,
            y: take_f32(13)?,
        }),
        TAG_WHEEL if rest.len() == 20 => {
            let (x, y) = (take_f32(4)?, take_f32(8)?);
            let (horizontal, vertical) = (take_f32(12)?, take_f32(16)?);
            if ![x, y, horizontal, vertical].into_iter().all(f32::is_finite)
                || (horizontal == 0.0 && vertical == 0.0)
            {
                return Err("invalid wheel coordinates or deltas".into());
            }
            Ok(HostEvent::Wheel { surface_id: take_u32(0)?, x, y, horizontal, vertical })
        }
        TAG_KEY => Ok(HostEvent::Key {
            surface_id: take_u32(0)?,
            keycode: take_u32(4)?,
            pressed: take_u8(8)? != 0,
        }),
        // Offsets are relative to `rest`, which starts after the tag byte:
        // surface(4) kind(1) len(2) = 7 bytes before the payload. A key event
        // appends its Qt key code after the text.
        TAG_TEXT => {
            let len = take_u16(5)? as usize;
            let kind = take_u8(4)?;
            let text = take_str(7, len)?;
            let key = if kind == TEXT_KEY {
                take_i32(7 + len)?
            } else {
                0
            };
            Ok(HostEvent::Text {
                surface_id: take_u32(0)?,
                kind,
                text,
                key,
            })
        }
        TAG_GEOMETRY => Ok(HostEvent::Geometry {
            surface_id: take_u32(0)?,
            width: take_u32(4)?,
            height: take_u32(8)?,
        }),
        TAG_IME_GEOMETRY if rest.len() == 12 => {
            let covered = take_u32(4)?;
            let viewport = take_u32(8)?;
            if !(1..=32768).contains(&viewport) || covered > viewport {
                return Err("invalid IME panel geometry".into());
            }
            Ok(HostEvent::ImeGeometry { surface_id: take_u32(0)?, covered, viewport })
        }
        TAG_VSYNC => Ok(HostEvent::Vsync),
        TAG_CLOSE_REQUEST => Ok(HostEvent::CloseRequest {
            surface_id: take_u32(0)?,
        }),
        TAG_VISIBILITY => {
            let (active, visible) = match rest.get(4..) {
                Some([0]) => (false, false),
                Some([1]) => (true, true),
                Some([0, 1]) => (false, true),
                _ => return Err("invalid window visibility".into()),
            };
            Ok(HostEvent::Visibility { surface_id: take_u32(0)?, active, visible })
        }
        TAG_TEXT_MENU_ACTION if rest.len() == 9 => {
            let action = take_u8(8)?;
            if action > pengudroid_proto::TEXT_MENU_SELECT_ALL {
                return Err("invalid text menu action".into());
            }
            Ok(HostEvent::TextMenuAction {
                surface_id: take_u32(0)?,
                request: take_u32(4)?,
                action,
            })
        }
        TAG_FILE_PICKED => {
            let len = take_u16(5)? as usize;
            Ok(HostEvent::FilePicked {
                surface_id: take_u32(0)?,
                cancelled: take_u8(4)? != 0,
                path: take_str(7, len)?,
            })
        }
        other => Err(format!("unknown tag {other:#04x}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "wayland")]
    #[test]
    fn dmabuf_frame_wire_backpressure_and_import_result() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

        let (link, reader) = QtHostLink::test_pair();
        let source = std::fs::File::open("/dev/null").unwrap(); // Exercise fd transport, not EGL.
        let frame = HostDmabufFrame {
            surface_id: 7, width: 128, height: 64, stride: 640,
            fourcc: 0x3432_4241, offset: 4096, modifier: 0x0102_0304_0506_0708, top_down: true,
        };
        let send = || link.send_dmabuf(&frame, source.as_raw_fd());
        assert_eq!(send().err().as_deref(), Some(DMABUF_UNAVAILABLE));
        link.dmabuf.lock().unwrap().enabled = true;
        let probe = send().unwrap().unwrap();
        let (body, fds) = reader.recv_frame().unwrap();
        let fds: Vec<_> = fds.into_iter().map(|fd| unsafe { OwnedFd::from_raw_fd(fd) }).collect();
        assert_eq!(fds.len(), 1);
        assert_eq!(body, [0x10, 1, 0, 0, 0, 7, 0, 0, 0, 128, 0, 0, 0, 64, 0, 0, 0,
                          128, 2, 0, 0, b'A', b'B', b'2', b'4', 0, 16, 0, 0, 8, 7, 6, 5, 4, 3, 2, 1, 1]);
        let pending = send().unwrap().unwrap();
        assert!(send().unwrap().is_none());
        let (_, fds) = reader.recv_frame().unwrap();
        for fd in fds {
            drop(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        link.complete_dmabuf(1, 0);
        assert!(probe.check_first_import().is_ok());
        let queued = send().unwrap().unwrap();
        assert!(queued.0.is_none(), "known formats do not block on Qt");
        let (_, fds) = reader.recv_frame().unwrap();
        for fd in fds {
            drop(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        link.complete_dmabuf(2, 1);
        assert_eq!(pending.check_first_import().unwrap_err(), DMABUF_UNAVAILABLE);
        assert_eq!(send().err().as_deref(), Some(DMABUF_UNAVAILABLE));
    }

    #[test]
    fn frame_layout_roundtrips() {
        let body = encode_frame_for_test(7, 1080, 2460, 1088, 5, 0x303, 41, false, (0, 0, 1079, 2459), &[1, -2]);
        assert_eq!(body[0], TAG_FRAME);
        let surface = u32::from_le_bytes([body[1], body[2], body[3], body[4]]);
        assert_eq!(surface, 7);
        // int_count sits after the fixed fields: 1 + 7*4 + 1 + 8 = 38.
        let count = u16::from_le_bytes([body[38], body[39]]);
        assert_eq!(count, 2);
        let first = i32::from_le_bytes([body[40], body[41], body[42], body[43]]);
        assert_eq!(first, 1);
    }

    fn encode_frame_for_test(
        surface_id: u32,
        width: u32,
        height: u32,
        stride: u32,
        format: u32,
        usage: u32,
        alloc_id: u32,
        cpu: bool,
        crop: (i16, i16, i16, i16),
        ints: &[i32],
    ) -> Vec<u8> {
        // Mirrors send_frame's encoder so the layout stays pinned by a test.
        let frame = HostFrame {
            surface_id,
            width,
            height,
            stride,
            format,
            usage,
            alloc_id,
            cpu,
            crop,
            ints,
            fds: &[],
        };
        let mut body = Vec::new();
        body.push(TAG_FRAME);
        body.extend_from_slice(&frame.surface_id.to_le_bytes());
        body.extend_from_slice(&frame.width.to_le_bytes());
        body.extend_from_slice(&frame.height.to_le_bytes());
        body.extend_from_slice(&frame.stride.to_le_bytes());
        body.extend_from_slice(&frame.format.to_le_bytes());
        body.extend_from_slice(&frame.usage.to_le_bytes());
        body.extend_from_slice(&frame.alloc_id.to_le_bytes());
        body.push(u8::from(frame.cpu));
        body.extend_from_slice(&frame.crop.0.to_le_bytes());
        body.extend_from_slice(&frame.crop.1.to_le_bytes());
        body.extend_from_slice(&frame.crop.2.to_le_bytes());
        body.extend_from_slice(&frame.crop.3.to_le_bytes());
        body.extend_from_slice(&(frame.ints.len() as u16).to_le_bytes());
        for word in frame.ints {
            body.extend_from_slice(&word.to_le_bytes());
        }
        body
    }

    #[test]
    fn forwards_show_again_if_the_panel_is_still_marked_visible() {
        use crate::ime::ImeBackend;
        let (host, daemon) = std::os::unix::net::UnixStream::pair().unwrap();
        let host = Connection::from_stream(host);
        host.set_nonblocking(true).unwrap();
        let mut ime = QtImeBackend::new(Arc::new(QtHostLink {
            path: PathBuf::new(),
            writer: Mutex::new(Some(Connection::from_stream(daemon))),
            events: Mutex::new(VecDeque::new()),
            dispatcher: OnceLock::new(),
            clipboard: ClipboardRequests::default(),
            telecom_ready: AtomicBool::new(false),
            dmabuf: Mutex::default(),
            power_state: Mutex::new(0),
        }));
        for _ in 0..2 {
            ime.set_visible(true).unwrap();
            assert_eq!(host.recv_frame().unwrap().0, [TAG_IME_SHOW, 0, 0, 0, 0]);
        }
        ime.set_visible(false).unwrap();
        assert_eq!(host.recv_frame().unwrap().0, [TAG_IME_HIDE, 0, 0, 0, 0]);
    }

    #[test]
    fn telecom_control_decodes_pid_and_local_call_id() {
        let wire = [TAG_TELECOM_ACTION, 31, 0, 0, 0, 7, 0, 0, 0, 4];
        assert!(matches!(parse_event(&wire), Ok(HostEvent::TelecomAction {
            pid: 31, id: 7, action: pengudroid_proto::CallAction::Resume,
        })));
        assert!(parse_event(&wire[..9]).is_err());
        let mut bad = wire;
        bad[9] = 0xff;
        assert!(parse_event(&bad).is_err());
        bad = wire;
        bad[1] = 0;
        assert!(parse_event(&bad).is_err());
    }

    #[test]
    fn text_menu_action_keeps_request_id_and_rejects_bad_packets() {
        let wire = [TAG_TEXT_MENU_ACTION, 7, 0, 0, 0, 254, 255, 255, 255, 3];
        assert!(matches!(parse_event(&wire), Ok(HostEvent::TextMenuAction {
            surface_id: 7, request: 0xffff_fffe, action: pengudroid_proto::TEXT_MENU_PASTE,
        })));
        assert!(parse_event(&wire[..9]).is_err());
        let mut bad = wire;
        bad[9] = 5;
        assert!(parse_event(&bad).is_err());
    }

    #[cfg(feature = "wayland")]
    #[test]
    fn clipboard_qt_reply_matches_request_and_rejects_invalid_utf8() {
        let (link, host) = QtHostLink::test_pair();
        let other = Arc::clone(&link);
        let host_thread = std::thread::spawn(move || {
            for text in ["Привет 🐧".as_bytes(), &[0xff]] {
                let (packet, fds) = host.recv_frame().unwrap();
                assert!(fds.is_empty());
                assert_eq!(packet[0], TAG_CLIPBOARD);
                assert_eq!(packet[5], 1); // get
                let mut reply = vec![TAG_CLIPBOARD_REPLY];
                reply.extend_from_slice(&packet[1..5]);
                reply.push(1);
                reply.extend_from_slice(text);
                let mut stale = reply.clone();
                stale[1] ^= 0x80;
                other.complete_clipboard_request(&stale);
                other.complete_clipboard_request(&reply);
            }
        });
        assert_eq!(link.clipboard(ClipboardOp::Get).unwrap(), "Привет 🐧");
        assert!(link.clipboard(ClipboardOp::Get).unwrap_err().contains("UTF-8"));
        host_thread.join().unwrap();
    }

    #[test]
    fn wheel_requires_a_position_and_finite_nonzero_deltas() {
        let mut packet = vec![TAG_WHEEL];
        packet.extend(7u32.to_le_bytes());
        for v in [100.5f32, 200., -0.5, 1.25] {
            packet.extend(v.to_le_bytes());
        }
        assert!(matches!(parse_event(&packet), Ok(HostEvent::Wheel {
            surface_id: 7, x: 100.5, y: 200., horizontal: -0.5, vertical: 1.25,
        })));
        assert!(parse_event(&packet[..20]).is_err());
        packet[13..].fill(0);
        assert!(parse_event(&packet).is_err());
        packet[17..].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(parse_event(&packet).is_err());
    }

    #[test]
    fn queued_touch_preserves_boundaries_and_slot_order() {
        let link = QtHostLink {
            path: PathBuf::new(),
            writer: Mutex::new(None),
            events: Mutex::new(VecDeque::new()),
            dispatcher: OnceLock::new(),
            clipboard: ClipboardRequests::default(),
            telecom_ready: AtomicBool::new(false),
            dmabuf: Mutex::default(),
            power_state: Mutex::new(0),
        };
        let phases = [TOUCH_DOWN, TOUCH_MOTION, TOUCH_MOTION, TOUCH_UP];
        for (i, phase) in phases.into_iter().enumerate() {
            link.enqueue(HostEvent::Touch {
                surface_id: 1,
                phase,
                slot: 2,
                x: i as f32,
                y: 0.0,
            });
        }
        let events = link.drain();
        assert_eq!(events.len(), phases.len());
        for (i, event) in events.into_iter().enumerate() {
            assert!(matches!(event, HostEvent::Touch { slot: 2, phase, x, .. }
                if phase == phases[i] && x == i as f32));
        }
        assert!(link.drain().is_empty());
    }

    #[test]
    fn qt_visibility_distinguishes_focus_and_exposure() {
        for (flags, expected) in [(&[0][..], (false, false)), (&[1], (true, true)), (&[0, 1], (false, true))] {
            let mut packet = vec![TAG_VISIBILITY, 1, 0, 0, 0];
            packet.extend_from_slice(flags);
            let HostEvent::Visibility { active, visible, .. } = parse_event(&packet).unwrap() else {
                panic!("unexpected event")
            };
            assert_eq!((active, visible), expected);
        }
        assert!(parse_event(&[TAG_VISIBILITY, 1, 0, 0, 0, 1, 0]).is_err());
    }

    #[test]
    fn parses_every_host_event() {
        let ready: &[u8] = &[TAG_READY, 1, 0];
        assert!(matches!(parse_event(ready), Ok(HostEvent::Ready { version: 1 })));

        let touch: &[u8] = &{
            let mut v = vec![TAG_TOUCH];
            v.extend_from_slice(&3u32.to_le_bytes());
            v.push(TOUCH_DOWN);
            v.extend_from_slice(&2u32.to_le_bytes());
            v.extend_from_slice(&16.0f32.to_bits().to_le_bytes());
            v.extend_from_slice(&32.5f32.to_bits().to_le_bytes());
            v
        };
        match parse_event(touch) {
            Ok(HostEvent::Touch {
                surface_id,
                phase,
                slot,
                x,
                y,
            }) => {
                assert_eq!((surface_id, phase, slot, x, y), (3, TOUCH_DOWN, 2, 16.0, 32.5));
            }
            other => panic!("bad parse: {other:?}"),
        }

        let geometry: &[u8] = &{
            let mut v = vec![TAG_GEOMETRY];
            v.extend_from_slice(&1u32.to_le_bytes());
            v.extend_from_slice(&1080u32.to_le_bytes());
            v.extend_from_slice(&2460u32.to_le_bytes());
            v
        };
        assert!(matches!(
            parse_event(geometry),
            Ok(HostEvent::Geometry {
                surface_id: 1,
                width: 1080,
                height: 2460
            })
        ));

        assert!(matches!(parse_event(&[TAG_VSYNC]), Ok(HostEvent::Vsync)));

        let mut ime = geometry.to_vec();
        ime[0] = TAG_IME_GEOMETRY;
        assert!(matches!(parse_event(&ime), Ok(HostEvent::ImeGeometry {
            surface_id: 1, covered: 1080, viewport: 2460
        })));
        assert!(parse_event(&ime[..12]).is_err());
        ime[9..].copy_from_slice(&1000u32.to_le_bytes());
        assert!(parse_event(&ime).is_err());
        ime[5..9].copy_from_slice(&0u32.to_le_bytes());
        assert!(matches!(parse_event(&ime), Ok(HostEvent::ImeGeometry { covered: 0, .. })));

        // Header layout after the tag byte: surface(4) cancelled(1) len(2).
        let picked: &[u8] = &{
            let mut v = vec![TAG_FILE_PICKED];
            v.extend_from_slice(&9u32.to_le_bytes());
            v.push(0);
            v.extend_from_slice(&4u16.to_le_bytes());
            v.extend_from_slice(b"/a/b");
            v
        };
        assert!(matches!(
            parse_event(picked),
            Ok(HostEvent::FilePicked {
                surface_id: 9,
                cancelled: false,
                path
            }) if path == "/a/b"
        ));

        let text: &[u8] = &{
            let mut v = vec![TAG_TEXT];
            v.extend_from_slice(&2u32.to_le_bytes());
            v.push(TEXT_COMMIT);
            v.extend_from_slice(&3u16.to_le_bytes());
            v.extend_from_slice(b"abc");
            v
        };
        assert!(matches!(
            parse_event(text),
            Ok(HostEvent::Text {
                surface_id: 2,
                kind: TEXT_COMMIT,
                text,
                key: 0
            }) if text == "abc"
        ));

        // A key event carries its text and then the Qt key code.
        let key: &[u8] = &{
            let mut v = vec![TAG_TEXT];
            v.extend_from_slice(&3u32.to_le_bytes());
            v.push(TEXT_KEY);
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(b"a");
            v.extend_from_slice(&0x41i32.to_le_bytes());
            v
        };
        assert!(matches!(
            parse_event(key),
            Ok(HostEvent::Text {
                surface_id: 3,
                kind: TEXT_KEY,
                text,
                key: 0x41
            }) if text == "a"
        ));
    }
}
