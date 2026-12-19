//! The daemon's server core: shared state, the accept loop, and message
//! dispatch.
//!
//! One thread per client connection. Shared state is behind mutexes; nothing on
//! the hot path is more contended than a `Mutex` acquisition, and the graphics
//! broker (the one genuinely stateful, non-`Send`-friendly component) is
//! serialized behind a single mutex because Wayland's `EventQueue` must not be
//! driven concurrently.
//!
//! ## Connections and guest services
//!
//! Every connection has an inbox (`mpsc::Receiver<Message>`). A request is
//! normally answered on the caller's own thread; the inbox is only used for
//! server-initiated traffic — a `GuestCall` aimed at a service that the client
//! registered. The serving thread selects between the socket and the inbox, so
//! nested calls work without two threads deadlocking on each other's socket.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use pengudroid_proto::{Message, ProcInfo, PROTO_VERSION};
use pengudroid_socket::{Connection, Listener};

use crate::ashmem::AshmemRegion;
use crate::audio::AudioBroker;
use crate::binder::{BinderBackend, KernelBinder};
use crate::graphics::Graphics;

use crate::props::Props;
use crate::services::ServiceTable;

#[path = "server_video.rs"]
mod video;
static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);

/// Set by the signal handler; observed by the accept loop.
pub static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Default surface size requested when a guest does not specify one.
const DEFAULT_SURFACE_W: u32 = 720;
const DEFAULT_SURFACE_H: u32 = 1280;

/// How long the daemon waits for a guest service to answer a forwarded call.
const GUEST_CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the connection loop looks at its inbox while blocked on the
/// socket. Short enough to keep nested calls responsive, and free on an idle
/// daemon.
const INBOX_POLL: Duration = Duration::from_millis(5);

/// Wake an input subscriber without waiting for its socket read timeout.
/// The eventfd is private to the serving thread and its input sinks; only
/// that thread writes to the client socket, preserving reply/frame ordering.
struct InputWake(OwnedFd);

impl InputWake {
    fn new() -> Option<Self> {
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        (fd >= 0).then(|| Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    fn signal(&self) {
        let one = 1u64.to_ne_bytes();
        while unsafe { libc::write(self.0.as_raw_fd(), one.as_ptr().cast(), one.len()) } < 0 {
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                // A full eventfd already signals readiness.
                break;
            }
        }
    }

    fn clear(&self) {
        let mut count = 0u64.to_ne_bytes();
        while unsafe { libc::read(self.0.as_raw_fd(), count.as_mut_ptr().cast(), count.len()) } < 0 {
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                break;
            }
        }
    }

    fn socket_ready(&self, socket: RawFd, timeout: Duration) -> io::Result<bool> {
        let mut fds = [
            libc::pollfd {
                fd: socket,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.0.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout.as_millis() as _) };
        if n < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(error)
            };
        }
        // HUP/ERR also go through recv_message to handle disconnects. If only
        // the eventfd is ready, go back to drain the inbox immediately.
        Ok(fds[0].revents != 0)
    }
}

struct InputSink {
    pid: i32,
    connection_id: u64,
    inbox: Sender<Message>,
    wake: Option<Arc<InputWake>>,
}

impl InputSink {
    fn send_event(&self, surface_id: u32, event: pengudroid_proto::InputKind) {
        if self.inbox.send(Message::InputEvent { surface_id, event }).is_ok() {
            if let Some(wake) = &self.wake {
                wake.signal();
            }
        }
    }
}

/// The dedicated packed StreamCamera connection can send megabytes per reply.
/// Do not apply the 5 ms inbox poll budget to a decoder waiting to be scheduled.
/// Keep a finite write deadline so a peer that stops reading cannot pin it.
const STREAMCAMERA_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

fn configure_video_connection(conn: &Connection, message: &Message) -> io::Result<()> {
    if matches!(message, Message::StreamCameraOpen { .. }) {
        conn.set_write_timeout(Some(STREAMCAMERA_WRITE_TIMEOUT))?;
    }
    Ok(())
}

#[derive(Clone, Copy, Default)]
struct WindowLayerState {
    root_id: u64,
    window_type: i32,
    visible: bool,
    pid: i32,
    surface_id: u32,
    generation: u64,
    frame: [i32; 4],
    surface_insets: [i32; 4],
}

/// A native buffer which arrived before its ViewRoot metadata became visible.
/// Keeping the latest one is essential for a static first activity frame: an
/// ACK without either presenting or queueing it makes the guest reuse the
/// allocation, while the daemon has no later event which would show it.
struct PendingWleglFrame {
    surface_id: u32,
    fds: Vec<OwnedFd>,
    ints: Vec<i32>,
    width: u32,
    height: u32,
    stride: u32,
    format: u32,
    alloc_id: u32,
    presenter_serial: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WleglDestination {
    Present(u32),
    Defer,
    Drop,
}

/// A per-connection compositor-clock queue plus its writer thread's wakeup.
type VsyncQueue = std::sync::Arc<(Mutex<Vec<Vec<u8>>>, std::sync::Condvar)>;

pub struct Daemon {
    pub start: Instant,
    props: Mutex<Props>,
    pub(crate) services: Mutex<ServiceTable>,
    procs: Mutex<Vec<ProcInfo>>,
    graphics: Mutex<Option<Graphics>>,
    audio: AudioBroker,
    binder: BinderBackend,
    shmem_regions: Mutex<Vec<(String, u64)>>,
    props_path: PathBuf,
    socket_path: PathBuf,
    /// The CLI binary used to fork guests for `RunApk`.
    cli_path: Option<PathBuf>,
    /// Threads that finish a `RunApk` child so the daemon never keeps zombies
    /// and can report the exit status.
    pub(crate) spawned: Mutex<Vec<SpawnedRun>>,
    /// Connections that asked for input on a surface, keyed by surface id.
    /// The sender is the peer's inbox. Process id supports process-wide teardown; the
    /// connection id keeps a sibling connection from removing this subscription.
    input_sinks: Mutex<std::collections::HashMap<u32, InputSink>>,
    /// Which process created each surface, so a guest can ask for a child layer
    /// of "its" window without knowing the surface id (the GL shim owns that).
    surface_owner: Mutex<std::collections::HashMap<u32, i32>>,
    /// Original creator of an early surface. Ownership transfers to ART for
    /// frames/input, then returns here if ART dies while the launcher lives.
    surface_creators: Mutex<std::collections::HashMap<u32, i32>>,
    surface_processes: Mutex<std::collections::HashMap<i32, crate::lifecycle::GuestProcess>>,
    /// All guest pids seen in Hello, so a daemon shutdown tears down the whole
    /// guest tree instead of leaving orphaned `__art` processes behind.
    guest_pids: Mutex<std::collections::HashSet<i32>>,
    /// Real ViewRoot metadata, keyed by the native Surface consumed by HWUI.
    window_layers: Mutex<std::collections::HashMap<u64, WindowLayerState>>,
    /// Latest EGLSurface serial bound to each native_window by ResolveWindowLayer.
    /// Unlike root metadata this survives popup hiding and native pointer reuse.
    window_presenters: Mutex<std::collections::HashMap<(i32, u64), u64>>,
    /// Latest native frame per guest/window waiting for ViewRoot metadata or a
    /// dedicated Qt popup surface.
    pending_wlegl_frames: Mutex<std::collections::HashMap<(i32, u64), PendingWleglFrame>>,
    next_window_generation: AtomicU64,
    /// Guest connections that receive compositor-frame pulses, keyed by pid.
    vsync_sinks: Mutex<std::collections::HashMap<i32, (Sender<Message>, VsyncQueue)>>,
    /// The Qt/Silica host link, when `PENGUDROID_QT_HOST=1` asked for the
    /// alternative presentation path.
    qt_host: Option<Arc<crate::qthost::QtHostLink>>,
    /// Guests waiting for a file selection, keyed by surface id.
    file_pick_sinks: Mutex<std::collections::HashMap<u32, (i32, u64, Sender<Message>)>>,
    telecom_sinks: Mutex<HashMap<i32, TelecomSink>>,
    // One power lease per guest PID, owned by a specific open connection.
    power_leases: Mutex<HashMap<i32, (u64, u8)>>,
    // One active status bar policy for this Qt host: (connection, root surface).
    status_bar_lease: Mutex<Option<(u64, u32)>>,
}

pub(crate) struct SpawnedRun {
    pub pid: i32,
    pub status: Option<RunExit>,
    /// A client has already collected `status` through `QueryRun`.
    pub reported: bool,
}

/// A decoded child status.
#[derive(Clone, Copy)]
pub(crate) struct RunExit {
    pub code: i32,
    pub signal: i32,
}

impl RunExit {
    pub fn describe(&self) -> String {
        if self.signal != 0 {
            format!("signal {}", self.signal)
        } else {
            format!("exit code {}", self.code)
        }
    }
}

impl Daemon {
    pub fn new(socket_path: PathBuf, props_path: PathBuf, enable_wayland: bool) -> Daemon {
        let binder = match KernelBinder::open() {
            Some(k) => BinderBackend::Kernel(k),
            None => {
                crate::info!("kernel binder not available; using userspace broker");
                BinderBackend::UserspaceBroker
            }
        };
        let audio = AudioBroker::start();
        let mut props = Props::new();
        props.load_into(&props_path);
        let mut graphics = if enable_wayland {
            Graphics::connect()
        } else {
            crate::info!("graphics disabled by flag");
            None
        };
        // The Qt host owns the window when the mode is on; graphics keeps its
        // broker role but forwards frames and receives input through the link.
        let qt_host = crate::qthost::QtHostLink::start();
        if qt_host.is_some() {
            if let (Some(gfx), Some(link)) = (graphics.as_mut(), qt_host.as_ref()) {
                gfx.set_qt_host(link.clone());
            }
        }
        Daemon {
            start: Instant::now(),
            props: Mutex::new(props),
            services: Mutex::new(ServiceTable::with_system_stubs()),
            procs: Mutex::new(Vec::new()),
            graphics: Mutex::new(graphics),
            audio,
            binder,
            shmem_regions: Mutex::new(Vec::new()),
            props_path,
            socket_path,
            cli_path: find_cli_binary(),
            spawned: Mutex::new(Vec::new()),
            input_sinks: Mutex::new(std::collections::HashMap::new()),
            surface_owner: Mutex::new(std::collections::HashMap::new()),
            surface_creators: Mutex::new(std::collections::HashMap::new()),
            surface_processes: Mutex::new(std::collections::HashMap::new()),
            guest_pids: Mutex::new(std::collections::HashSet::new()),
            window_layers: Mutex::new(std::collections::HashMap::new()),
            window_presenters: Mutex::new(std::collections::HashMap::new()),
            pending_wlegl_frames: Mutex::new(std::collections::HashMap::new()),
            next_window_generation: AtomicU64::new(1),
            vsync_sinks: Mutex::new(std::collections::HashMap::new()),
            qt_host,
            file_pick_sinks: Mutex::new(std::collections::HashMap::new()),
            telecom_sinks: Mutex::new(HashMap::new()),
            power_leases: Mutex::new(HashMap::new()),
            status_bar_lease: Mutex::new(None),
        }
    }

    /// Override the CLI used to fork `RunApk` guests (tests and unusual
    /// layouts).
    pub fn set_cli_path(&mut self, path: PathBuf) {
        self.cli_path = Some(path);
    }

    pub fn socket_path(&self) -> &std::path::Path {
        &self.socket_path
    }

    pub fn summary(&self) -> String {
        let gfx = if self.graphics.lock().unwrap().is_some() {
            "wayland"
        } else {
            "none"
        };
        format!(
            "binder={}, graphics={}, audio={}, services={}, props={}",
            self.binder.describe(),
            gfx,
            self.audio.describe(),
            self.services.lock().unwrap().count(),
            self.props.lock().unwrap().len(),
        )
    }

    /// Kill every registered guest (`__art` and its children) so no guest
    /// outlives the daemon. Called once the accept loop stops.
    pub fn kill_all_guests(&self) {
        let pids: Vec<i32> = self.guest_pids.lock().unwrap().drain().collect();
        for pid in pids {
            if pid > 0 && pid != std::process::id() as i32 {
                crate::info!("daemon shutdown: killing guest pid {pid}");
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
    }

    /// Accept loop. Runs until [`SHUTDOWN`] is set (SIGTERM/SIGINT) or `Shutdown`
    /// is received from a client.
    pub fn run(self: Arc<Self>, listener: Listener) -> io::Result<()> {
        listener.set_nonblocking(true)?;
        if let Some(link) = &self.qt_host {
            link.wake_current_thread_on_input();
        }
        crate::info!(
            "daemon ready on {} ({} ms startup)",
            self.socket_path.display(),
            self.start.elapsed().as_millis()
        );
        crate::info!("{}", self.summary());
        while !SHUTDOWN.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok(conn) => self.spawn_client(conn),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.reap_children();
                    self.reap_surfaces();
                    // Qt-host events first: injected input must reach the same
                    // queue the compositor path feeds before `pump_input`
                    // drains it into the guest subscriptions.
                    self.drain_qt_host_events();
                    self.pump_input();
                    // Still service Wayland and the listener every 8 ms, but
                    // don't make Qt touch/key events wait for that polling tick.
                    std::thread::park_timeout(Duration::from_millis(8));
                }
                Err(e) => {
                    crate::warn!("accept failed: {e}");
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        crate::info!("shutting down");
        // Persist properties for the next run.
        let props = self.props.lock().unwrap();
        if let Err(e) = props.save(&self.props_path) {
            crate::warn!("could not persist properties: {e}");
        }
        Ok(())
    }

    /// Serve one accepted connection on its own thread.
    pub(crate) fn spawn_client(self: &Arc<Self>, conn: Connection) {
        let d = Arc::clone(self);
        std::thread::spawn(move || {
            if let Err(e) = serve(d, conn) {
                crate::debug!("client disconnected: {e}");
            }
        });
    }

    /// Apply every event the Qt host queued since the last loop iteration.
    fn drain_qt_host_events(&self) {
        let Some(link) = self.qt_host.as_ref() else {
            return;
        };
        let mut events = link.drain();
        // Keyboard text from the host is fed to the ImeBackend (and from
        // there, through `translate`, to the guest) instead of the generic
        // graphics handler.
        crate::qthost::take_ime_events(&mut events);
        for event in events {
            if let crate::qthost::HostEvent::TelecomAction { pid, id, action } = event {
                let sinks = self.telecom_sinks.lock().unwrap();
                if let Some(sink) = sinks.get(&pid).filter(|sink| sink.calls.contains(&id)) {
                    let _ = sink.tx.send(Message::TelecomAction { id, action });
                }
                continue;
            }
            // A completed file selection goes straight back to the guest that
            // asked; it is not a graphics/input event.
            if let crate::qthost::HostEvent::FilePicked {
                surface_id,
                cancelled,
                path,
            } = &event
            {
                let sinks = self.file_pick_sinks.lock().unwrap();
                let target = if *surface_id != 0 {
                    Some(*surface_id).filter(|id| sinks.contains_key(id))
                } else {
                    sinks.keys().max().copied()
                };
                let path = if *cancelled { String::new() } else { path.clone() };
                match target.and_then(|id| sinks.get(&id)) {
                    Some((_, _, tx)) => {
                        crate::info!(
                            "file pick result for surface {}: {}",
                            target.unwrap_or_default(),
                            if path.is_empty() { "cancelled" } else { &path }
                        );
                        let _ = tx.send(Message::FilePickResult {
                            surface_id: target.unwrap_or_default(),
                            path,
                        });
                    }
                    None => crate::warn!("file pick result arrived but no guest is waiting"),
                }
                continue;
            }
            let mut guard = self.graphics.lock().unwrap();
            if let Some(gfx) = guard.as_mut() {
                gfx.apply_qt_host_event(event);
            }
        }
    }

    fn owns_surface(&self, surface: u32, pid: i32) -> bool {
        self.surface_owner.lock().unwrap().get(&surface).copied() == Some(pid)
    }

    fn remember_surface_owner(&self, surface: u32, pid: i32) {
        let mut processes = self.surface_processes.lock().unwrap();
        if let std::collections::hash_map::Entry::Vacant(entry) = processes.entry(pid) {
            match crate::lifecycle::GuestProcess::open(pid) {
                Ok(process) => {
                    entry.insert(process);
                }
                Err(e) => crate::debug!("cannot track guest {pid}: {e}"),
            }
        }
        self.surface_owner.lock().unwrap().insert(surface, pid);
    }

    fn native_window_alias_delta() -> u64 {
        // HWUI passes the ANativeWindow base two pointers into the BLAST
        // Surface registered by apphost: +8 on ARMv7, +16 on AArch64.
        (2 * std::mem::size_of::<usize>()) as u64
    }

    fn window_layer_key(
        layers: &std::collections::HashMap<u64, WindowLayerState>,
        native_window: u64,
        pid: i32,
    ) -> u64 {
        let placeholder = |layer: &WindowLayerState| {
            layer.root_id == 0 && layer.window_type == 0 && !layer.visible
        };
        // Prefer an exact registration (even if retired) over a nearby
        // address. Only look through a missing entry or our own placeholder.
        if layers
            .get(&native_window)
            .is_some_and(|layer| layer.pid != pid || !placeholder(layer))
        {
            return native_window;
        }
        native_window
            .checked_sub(Self::native_window_alias_delta())
            .filter(|alias| {
                layers
                    .get(alias)
                    .is_some_and(|layer| layer.pid == pid && !placeholder(layer))
            })
            .unwrap_or(native_window)
    }

    /// Reject only frames from a retired/invisible ViewRoot, never merely an
    /// older frame of the current root. A newer visible application root owns
    /// the shared base surface; an old async fence must not bring it back.
    fn stale_window_frame(&self, native_window: u64, pid: i32) -> bool {
        if native_window == 0 {
            return false;
        }
        let layers = self.window_layers.lock().unwrap();
        let key = Self::window_layer_key(&layers, native_window, pid);
        let Some(layer) = layers.get(&key) else {
            return false;
        };
        Self::window_layer_is_stale(&layers, layer, pid)
    }

    fn window_layer_is_stale(
        layers: &HashMap<u64, WindowLayerState>,
        layer: &WindowLayerState,
        pid: i32,
    ) -> bool {
        layer.pid != pid || !layer.visible
            || (layer.window_type <= 1 && layers.values().any(|other| {
                other.pid == pid
                    && other.window_type <= 1
                    && other.visible
                    && other.generation > layer.generation
            }))
    }

    fn wlegl_destination(
        &self,
        layers: &HashMap<u64, WindowLayerState>,
        native_window: u64,
        pid: i32,
        requested: u32,
    ) -> WleglDestination {
        use WleglDestination::*;
        if native_window == 0 {
            return Present(requested);
        }
        let key = Self::window_layer_key(layers, native_window, pid);
        let Some(layer) = layers.get(&key) else {
            return Present(requested);
        };
        let qt = self.qt_host.is_some();
        if layer.pid == pid && layer.root_id == 0 && layer.window_type == 0 && !layer.visible {
            // The first unresolved root can start the compositor clock, which
            // in turn lets the Android main thread publish real layer metadata.
            if layers.values().any(|other| {
                other.pid == pid && other.visible && (qt || other.window_type <= 1)
            }) {
                return Defer;
            }
            return Present(requested);
        }
        if Self::window_layer_is_stale(layers, layer, pid) {
            return Drop;
        }
        if qt && layer.window_type > 1 {
            // An EGL surface created before layer registration can still
            // submit a dialog frame to the activity's surface, even on replay.
            // Use only the child bound by CreateSubsurface, or wait for it.
            if layer.surface_id == 0 {
                return Defer;
            }
            return Present(layer.surface_id);
        }
        Present(requested)
    }

    fn present_wlegl_frame(&self, frame: PendingWleglFrame) -> Result<(), String> {
        match self.graphics.lock().unwrap().as_mut() {
            Some(gfx) => gfx.present_wlegl(
                frame.surface_id,
                frame.fds,
                frame.ints,
                frame.width,
                frame.height,
                frame.stride,
                (frame.format
                    & !(pengudroid_proto::abi::NATIVE_FD_FLAG
                        | pengudroid_proto::abi::WLEGL_FD_FLAG)) as i32,
                pengudroid_proto::abi::GRALLOC_USAGE_LINEAR_TEXTURE,
                frame.alloc_id,
            ),
            None => Err("graphics unavailable".into()),
        }
    }

    fn submit_wlegl_frame(
        &self,
        native_window: u64,
        pid: i32,
        mut frame: PendingWleglFrame,
    ) -> Result<(), String> {
        use WleglDestination::*;
        if let Some(expected) = self.retired_presenter_serial(native_window, pid, frame.presenter_serial) {
            crate::info!(
                "retired Android WLEGL surface frame dropped: native={native_window:#x} surface={} alloc={} serial={} expected={expected}",
                frame.surface_id, frame.alloc_id, frame.presenter_serial
            );
            return Ok(());
        }
        {
            let layers = self.window_layers.lock().unwrap();
            match self.wlegl_destination(&layers, native_window, pid, frame.surface_id) {
                Present(surface_id) => frame.surface_id = surface_id,
                Defer => {
                    crate::info!("Android WLEGL frame waiting for its layer: native={native_window:#x} surface={} alloc={}", frame.surface_id, frame.alloc_id);
                    // Queue under the same layer lock used by registration and
                    // binding. Neither can miss a newly deferred frame.
                    self.pending_wlegl_frames.lock().unwrap().insert((pid, native_window), frame);
                    return Ok(());
                }
                Drop => return Ok(()),
            }
        }
        self.present_wlegl_frame(frame)
    }

    fn replay_wlegl_layer(&self, native_window: u64, pid: i32) {
        self.replay_pending_wlegl_frame(native_window, pid);
        if let Some(upper_alias) = native_window.checked_add(Self::native_window_alias_delta()) {
            self.replay_pending_wlegl_frame(upper_alias, pid);
        }
    }

    fn replay_pending_wlegl_frame(&self, native_window: u64, pid: i32) {
        use WleglDestination::*;
        let (mut frame, surface_id) = {
            let layers = self.window_layers.lock().unwrap();
            let mut pending = self.pending_wlegl_frames.lock().unwrap();
            let key = (pid, native_window);
            let Some(frame) = pending.get(&key) else {
                return;
            };
            match self.wlegl_destination(&layers, native_window, pid, frame.surface_id) {
                Present(surface_id) => (pending.remove(&key).unwrap(), surface_id),
                Defer => return,
                Drop => {
                    pending.remove(&key);
                    return;
                }
            }
        };
        if self.retired_presenter_serial(native_window, pid, frame.presenter_serial).is_some() {
            return;
        }
        crate::info!("replaying pending Android WLEGL frame: native={native_window:#x} surface={surface_id} alloc={}", frame.alloc_id);
        frame.surface_id = surface_id;
        if let Err(error) = self.present_wlegl_frame(frame) {
            crate::warn!("pending Android WLEGL frame failed: {error}");
        }
    }

    fn retired_presenter_serial(&self, native_window: u64, pid: i32, serial: u64) -> Option<u64> {
        if native_window == 0 || serial == 0 {
            return None;
        }
        self.window_presenters
            .lock()
            .unwrap()
            .get(&(pid, native_window))
            .copied()
            .filter(|expected| *expected != serial)
    }

    fn remove_guest_surfaces(&self, pid: i32) {
        let mut graphics = self.graphics.lock().unwrap();
        let mut owners = self.surface_owner.lock().unwrap();
        let creators = self.surface_creators.lock().unwrap();
        let ids: Vec<_> = owners
            .iter()
            .filter_map(|(id, owner)| (*owner == pid).then_some(*id))
            .collect();
        if let Some(gfx) = graphics.as_mut() {
            for id in ids {
                let creator = creators.get(&id).copied().unwrap_or(pid);
                let creator_alive = creator != pid && unsafe { libc::kill(creator, 0) } == 0;
                if creator_alive {
                    // Keep the foreground early surface alive long enough for
                    // its launcher to replace it with the ART crash reason.
                    owners.insert(id, creator);
                    crate::info!(
                        "surface {id} returned from dead guest {pid} to launcher {creator}"
                    );
                } else {
                    gfx.destroy_surface(id);
                }
            }
            owners.retain(|id, _| gfx.contains_surface(*id));
        }
        drop(creators);
        self.surface_creators
            .lock()
            .unwrap()
            .retain(|id, _| owners.contains_key(id));
        self.input_sinks
            .lock()
            .unwrap()
            .retain(|_, sink| sink.pid != pid);
        self.vsync_sinks.lock().unwrap().remove(&pid);
        self.window_layers
            .lock()
            .unwrap()
            .retain(|_, layer| layer.pid != pid);
        self.window_presenters
            .lock()
            .unwrap()
            .retain(|(owner, _), _| *owner != pid);
        self.pending_wlegl_frames
            .lock()
            .unwrap()
            .retain(|(owner, _), _| *owner != pid);
    }

    /// Notice surfaces whose `xdg_toplevel` was closed by the compositor and ask
    /// the guest owning them to exit.
    pub fn reap_surfaces(&self) {
        let exited: Vec<_> = self
            .surface_processes
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(pid, process)| process.exited().then_some(*pid))
            .collect();
        for pid in exited {
            crate::info!("guest {pid} exited; retiring its desktop windows");
            self.remove_guest_surfaces(pid);
            self.surface_processes.lock().unwrap().remove(&pid);
            self.procs
                .lock()
                .unwrap()
                .retain(|process| process.pid != pid);
        }
        let closed = {
            let mut guard = self.graphics.lock().unwrap();
            match guard.as_mut() {
                Some(gfx) => gfx.close_requests(),
                None => return,
            }
        };
        if closed.is_empty() {
            return;
        }
        let mut pids = std::collections::HashSet::new();
        for id in closed {
            // EGL windows belong to the ART peer, which need not have a
            // matching RegisterProc surface id. Ownership is authoritative.
            let owner = self.surface_owner.lock().unwrap().get(&id).copied();
            let pid = owner.or_else(|| {
                self.procs
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|p| p.surface_id == id)
                    .map(|p| p.pid)
            });
            crate::info!("surface {id} closed by the compositor (owner {pid:?})");
            if let Some(pid) = pid {
                pids.insert(pid);
            }
        }
        for pid in pids {
            let stopped = self
                .surface_processes
                .lock()
                .unwrap()
                .get(&pid)
                .map(|process| process.stop())
                .unwrap_or_else(|| crate::lifecycle::stop_guest(pid));
            if let Err(e) = stopped {
                if e.raw_os_error() != Some(libc::ESRCH) {
                    crate::warn!("cannot close guest {pid}: {e}");
                }
            }
            // Remove the visible windows immediately, independently of guest
            // responsiveness. Android and its audio helpers exit asynchronously.
            self.remove_guest_surfaces(pid);
        }
    }

    /// Forward compositor input to the connections that subscribed for it.
    ///
    /// Called from the accept loop, which is also what drives the Wayland
    /// event queue, so a pointer event reaches the guest within one poll.
    /// True when the compositor clock is available and should be forwarded.
    pub fn compositor_vsync_enabled(&self) -> bool {
        self.graphics
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|gfx| gfx.vsync_available())
    }

    /// Register a peer as a receiver of the compositor's frame pulses. The
    /// writer thread uses `vsync_frames`; `input_sinks` continues to carry
    /// ordinary pointer/key events.
    pub fn register_vsync_sink(
        &self,
        pid: i32,
        inbox: std::sync::mpsc::Sender<Message>,
        frames: VsyncQueue,
    ) {
        self.vsync_sinks
            .lock()
            .unwrap()
            .insert(pid, (inbox, frames));
    }

    pub fn pump_input(&self) {
        let events = {
            let mut guard = self.graphics.lock().unwrap();
            match guard.as_mut() {
                Some(gfx) => gfx.poll_input(),
                None => return,
            }
        };
        // Compositor-clock pulses: fan out to every subscribed guest. The
        // writer thread on each connection serializes them with input events
        // and replies, so a guest never sees a partial frame.
        let pulses = {
            let mut guard = self.graphics.lock().unwrap();
            guard
                .as_mut()
                .map(|gfx| gfx.take_vsync_frames())
                .unwrap_or_default()
        };
        if !pulses.is_empty() {
            let sinks = self.vsync_sinks.lock().unwrap();
            static LOGGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n < 3 || n % 60 == 0 {
                crate::info!(
                    "compositor vsync: fanout pulse #{n} to {} peers",
                    sinks.len()
                );
            }
            for (_surface, frame) in pulses {
                for (_pid, (_inbox, queue)) in sinks.iter() {
                    let (lock, ready) = &**queue;
                    let mut pending = lock.lock().unwrap_or_else(|e| e.into_inner());
                    // One frame edge supersedes the previous one; never build
                    // a backlog that would make the guest render stale frames.
                    pending.clear();
                    pending.push(frame.clone());
                    ready.notify_one();
                }
            }
        }
        if events.is_empty() {
            return;
        }
        let sinks = self.input_sinks.lock().unwrap();
        for (surface_id, event) in events {
            if let Some(sink) = sinks.get(&surface_id) {
                sink.send_event(surface_id, event);
            }
        }
    }

    /// Record a child's exit status (called by the `RunApk` waiter thread).
    pub(crate) fn note_exit(&self, pid: i32, exit: RunExit) {
        let mut spawned = self.spawned.lock().unwrap();
        if let Some(run) = spawned.iter_mut().find(|r| r.pid == pid) {
            run.status = Some(exit);
        }
        crate::info!("guest pid {pid} exited ({})", exit.describe());
        // Surface the failure on the placeholder instead of a silent spinner.
        let description = exit.describe();
        let is_error = !description.contains("0")
            || description.to_lowercase().contains("error")
            || description.to_lowercase().contains("signal");
        if is_error {
            if let Some(graphics) = self.graphics.lock().unwrap().as_mut() {
                graphics
                    .set_loading_status(format!("GUEST EXITED: {}", description.to_uppercase()));
            }
        }
    }

    /// Reap `RunApk` children.
    ///
    /// The waiter threads do the real `wait`. An exit status that no client has
    /// collected yet is *kept* even after the child is gone, so `QueryRun` can
    /// always report a guest that finished quickly; a reported entry is dropped
    /// (it will never be asked for again). Entries that were never reported and
    /// whose pid no longer exists are still kept, which bounds the table to the
    /// number of launches.
    pub fn reap_children(&self) {
        let mut spawned = self.spawned.lock().unwrap();
        spawned.retain(|r| match r.status {
            None => true,
            Some(_) => !r.reported,
        });
    }
}

/// The `pengudroid` CLI next to this daemon, used to fork `RunApk` guests.
fn find_cli_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("PENGUDROID_CLI") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidate = dir.join("pengudroid");
    candidate.exists().then_some(candidate)
}

struct TelecomSink {
    connection_id: u64,
    tx: Sender<Message>,
    calls: std::collections::HashSet<u32>,
}

/// State a single connection needs while it is being served.
struct Peer {
    pid: i32,
    pid_verified: bool,
    connection_id: u64,
    /// Server-initiated messages (forwarded `GuestCall`s) for this peer.
    inbox: Receiver<Message>,
    input_wake: OnceLock<Option<Arc<InputWake>>>,
    /// Replies to calls this connection forwarded to other guests.
    pending: Arc<Mutex<Vec<Message>>>,
}

fn socket_peer_pid(fd: RawFd) -> Option<i32> {
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut size,
        )
    };
    (rc == 0 && size as usize == std::mem::size_of::<libc::ucred>())
        .then_some(credentials.pid)
}

/// Perform the handshake and then serve requests until the peer leaves.
fn serve(daemon: Arc<Daemon>, conn: Connection) -> io::Result<()> {
    let (hello, _) = conn
        .recv_message()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let (_role, pid) = match hello {
        Message::Hello { version, role, pid } => {
            if version != PROTO_VERSION {
                let message = format!("client protocol v{version} != daemon v{PROTO_VERSION}; rebuild/restart matching peers");
                crate::warn!("{message}");
                let _ = conn.send_message(
                    &Message::Error {
                        code: -libc::EPROTO,
                        message,
                    },
                    &[],
                );
                return Ok(());
            }
            crate::debug!("client connected: role={role:?} pid={pid}");
            let _ = conn.send_message(
                &Message::Welcome {
                    version: PROTO_VERSION,
                    pid: std::process::id() as i32,
                },
                &[],
            );
            crate::info!(
                "peer connected: role={role:?} pid={pid} (vsync-only={})",
                pid == 0 && role == pengudroid_proto::Role::Guest
            );
            if pid > 0 && role == pengudroid_proto::Role::Guest {
                daemon.guest_pids.lock().unwrap().insert(pid);
                if let Some(graphics) = daemon.graphics.lock().unwrap().as_mut() {
                    graphics.set_loading_status("GUEST CONNECTED, STARTING APPLICATION...".into());
                }
            }
            (role, pid)
        }
        other => {
            let _ = conn.send_message(
                &Message::Error {
                    code: -1,
                    message: "expected Hello".into(),
                },
                &[],
            );
            crate::warn!("first message was not Hello: {other:?}");
            return Ok(());
        }
    };

    let (tx, inbox) = std::sync::mpsc::channel::<Message>();
    let pending: Arc<Mutex<Vec<Message>>> = Arc::new(Mutex::new(Vec::new()));
    let peer = Peer {
        pid,
        pid_verified: pid > 0 && socket_peer_pid(conn.as_raw_fd()) == Some(pid),
        connection_id: NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed),
        inbox,
        input_wake: OnceLock::new(),
        pending,
    };
    // `inbox_tx` is cloned into every service registration; keeping the original
    // alive means the receiver is never spuriously disconnected.
    let _keepalive = tx.clone();
    let mut video = video::VideoConnection::default();

    // Compositor-frame pulses: the accept loop owns the Wayland connection, so
    // it also owns timestamping; a short forwarding thread delivers them to
    // the peer without racing its synchronous PresentShm request/reply pairs.
    let vsync_frames = std::sync::Arc::new((
        std::sync::Mutex::new(Vec::<Vec<u8>>::new()),
        std::sync::Condvar::new(),
    ));
    // Only the shim's dedicated pulse connection (Hello pid 0) is vsync-only;
    // every other peer keeps the ordinary request/reply loop even when it also
    // receives frame pulses. Treating all peers as pulse-only silently skips
    // their PresentShm/SubscribeInput handling.
    let peer_is_vsync_only = pid == 0 && daemon.compositor_vsync_enabled();
    if peer_is_vsync_only {
        let writer = conn.try_clone().ok();
        let frames = std::sync::Arc::clone(&vsync_frames);
        std::thread::spawn(move || {
            let Some(mut writer) = writer else { return };
            let (lock, ready) = &*frames;
            loop {
                let mut pending = lock.lock().unwrap_or_else(|e| e.into_inner());
                while pending.is_empty() {
                    pending = ready.wait(pending).unwrap_or_else(|e| e.into_inner());
                }
                let batch = std::mem::take(&mut *pending);
                drop(pending);
                if batch.is_empty() {
                    continue;
                }
                for frame in batch {
                    static SENT: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(0);
                    let n = SENT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if n < 3 {
                        crate::info!(
                            "compositor vsync: writer send frame #{n} ({} bytes)",
                            frame.len()
                        );
                    }
                    if let Err(error) = writer.send_frame(&frame, &[]) {
                        crate::info!("compositor vsync: writer failed after {n} frames: {error}");
                        return;
                    }
                }
            }
        });
        daemon.register_vsync_sink(pid, tx.clone(), std::sync::Arc::clone(&vsync_frames));
        crate::info!("compositor vsync: peer pid={pid} registered for frame pulses");
    }

    // A pure vsync subscriber never sends requests after the handshake, so a
    // read timeout on its socket would only turn the pulse writer non-blocking
    // (SO_SNDTIMEO) and kill the stream with EAGAIN. Give it a dedicated
    // blocking read path and skip the request loop entirely.
    if peer_is_vsync_only {
        crate::info!(
            "compositor vsync: pulse-only peer pid={} enters blocking read loop",
            peer.pid
        );
        loop {
            match conn.recv_frame() {
                Ok((_, fds)) => {
                    for fd in fds {
                        unsafe {
                            libc::close(fd);
                        }
                    }
                }
                Err(error) => {
                    crate::info!("compositor vsync: pulse-only peer closed: {error}");
                    break;
                }
            }
        }
        return Ok(());
    }

    // Blocking reads are the common case; a timeout lets the loop notice both
    // forwarded calls and (from the peer's side) the socket going away.
    conn.set_read_timeout(Some(INBOX_POLL))
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;

    let result = loop {
        // Clear before draining: an event queued after the drain must still
        // leave a wakeup pending. Only input subscribers pay for the extra fd.
        let wake = peer.input_wake.get().and_then(Option::as_ref);
        if let Some(wake) = wake {
            wake.clear();
        }
        if !drain_inbox(&peer.inbox, &conn) {
            break Ok(());
        }
        if let Some(wake) = wake {
            match wake.socket_ready(conn.as_raw_fd(), INBOX_POLL) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => break Err(error),
            }
        }

        let received = match conn.recv_message() {
            Ok(v) => v,
            Err(pengudroid_socket::SocketError::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                // Do not peek with try_recv: it consumes (and used to drop)
                // the first queued key, pointer event or forwarded guest call.
                // The top of the loop drains every message to the socket.
                continue;
            }
            Err(pengudroid_socket::SocketError::Io(e))
                if e.kind() == io::ErrorKind::UnexpectedEof =>
            {
                crate::debug!("client closed connection");
                break Ok(());
            }
            Err(e) => {
                // A decode error is fatal to the stream: the peer is now at an
                // unknown byte offset, so any later request would be garbage.
                // Close the connection instead of sending an error reply into
                // an already desynchronised socket.
                crate::info!(
                    "peer pid={} stream error: {e}; closing connection",
                    peer.pid
                );
                break Err(io::Error::new(io::ErrorKind::InvalidData, e.to_string()));
            }
        };
        let (msg, raw_fds) = received;
        let (reply, out_fds, close) = match msg {
            Message::PresentYv12 {
                surface_id, width, height, stride, usage, alloc_id, crop, ints,
            } => {
                let fds: Vec<OwnedFd> = raw_fds.into_iter()
                    .map(|fd| unsafe { OwnedFd::from_raw_fd(fd) }).collect();
                let valid = (2..=9).contains(&fds.len())
                    && (1..=8192).contains(&width) && (1..=8192).contains(&height)
                    && (width..=16384).contains(&stride) && stride % 32 == 0
                    && height % 2 == 0 && alloc_id != 0
                    && crop.dimensions(width, height).is_ok()
                    && daemon.owns_surface(surface_id, peer.pid)
                    && daemon.graphics.lock().unwrap().as_ref()
                        .is_some_and(|gfx| gfx.is_subsurface(surface_id));
                let sent = valid && daemon.qt_host.as_ref().is_some_and(|link| {
                    let raw: Vec<_> = fds.iter().map(|fd| fd.as_raw_fd()).collect();
                    link.send_yv12(&crate::qthost::HostFrame {
                        surface_id, width, height, stride, usage, alloc_id,
                        format: 0x3231_5659, cpu: false,
                        crop: (crop.left as i16, crop.top as i16, crop.right as i16, crop.bottom as i16),
                        ints: &ints, fds: &raw,
                    }).is_ok()
                });
                let reply = if sent { Message::Ack } else {
                    Message::Error { code: -22, message: "invalid or unavailable Qt YV12 layer".into() }
                };
                (Some(reply), vec![], false)
            }
            Message::PresentShm {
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
                let owned: Vec<OwnedFd> = raw_fds
                    .into_iter()
                    .map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
                    .collect();
                // An android_wlegl native handle carries all of its fds plus
                // the int words in a following frame, rather than a single
                // mmap-able fd. `WLEGL_FD_FLAG` marks that wire format.
                if format & pengudroid_proto::abi::WLEGL_FD_FLAG != 0 {
                    let fds = owned.into_iter();
                    let ints = match conn.recv_frame() {
                        Ok((body, extra)) => {
                            for fd in extra {
                                unsafe {
                                    libc::close(fd);
                                }
                            }
                            Some(body)
                        }
                        Err(e) => {
                            let _ = conn.send_message(
                                &Message::Error {
                                    code: -22,
                                    message: format!("android_wlegl native ints: {e}"),
                                },
                                &[],
                            );
                            None
                        }
                    };
                    let Some(ints) = ints else {
                        continue;
                    };
                    let ints: Vec<i32> = ints
                        .chunks_exact(4)
                        .map(|w| i32::from_le_bytes([w[0], w[1], w[2], w[3]]))
                        .collect();
                    let fds: Vec<OwnedFd> = fds.collect();
                    let trace = std::env::var_os("PENGUDROID_TRACE_WLEGL_FRAMES").is_some();
                    if trace {
                        let layers = daemon.window_layers.lock().unwrap();
                        let layer = layers.get(&native_window);
                        let current = layers
                            .iter()
                            .filter(|(_, other)| {
                                other.pid == peer.pid && other.window_type <= 1 && other.visible
                            })
                            .max_by_key(|(_, other)| other.generation);
                        eprintln!(
                            "[pengudroid-daemon:wlegl] frame native={native_window:#x} surface={surface_id} alloc={alloc_id} layer={} current={}",
                            layer.map(|layer| format!(
                                "root={} gen={} type={} visible={} bound_surface={}",
                                layer.root_id, layer.generation, layer.window_type,
                                layer.visible, layer.surface_id,
                            )).unwrap_or_else(|| "none".into()),
                            current.map(|(current_native, layer)| format!(
                                "native={:#x} root={} gen={} bound_surface={}",
                                current_native, layer.root_id, layer.generation, layer.surface_id,
                            )).unwrap_or_else(|| "none".into()),
                        );
                    }
                    let result = daemon.submit_wlegl_frame(native_window, peer.pid, PendingWleglFrame {
                        surface_id,
                        fds,
                        ints,
                        width,
                        height,
                        stride,
                        format,
                        alloc_id,
                        presenter_serial,
                    });
                    let reply = match result {
                        Ok(()) => Message::Ack,
                        Err(message) => Message::Error { code: -22, message },
                    };
                    (Some(reply), vec![], false)
                } else {
                    let mut fds = owned.into_iter();
                    let result = if daemon.stale_window_frame(native_window, pid) {
                        crate::debug!("retired Android root frame dropped: native={native_window:#x} surface={surface_id}");
                        Ok(())
                    } else {
                        match (fds.next(), daemon.graphics.lock().unwrap().as_mut()) {
                            (Some(fd), Some(gfx)) => {
                                gfx.present_shm(surface_id, fd, width, height, stride, format, crop)
                            }
                            (None, _) => Err("PresentShm: no fd attached".into()),
                            (_, None) => Err("graphics unavailable".into()),
                        }
                    };
                    let reply = match result {
                        Ok(()) => Message::Ack,
                        Err(message) => Message::Error { code: -22, message },
                    };
                    (Some(reply), vec![], false)
                }
            }
            Message::PresentDmabuf {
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
                // SAFETY: these fds arrived via SCM_RIGHTS and are now ours.
                let in_fds: Vec<OwnedFd> = raw_fds
                    .into_iter()
                    .map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
                    .collect();
                handle_present_dmabuf(
                    &daemon, surface_id, width, height, stride, fourcc, modifier, offset, top_down,
                    immutable, in_fds,
                )
            }
            other => {
                // Any fds attached to other messages are not expected; drop
                // them (closing them) rather than leaking.
                let _unexpected: Vec<OwnedFd> = raw_fds
                    .into_iter()
                    .map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
                    .collect();
                if video::is_request(&other) {
                    let (reply, out_fds) = if _unexpected.is_empty() {
                        match configure_video_connection(&conn, &other) {
                            Ok(()) => video.handle(&daemon, peer.pid, other),
                            Err(error) => (Message::Error {
                                code: -libc::EIO,
                                message: format!("StreamCamera socket setup: {error}"),
                            }, vec![]),
                        }
                    } else {
                        (Message::Error {
                            code: -22,
                            message: "hardware video packets do not accept attached descriptors"
                                .into(),
                        }, vec![])
                    };
                    (Some(reply), out_fds, false)
                } else {
                    handle(&daemon, &peer, &_keepalive, other)
                }
            }
        };
        if let Some(r) = reply {
            let raw: Vec<RawFd> = out_fds.iter().map(|f| f.as_raw_fd()).collect();
            // `out_fds` must outlive the send call.
            if let Err(e) = conn.send_message(&r, &raw) {
                if matches!(r, Message::StreamCameraFrame { .. }) {
                    crate::warn!("packed StreamCamera reply to pid={} failed: {e}", peer.pid);
                } else {
                    crate::debug!("send failed: {e}");
                }
                break Ok(());
            }
            drop(out_fds);
        }
        if close {
            break Ok(());
        }
    };

    // The connection is over: drop the guest services it published.
    //
    // The peer's `Hello` pid is only a hint (short-lived tools and tests often
    // share a pid with a guest they talk to), so the process table is *not*
    // touched by pid here; a guest's own disconnect is handled by its
    // `UnregisterProc` or, failing that, by `ListProcs` liveness pruning.
    forget_peer(&daemon, &peer);
    result
}

/// Release everything bound to a connection that is closing.
fn forget_peer(daemon: &Arc<Daemon>, peer: &Peer) {
    if let Some(link) = &daemon.qt_host {
        {
            let mut leases = daemon.power_leases.lock().unwrap();
            if leases.get(&peer.pid).is_some_and(|(id, _)| *id == peer.connection_id) {
                leases.remove(&peer.pid);
                link.set_power_state(combined_power_state(&leases));
            }
        }
        let mut lease = daemon.status_bar_lease.lock().unwrap();
        if let Some((_, surface)) = lease.take_if(|(id, _)| *id == peer.connection_id) {
            let _ = link.send_status_bar(surface, false);
        }
    }
    {
        let mut sinks = daemon.telecom_sinks.lock().unwrap();
        if sinks.get(&peer.pid).is_some_and(|sink| sink.connection_id == peer.connection_id) {
            let sink = sinks.remove(&peer.pid).unwrap();
            if let Some(link) = &daemon.qt_host {
                for id in sink.calls {
                    let _ = link.send_telecom_update(peer.pid, &pengudroid_proto::CallUpdate::disconnected(id));
                }
            }
        }
    }
    let removed = daemon.services.lock().unwrap().remove_owned_by(peer.pid);
    if !removed.is_empty() {
        crate::info!(
            "connection pid {} closed; dropped {} service(s)",
            peer.pid,
            removed.len()
        );
    }
    // A guest's surface outlives its connection in the graphics table until the
    // compositor destroys it, so a dead sink would keep `surface_id: 0` input
    // pointing at a window nobody draws into — the next guest then never sees a
    // tap that was meant for it.
    let mut sinks = daemon.input_sinks.lock().unwrap();
    let before = sinks.len();
    sinks.retain(|_, sink| sink.connection_id != peer.connection_id);
    if sinks.len() != before {
        crate::info!(
            "connection {} (pid {}) closed; dropped its input sink",
            peer.connection_id,
            peer.pid
        );
    }
}

/// ART bring-up is supervised through `launcher -> art-test -> __art`. The
/// loading surface belongs to the launcher until the guest's input subscription
/// attaches it. Allow the guest to configure the surface in the meantime, but
/// restrict this to real process ancestry, not unrelated broker clients.
fn same_process_or_descendant(pid: i32, ancestor: i32) -> bool {
    if pid <= 0 || ancestor <= 0 {
        return false;
    }
    let mut current = pid;
    for _ in 0..32 {
        if current == ancestor {
            return true;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{current}/stat")) else {
            return false;
        };
        // The command inside parentheses may contain spaces. Everything after
        // its final ')' starts with `state ppid`; select the second field.
        let Some(end_of_command) = stat.rfind(')') else {
            return false;
        };
        let Some(parent) = stat[end_of_command + 1..]
            .split_whitespace()
            .nth(1)
            .and_then(|value| value.parse::<i32>().ok())
        else {
            return false;
        };
        if parent <= 1 || parent == current {
            return false;
        }
        current = parent;
    }
    false
}

fn combined_power_state(leases: &HashMap<i32, (u64, u8)>) -> u8 {
    leases.values().fold(0, |all, (_, flags)| all | flags)
}

fn set_guest_power(daemon: &Daemon, peer: &Peer, surface: u32, flags: u8) -> Result<(), &'static str> {
    let link = daemon.qt_host.as_ref().ok_or("no Qt host for Android power requests")?;
    if !peer.pid_verified || flags & !pengudroid_proto::POWER_MASK != 0 {
        return Err("invalid Android power request");
    }
    let mut leases = daemon.power_leases.lock().unwrap();
    match leases.get(&peer.pid) {
        Some((id, _)) if *id != peer.connection_id => return Err("guest already has a power lease"),
        None if flags != 0 => {
            // Application.onCreate can take a lock before EGL takes over the
            // loading surface. Authorize its verified launcher descendant too.
            let owner = daemon.surface_owner.lock().unwrap().get(&surface).copied();
            if !owner.is_some_and(|owner| same_process_or_descendant(peer.pid, owner)) {
                return Err("Android power request requires a guest surface");
            }
        }
        _ => {}
    }
    if flags == 0 {
        leases.remove(&peer.pid);
    } else {
        leases.insert(peer.pid, (peer.connection_id, flags));
    }
    link.set_power_state(combined_power_state(&leases));
    Ok(())
}

fn set_guest_status_bar(daemon: &Daemon, peer: &Peer, surface: u32, hidden: bool) -> Result<(), &'static str> {
    let link = daemon.qt_host.as_ref().ok_or("no Qt host for Android status bar requests")?;
    if !peer.pid_verified || surface == 0 {
        return Err("invalid Android status bar request");
    }
    let mut lease = daemon.status_bar_lease.lock().unwrap();
    if !hidden {
        // A release from a displaced connection can't undo the current policy.
        if lease.take_if(|current| *current == (peer.connection_id, surface)).is_some() {
            link.send_status_bar(surface, false).map_err(|_| "Qt host disconnected")?;
        }
        return Ok(());
    }
    let owner = daemon.surface_owner.lock().unwrap().get(&surface).copied();
    if !owner.is_some_and(|owner| same_process_or_descendant(peer.pid, owner))
        || !daemon.graphics.lock().unwrap().as_ref().is_some_and(|gfx| gfx.is_toplevel(surface))
    {
        return Err("Android status bar request requires a guest root surface");
    }
    link.send_status_bar(surface, true).map_err(|_| "Qt host disconnected")?;
    *lease = Some((peer.connection_id, surface));
    Ok(())
}

/// Dispatch one message. Returns `(reply, fds_to_send, should_close)`.
fn handle(
    daemon: &Arc<Daemon>,
    peer: &Peer,
    inbox: &Sender<Message>,
    msg: Message,
) -> (Option<Message>, Vec<OwnedFd>, bool) {
    let cli_pid = peer.pid;
    match msg {
        Message::Ping => (Some(Message::Pong), vec![], false),
        Message::Hello { .. } | Message::Welcome { .. } => (None, vec![], false),
        Message::ClipboardText { .. } => (
            Some(Message::Error {
                code: -22,
                message: "unexpected clipboard reply".into(),
            }),
            vec![],
            false,
        ),

        Message::SubscribeInput { surface_id } => {
            // An early loading surface is created by the launcher. The first
            // guest subscription is its attach operation: transfer ownership
            // so PresentShm/Dmabuf and compositor close events target the ART
            // process rather than being rejected as the launcher's window.
            if daemon
                .surface_owner
                .lock()
                .unwrap()
                .contains_key(&surface_id)
            {
                daemon.remember_surface_owner(surface_id, peer.pid);
                crate::info!("surface {surface_id} attached to guest {}", peer.pid);
            }
            let wake = peer.input_wake.get_or_init(|| InputWake::new().map(Arc::new));
            daemon.input_sinks.lock().unwrap().insert(
                surface_id,
                InputSink {
                    pid: peer.pid,
                    connection_id: peer.connection_id,
                    inbox: inbox.clone(),
                    wake: wake.clone(),
                },
            );
            crate::info!(
                "pid {} subscribed to input on surface {surface_id}",
                peer.pid
            );
            (Some(Message::Ack), vec![], false)
        }
        // A *client* sending `InputEvent` is an injection request: the daemon
        // broadcasts it to whatever subscribed for that surface. Guests never
        // send these (the compositor feeds them), so the two directions do not
        // collide. `surface_id == 0` means "the surface under the pointer".
        Message::InputEvent { surface_id, event } => {
            let sinks = daemon.input_sinks.lock().unwrap();
            let target = if surface_id != 0 {
                Some(surface_id).filter(|id| sinks.contains_key(id))
            } else {
                let focused = {
                    let guard = daemon.graphics.lock().unwrap();
                    guard.as_ref().and_then(|g| g.focused_surface())
                };
                // Prefer the surface the compositor says is focused, but only if
                // a live connection is listening: a surface whose guest is gone
                // still sits in the graphics table and would swallow the event.
                focused
                    .filter(|id| sinks.contains_key(id))
                    .or_else(|| sinks.keys().max().copied())
            };
            if let Some(id) = target {
                if let Some(sink) = sinks.get(&id) {
                    match &event {
                        pengudroid_proto::InputKind::CommitText { text }
                        | pengudroid_proto::InputKind::PreeditText { text } => {
                            crate::info!("injected text ({} bytes) on surface {id}", text.len(),)
                        }
                        _ => crate::info!("injected {:?} on surface {id}", event),
                    }
                    sink.send_event(id, event);
                }
            } else {
                crate::warn!("input injected but no surface is known");
            }
            (Some(Message::Ack), vec![], false)
        }

        Message::GetProp { name } => {
            let props = daemon.props.lock().unwrap();
            let value = props.get(&name).map(|s| s.to_string());
            (Some(Message::PropValue { name, value }), vec![], false)
        }

        Message::SetProp { name, value } => {
            let result = daemon.props.lock().unwrap().set(&name, &value);
            match result {
                Ok(()) => {
                    crate::debug!("setprop {name}={value}");
                    (Some(Message::Ack), vec![], false)
                }
                Err(message) => (
                    Some(Message::Error {
                        code: -libc::EPERM,
                        message,
                    }),
                    vec![],
                    false,
                ),
            }
        }

        Message::ListProps => {
            let props = daemon.props.lock().unwrap();
            let pairs: Vec<(String, String)> =
                props.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            (
                Some(Message::PropList { pairs, more: false }),
                vec![],
                false,
            )
        }

        Message::ListServices => {
            let services = daemon.services.lock().unwrap();
            let list = services
                .list()
                .into_iter()
                .map(|(name, iface, handle)| (name.to_string(), iface.to_string(), handle))
                .collect();
            (Some(Message::ServiceList { services: list }), vec![], false)
        }

        Message::AllocShmem { name, size } => match AshmemRegion::create(&name, size) {
            Ok(region) => {
                let fd = match region.try_clone_fd() {
                    Ok(fd) => fd,
                    Err(e) => {
                        return (
                            Some(Message::Error {
                                code: -5,
                                message: format!("dup fd: {e}"),
                            }),
                            vec![],
                            false,
                        )
                    }
                };
                let seam = region.seal().is_ok();
                daemon
                    .shmem_regions
                    .lock()
                    .unwrap()
                    .push((name.clone(), size));
                crate::info!("allocated ashmem '{name}' ({size} bytes)");
                (
                    Some(Message::ShmemAllocd { name, size, seam }),
                    vec![fd],
                    false,
                )
            }
            Err(e) => (
                Some(Message::Error {
                    code: -12,
                    message: format!("ashmem create: {e}"),
                }),
                vec![],
                false,
            ),
        },

        Message::RegisterService { name, iface } => {
            let handle = daemon.services.lock().unwrap().register_guest(
                &name,
                &iface,
                inbox.clone(),
                cli_pid,
            );
            match handle {
                Some(handle) => {
                    crate::info!(
                        "guest {cli_pid} registered service '{name}' ({iface}) -> handle {handle}"
                    );
                    (Some(Message::ServiceRegistered { handle }), vec![], false)
                }
                None => (
                    Some(Message::Error {
                        code: -17,
                        message: format!("service '{name}' is already provided by the platform"),
                    }),
                    vec![],
                    false,
                ),
            }
        }

        Message::BinderTransact {
            handle,
            code,
            flags,
            data,
        } => {
            let owner = daemon.services.lock().unwrap().guest_owner(handle).cloned();
            match owner {
                Some(owner) => forward_guest_call(peer, &owner, code, data),
                None => {
                    let reply = daemon
                        .services
                        .lock()
                        .unwrap()
                        .transact(handle, code, flags, &data);
                    let reply = crate::stubs::clamp(reply);
                    (
                        Some(Message::BinderReply {
                            status: reply.status,
                            data: reply.data,
                        }),
                        vec![],
                        false,
                    )
                }
            }
        }

        Message::GuestCallReply { status, data } => {
            peer.pending
                .lock()
                .unwrap()
                .push(Message::BinderReply { status, data });
            (None, vec![], false)
        }

        Message::CreateSurface {
            width,
            height,
            title,
        } => {
            let mut guard = daemon.graphics.lock().unwrap();
            let Some(gfx) = guard.as_mut() else {
                return (
                    Some(Message::Error {
                        code: -19,
                        message: "graphics unavailable (no Wayland session)".into(),
                    }),
                    vec![],
                    false,
                );
            };
            let (w, h) = if width == 0 || height == 0 {
                gfx.output_surface_size()
                    .unwrap_or((DEFAULT_SURFACE_W, DEFAULT_SURFACE_H))
            } else {
                (width, height)
            };
            match gfx.create_toplevel(w, h, &title) {
                Some(info) => {
                    let fd = gfx.surface_fd(info.id);
                    daemon.remember_surface_owner(info.id, peer.pid);
                    daemon
                        .surface_creators
                        .lock()
                        .unwrap()
                        .insert(info.id, peer.pid);
                    crate::info!("created surface {} '{}' {}×{}", info.id, title, w, h);
                    let reply = Message::SurfaceCreated {
                        surface_id: info.id,
                        shm_name: info.shm_name,
                        stride: info.stride,
                        size: info.size,
                        format: info.format,
                    };
                    (Some(reply), fd.into_iter().collect(), false)
                }
                None => (
                    Some(Message::Error {
                        code: -19,
                        message: "surface creation failed".into(),
                    }),
                    vec![],
                    false,
                ),
            }
        }

        Message::CreateSurfaceView { parent, control, layout } => {
            let [x, y, right, bottom] = layout.rect;
            let error = |message: &str| {
                (Some(Message::Error { code: -22, message: message.into() }), vec![], false)
            };
            let Some(link) = daemon.qt_host.as_ref() else {
                return error("ordered SurfaceViews require the Qt host");
            };
            let mut guard = daemon.graphics.lock().unwrap();
            let Some(gfx) = guard.as_mut() else { return error("no graphics backend") };
            if !daemon.owns_surface(parent, peer.pid) || !gfx.is_toplevel(parent) {
                return error("SurfaceView requires an owned root");
            }
            let width = right.saturating_sub(x);
            let height = bottom.saturating_sub(y);
            if control == 0 || !(1..=32768).contains(&width) || !(1..=32768).contains(&height) {
                return error("invalid SurfaceView geometry or control");
            }
            let Some(surface_id) = gfx.create_subsurface(parent, x, y, width as u32, height as u32)
            else { return error("SurfaceView creation failed") };
            // Layout and order must precede the first buffer, regardless of which
            // of the app's render threads wins the first swap.
            link.send_surface_order(surface_id, layout.sub_layer, control, layout.window_root);
            drop(guard);
            daemon.remember_surface_owner(surface_id, peer.pid);
            (Some(Message::SubsurfaceCreated { surface_id }), vec![], false)
        }

        Message::CreateSubsurface {
            parent_pid,
            x,
            y,
            width,
            height,
            native_window,
        } => {
            // The GL shim creates the window surface, so the guest asking for a
            // child layer only knows its own pid. Pick the most recent live
            // toplevel, never another video layer belonging to that pid.
            let mut guard = daemon.graphics.lock().unwrap();
            let parent = {
                let owners = daemon.surface_owner.lock().unwrap();
                owners
                    .iter()
                    .filter(|(id, pid)| {
                        **pid == parent_pid
                            && guard.as_ref().is_some_and(|gfx| gfx.is_toplevel(**id))
                    })
                    .map(|(id, _)| *id)
                    .max()
            };
            let Some(parent) = parent else {
                return (
                    Some(Message::Error {
                        code: -2,
                        message: format!("pid {parent_pid} has no surface"),
                    }),
                    vec![],
                    false,
                );
            };
            let (created, key) = {
                let mut layers = daemon.window_layers.lock().unwrap();
                // HWUI creates the layer using the ANativeWindow alias;
                // apphost publishes position on Surface.mNativeObject.
                // Bind to the actual registered root, not its placeholder.
                let mut key = native_window;
                if daemon.qt_host.is_some() {
                    let resolved = Daemon::window_layer_key(&layers, native_window, parent_pid);
                    if layers
                        .get(&resolved)
                        .is_some_and(|l| l.pid == parent_pid && l.visible && l.window_type > 1)
                    {
                        key = resolved;
                    }
                }
                let layer = layers.get_mut(&key).filter(|l| l.pid == parent_pid);
                // The observer can publish a corrected origin after gleshim
                // resolved the window but before it creates the subsurface.
                let (x, y) = layer
                    .as_ref()
                    .filter(|l| {
                        daemon.qt_host.is_some()
                            && l.visible
                            && l.frame[2] > l.frame[0]
                            && l.frame[3] > l.frame[1]
                    })
                    .map_or((x, y), |l| {
                        (
                            l.frame[0].saturating_sub(l.surface_insets[0].max(0)),
                            l.frame[1].saturating_sub(l.surface_insets[1].max(0)),
                        )
                    });
                let created = guard.as_mut()
                    .and_then(|gfx| gfx.create_subsurface(parent, x, y, width, height));
                if let (Some(surface_id), Some(layer)) = (created, layer) {
                    layer.surface_id = surface_id;
                    // Publish the stable ViewRoot before a queued frame can
                    // reach Qt. A popup may replace its producer mid-video.
                    if let Some(link) = &daemon.qt_host {
                        link.send_surface_order(surface_id, 0, 0, layer.root_id as u32);
                    }
                }
                (created, key)
            };
            drop(guard);
            match created {
                Some(surface_id) => {
                    daemon.remember_surface_owner(surface_id, parent_pid);
                    if daemon.qt_host.is_some() && key != 0 {
                        daemon.replay_wlegl_layer(key, parent_pid);
                    }
                    (
                        Some(Message::SubsurfaceCreated { surface_id }),
                        vec![],
                        false,
                    )
                }
                None => (
                    Some(Message::Error {
                        code: -19,
                        message: "subsurface creation failed".into(),
                    }),
                    vec![],
                    false,
                ),
            }
        }

        Message::RegisterWindowLayer {
            native_window,
            root_id,
            window_type,
            visible,
            frame,
            surface_insets,
        } => {
            if native_window == 0 {
                return (
                    Some(Message::Error {
                        code: -22,
                        message: "native window is null".into(),
                    }),
                    vec![],
                    false,
                );
            }
            let generation = daemon
                .next_window_generation
                .fetch_add(1, Ordering::Relaxed);
            let previous = {
                let mut layers = daemon.window_layers.lock().unwrap();
                let previous = layers.get(&native_window).copied().unwrap_or_default();
                layers.insert(native_window, WindowLayerState {
                    root_id,
                    window_type,
                    visible,
                    pid: peer.pid,
                    surface_id: previous.surface_id,
                    generation,
                    frame,
                    surface_insets,
                });
                previous
            };
            if daemon.qt_host.is_some() && visible && window_type > 1
                && previous.surface_id != 0 && frame[2] > frame[0] && frame[3] > frame[1]
                && (previous.frame != frame || previous.surface_insets != surface_insets)
            {
                if let Some(gfx) = daemon.graphics.lock().unwrap().as_mut() {
                    gfx.set_subsurface_position(
                        previous.surface_id,
                        frame[0].saturating_sub(surface_insets[0].max(0)),
                        frame[1].saturating_sub(surface_insets[1].max(0)),
                    );
                }
            }
            if !visible && window_type > 1 && previous.surface_id != 0 {
                if let Some(gfx) = daemon.graphics.lock().unwrap().as_mut() {
                    if gfx.is_subsurface(previous.surface_id) {
                        gfx.hide_subsurface(previous.surface_id);
                    } else {
                        gfx.destroy_surface(previous.surface_id);
                    }
                }
                daemon
                    .input_sinks
                    .lock()
                    .unwrap()
                    .remove(&previous.surface_id);
                crate::info!(
                    "Android popup surface {} retired with its ViewRoot",
                    previous.surface_id
                );
            }
            // Visibility releases a queued base frame, or leaves a popup
            // waiting for its own surface. Retirement drops deferred frames.
            daemon.replay_wlegl_layer(native_window, peer.pid);
            (Some(Message::Ack), vec![], false)
        }

        Message::ResolveWindowLayer {
            native_window,
            presenter_serial,
        } => {
            if presenter_serial != 0 {
                daemon
                    .window_presenters
                    .lock()
                    .unwrap()
                    .insert((peer.pid, native_window), presenter_serial);
            }
            let mut layers = daemon.window_layers.lock().unwrap();
            let key = Daemon::window_layer_key(&layers, native_window, peer.pid);
            let layer = layers
                .get(&key)
                .filter(|layer| layer.pid == peer.pid)
                .copied();
            if layer.is_none() && native_window != 0 && !layers.contains_key(&native_window) {
                // Resolve can run before ViewRoot metadata reaches apphost. Keep
                // an explicit invisible placeholder so a not-yet-registered
                // HWUI FBO cannot replace the previous visible main frame.
                // RegisterWindowLayer replaces this entry with the real
                // generation/type/visibility as soon as Android publishes it.
                layers.insert(
                    native_window,
                    WindowLayerState {
                        pid: peer.pid,
                        ..WindowLayerState::default()
                    },
                );
            }
            drop(layers);
            (
                Some(Message::WindowLayer {
                    native_window,
                    root_id: layer.map(|l| l.root_id).unwrap_or(0),
                    window_type: layer.map(|l| l.window_type).unwrap_or(0),
                    visible: layer.map(|l| l.visible).unwrap_or(false),
                    frame: layer.map(|l| l.frame).unwrap_or([0; 4]),
                    surface_insets: layer.map(|l| l.surface_insets).unwrap_or([0; 4]),
                }),
                vec![],
                false,
            )
        }

        Message::SetSurfaceOptions {
            surface_id,
            fps_meter,
        } => {
            // eglMakeCurrent configures the loading surface on the render
            // connection. SubscribeInput transfers ownership on a different
            // connection, and either message can reach the broker first.
            let owner = daemon
                .surface_owner
                .lock()
                .unwrap()
                .get(&surface_id)
                .copied();
            let ok = owner.is_some_and(|owner| same_process_or_descendant(peer.pid, owner))
                && daemon
                    .graphics
                    .lock()
                    .unwrap()
                    .as_mut()
                    .is_some_and(|gfx| gfx.set_surface_options(surface_id, fps_meter));
            if ok {
                (Some(Message::Ack), vec![], false)
            } else {
                (
                    Some(Message::Error {
                        code: -22,
                        message: "surface is unavailable or belongs to another process".into(),
                    }),
                    vec![],
                    false,
                )
            }
        }

        Message::SetSurfaceStatus { surface_id, status } => {
            let mut graphics = daemon.graphics.lock().unwrap();
            let owned = daemon
                .surface_owner
                .lock()
                .unwrap()
                .get(&surface_id)
                .copied()
                .is_some_and(|owner| same_process_or_descendant(peer.pid, owner));
            let ok = owned
                && graphics
                    .as_mut()
                    .is_some_and(|gfx| gfx.set_surface_status(surface_id, status));
            if ok {
                (Some(Message::Ack), vec![], false)
            } else {
                (
                    Some(Message::Error {
                        code: -22,
                        message: "surface is unavailable or belongs to another process".into(),
                    }),
                    vec![],
                    false,
                )
            }
        }

        // A guest's implicit file-selection intent. The Qt host owns the
        // window, so it opens the system picker; remember which connection
        // asked so `FilePickResult` can be routed back to it.
        Message::FilePickRequest { surface_id, action, mime } => {
            let owned = daemon
                .surface_owner
                .lock()
                .unwrap()
                .get(&surface_id)
                .copied()
                .is_some_and(|owner| same_process_or_descendant(peer.pid, owner));
            let sent = owned
                && daemon
                    .qt_host
                    .as_ref()
                    .is_some_and(|link| link.send_file_pick(surface_id, &action, &mime).is_ok());
            if sent {
                daemon.file_pick_sinks.lock().unwrap().insert(
                    surface_id,
                    (peer.pid, peer.connection_id, inbox.clone()),
                );
                crate::info!(
                    "file pick request for surface {surface_id}: action={action} mime={mime}"
                );
                (Some(Message::Ack), vec![], false)
            } else {
                (
                    Some(Message::Error {
                        code: -22,
                        message: "the Qt host cannot show a file picker for this surface".into(),
                    }),
                    vec![],
                    false,
                )
            }
        }
        // A `FilePickResult` arriving from a client is an injection request for
        // tests; forward it to whichever guest is waiting on the surface.
        Message::FilePickResult { surface_id, path } => {
            let sinks = daemon.file_pick_sinks.lock().unwrap();
            let target = if surface_id != 0 {
                Some(surface_id).filter(|id| sinks.contains_key(id))
            } else {
                sinks.keys().max().copied()
            };
            match target.and_then(|id| sinks.get(&id)) {
                Some((_, _, tx)) => {
                    let _ = tx.send(Message::FilePickResult {
                        surface_id,
                        path,
                    });
                    (Some(Message::Ack), vec![], false)
                }
                None => (
                    Some(Message::Error {
                        code: -22,
                        message: "no guest is waiting for a file selection".into(),
                    }),
                    vec![],
                    false,
                ),
            }
        }

        Message::SurfaceGeometry { surface_id, .. } => {
            let mut guard = daemon.graphics.lock().unwrap();
            let reply = match guard.as_mut() {
                None => Message::Error {
                    code: -19,
                    message: "graphics unavailable".into(),
                },
                Some(gfx) => match gfx.surface_geometry(surface_id) {
                    Some((width, height, display_width, display_height)) => {
                        Message::SurfaceGeometry {
                            surface_id,
                            width,
                            height,
                            display_width,
                            display_height,
                        }
                    }
                    // A caller polling a window that is being replaced sees this
                    // between surfaces; it is not an error worth reporting.
                    None => Message::Error {
                        code: -3,
                        message: format!("no surface {surface_id}"),
                    },
                },
            };
            (Some(reply), vec![], false)
        }

        Message::SetWindowState { surface_id, state } => {
            // A window state is not a per-process secret the way pixels are: the
            // host asks for it from its own connection, exactly like input.
            if state & !pengudroid_proto::WINDOW_STATE_KNOWN != 0 {
                return (
                    Some(Message::Error {
                        code: -22,
                        message: format!("unknown window state bits {state:#x}"),
                    }),
                    vec![],
                    false,
                );
            }
            let mut guard = daemon.graphics.lock().unwrap();
            let ok = guard
                .as_mut()
                .is_some_and(|gfx| gfx.set_window_state(surface_id, state));
            if ok {
                (Some(Message::Ack), vec![], false)
            } else {
                (
                    Some(Message::Error {
                        code: -3,
                        message: format!("no surface {surface_id}"),
                    }),
                    vec![],
                    false,
                )
            }
        }

        Message::SetPointerLock { surface_id, locked } => {
            let mut graphics = daemon.graphics.lock().unwrap();
            // `0` means "my window that has the focus": an app can own several
            // surfaces (video layers, dialogs) and only the focused one can
            // hold an active lock.
            let surface_id = if surface_id != 0 {
                surface_id
            } else if locked {
                graphics
                    .as_ref()
                    .and_then(|gfx| gfx.focused_surface())
                    .unwrap_or(0)
            } else {
                // Releasing must work after the focus moved elsewhere.
                graphics
                    .as_ref()
                    .and_then(|gfx| gfx.pointer_lock_surface())
                    .unwrap_or(0)
            };
            if !locked && surface_id == 0 {
                // Nothing is locked: the release is already true.
                return (Some(Message::Ack), vec![], false);
            }
            let owned = daemon
                .surface_owner
                .lock()
                .unwrap()
                .get(&surface_id)
                .copied()
                == Some(peer.pid);
            let ok = owned
                && graphics
                    .as_mut()
                    .is_some_and(|gfx| gfx.set_pointer_lock(surface_id, locked));
            if ok {
                (Some(Message::Ack), vec![], false)
            } else {
                (Some(Message::Error { code: -95, message: "the pointer cannot be locked: the surface is not this process's, or the compositor lacks pointer-constraints/relative-pointer".into() }), vec![], false)
            }
        }

        Message::SetImeState {
            surface_id,
            visible,
        } => {
            let owned = daemon
                .surface_owner
                .lock()
                .unwrap()
                .get(&surface_id)
                .copied()
                == Some(peer.pid);
            if !owned {
                return (
                    Some(Message::Error {
                        code: -22,
                        message: "IME state requested for another process's surface".into(),
                    }),
                    vec![],
                    false,
                );
            }
            let result = daemon
                .graphics
                .lock()
                .unwrap()
                .as_mut()
                .ok_or_else(|| "graphics unavailable".to_string())
                .and_then(|gfx| gfx.set_ime_state(surface_id, visible));
            match result {
                Ok(()) => (Some(Message::Ack), vec![], false),
                Err(message) => (Some(Message::Error { code: -19, message }), vec![], false),
            }
        }

        Message::GuestPower { surface_id, flags } => {
            let reply = match set_guest_power(daemon, peer, surface_id, flags) {
                Ok(()) => Message::Ack,
                Err(message) => Message::Error { code: -22, message: message.into() },
            };
            (Some(reply), vec![], false)
        }

        Message::GuestStatusBar { surface_id, hidden } => {
            let reply = match set_guest_status_bar(daemon, peer, surface_id, hidden) {
                Ok(()) => Message::Ack,
                Err(message) => Message::Error { code: -22, message: message.into() },
            };
            (Some(reply), vec![], false)
        }

        Message::TelecomWatch { surface_id } => {
            let owner = daemon.surface_owner.lock().unwrap().get(&surface_id).copied();
            let allowed = peer.pid_verified
                && owner.is_some_and(|owner| same_process_or_descendant(peer.pid, owner))
                && daemon.qt_host.as_ref().is_some_and(|link| link.telecom_ready());
            let mut sinks = daemon.telecom_sinks.lock().unwrap();
            if allowed && !sinks.contains_key(&peer.pid) {
                sinks.insert(peer.pid, TelecomSink {
                    connection_id: peer.connection_id,
                    tx: inbox.clone(),
                    calls: Default::default(),
                });
                (Some(Message::Ack), vec![], false)
            } else {
                (Some(Message::Error { code: -19, message: "Aurora Call API unavailable for this guest".into() }), vec![], false)
            }
        }

        // Updates and system actions share the dedicated watch connection.
        // Updates are one-way so actions never interleave with an Ack.
        Message::TelecomUpdate { call } => {
            let mut sinks = daemon.telecom_sinks.lock().unwrap();
            if let Some(sink) = sinks.get_mut(&peer.pid).filter(|sink| sink.connection_id == peer.connection_id) {
                if call.is_valid() {
                    if call.state == pengudroid_proto::CallState::Disconnected {
                        if sink.calls.remove(&call.id) {
                            if let Some(link) = &daemon.qt_host {
                                let _ = link.send_telecom_update(peer.pid, &call);
                            }
                        }
                    } else if sink.calls.contains(&call.id) || sink.calls.len() < pengudroid_proto::MAX_GUEST_CALLS {
                        sink.calls.insert(call.id);
                        if let Some(link) = &daemon.qt_host {
                            let _ = link.send_telecom_update(peer.pid, &call);
                        }
                    }
                }
            }
            (None, vec![], false)
        }

        Message::TelecomAction { .. } => (None, vec![], false),

        Message::GuestNotification { surface_id, update } => {
            // Posting from Application.onCreate precedes EGL attaching the
            // pre-created surface, which still belongs to the guest's launcher.
            let owner = daemon.surface_owner.lock().unwrap().get(&surface_id).copied();
            let allowed = peer.pid_verified
                && owner.is_some_and(|owner| same_process_or_descendant(peer.pid, owner));
            let result = if !allowed {
                Err("notification request requires a guest surface".into())
            } else if let Some(link) = daemon.qt_host.as_ref() {
                link.send_notification(peer.pid, &update)
            } else {
                Err("no Qt host for local notifications".into())
            };
            match result {
                Ok(()) => (Some(Message::Ack), vec![], false),
                Err(message) => (Some(Message::Error { code: -22, message }), vec![], false),
            }
        }

        Message::OpenWebUrl { surface_id, url } => {
            let result = if !peer.pid_verified || !daemon.owns_surface(surface_id, peer.pid) {
                Err("web link request requires an owned surface".into())
            } else if let Some(link) = daemon.qt_host.as_ref() {
                link.send_open_web_url(&url)
            } else {
                Err("no Qt host for web link request".into())
            };
            match result {
                Ok(()) => (Some(Message::Ack), vec![], false),
                Err(message) => (Some(Message::Error { code: -22, message }), vec![], false),
            }
        }

        Message::TextMenuState { surface_id, request, actions, toolbar_window } => {
            let owned = peer.pid_verified && daemon.owns_surface(surface_id, peer.pid);
            let result = if !owned || actions & !pengudroid_proto::TEXT_MENU_MASK != 0 {
                Err("invalid or unowned text menu".into())
            } else if let Some(link) = daemon.qt_host.as_ref() {
                let toolbar_surface = daemon.window_layers.lock().unwrap()
                    .get(&toolbar_window)
                    .filter(|layer| layer.visible && layer.pid == peer.pid)
                    .map_or(0, |layer| layer.surface_id);
                link.send_text_menu_state(surface_id, request, actions, toolbar_surface)
            } else {
                Err("no Qt host for text menu".into())
            };
            match result {
                Ok(()) => (Some(Message::Ack), vec![], false),
                Err(message) => (Some(Message::Error { code: -19, message }), vec![], false),
            }
        }

        Message::ClipboardSet { surface_id, text } => {
            let owned = (daemon.qt_host.is_none() || peer.pid_verified)
                && daemon.owns_surface(surface_id, peer.pid);
            let result = if owned {
                if let Some(link) = daemon.qt_host.as_ref() {
                    link.clipboard(crate::qthost::ClipboardOp::Set(&text)).map(|_| ())
                } else {
                    daemon.graphics.lock().unwrap().as_mut()
                        .ok_or_else(|| "graphics unavailable".to_string())
                        .and_then(|gfx| gfx.clipboard_set(text))
                }
            } else {
                Err("clipboard write requested for another process's surface".into())
            };
            match result {
                Ok(()) => (Some(Message::Ack), vec![], false),
                Err(message) => (Some(Message::Error { code: -19, message }), vec![], false),
            }
        }
        Message::ClipboardGet { surface_id } => {
            let owned = (daemon.qt_host.is_none() || peer.pid_verified)
                && daemon.owns_surface(surface_id, peer.pid);
            let result = if owned {
                if let Some(link) = daemon.qt_host.as_ref() {
                    link.clipboard(crate::qthost::ClipboardOp::Get).and_then(|text| {
                        if text.is_empty() {
                            Err("clipboard is empty".into())
                        } else {
                            Ok(text)
                        }
                    })
                } else {
                    daemon.graphics.lock().unwrap().as_mut()
                        .ok_or_else(|| "graphics unavailable".to_string())
                        .and_then(|gfx| gfx.clipboard_read())
                }
            } else {
                Err("clipboard read requested for another process's surface".into())
            };
            match result {
                Ok(text) => (Some(Message::ClipboardText { text }), vec![], false),
                Err(message) => (Some(Message::Error { code: -19, message }), vec![], false),
            }
        }
        Message::ClipboardClear { surface_id } => {
            let owned = (daemon.qt_host.is_none() || peer.pid_verified)
                && daemon.owns_surface(surface_id, peer.pid);
            let result = if owned {
                if let Some(link) = daemon.qt_host.as_ref() {
                    link.clipboard(crate::qthost::ClipboardOp::Clear).map(|_| ())
                } else {
                    daemon.graphics.lock().unwrap().as_mut()
                        .ok_or_else(|| "graphics unavailable".to_string())
                        .and_then(|gfx| gfx.clipboard_clear())
                }
            } else {
                Err("clipboard clear requested for another process's surface".into())
            };
            match result {
                Ok(()) => (Some(Message::Ack), vec![], false),
                Err(message) => (Some(Message::Error { code: -19, message }), vec![], false),
            }
        }

        Message::WindowScene { surface_id, planes } => {
            let valid = !planes.is_empty()
                && planes.len() <= pengudroid_proto::MAX_SCENE_WINDOWS
                && planes.iter().any(|p| p.root == 0)
                && planes.iter().enumerate().all(|(i, p)| {
                    !planes[..i].iter().any(|prev| prev.root == p.root)
                })
                && daemon.owns_surface(surface_id, peer.pid)
                && daemon.graphics.lock().unwrap().as_ref()
                    .is_some_and(|gfx| gfx.is_toplevel(surface_id));
            let sent = valid && daemon.qt_host.as_ref()
                .is_some_and(|link| link.send_window_scene(surface_id, &planes).is_ok());
            let reply = if sent { Message::Ack } else {
                Message::Error { code: -22, message: "invalid or unavailable Qt window scene".into() }
            };
            (Some(reply), vec![], false)
        }

        Message::SetSurfaceViewRect { surface_id, rect } => {
            let ok = daemon.owns_surface(surface_id, peer.pid)
                && daemon.graphics.lock().unwrap().as_mut()
                    .is_some_and(|gfx| gfx.set_surface_view_rect(surface_id, rect));
            if ok {
                (Some(Message::Ack), vec![], false)
            } else {
                (Some(Message::Error {
                    code: -22,
                    message: "invalid or unowned Qt surface destination".into(),
                }), vec![], false)
            }
        }

        Message::SetSubsurfacePosition { surface_id, x, y } => {
            let mut guard = daemon.graphics.lock().unwrap();
            let ok = match guard.as_mut() {
                Some(gfx) => gfx.set_subsurface_position(surface_id, x, y),
                None => false,
            };
            if ok {
                (Some(Message::Ack), vec![], false)
            } else {
                (
                    Some(Message::Error {
                        code: -19,
                        message: format!("surface {surface_id} is not a subsurface"),
                    }),
                    vec![],
                    false,
                )
            }
        }

        Message::ReleaseSurfaceBuffers { surface_id } => {
            // Only drop this window's cached buffers; the (early) Wayland
            // surface stays owned by the daemon.
            if let Some(gfx) = daemon.graphics.lock().unwrap().as_mut() {
                gfx.release_wlegl_buffers(surface_id);
            }
            (Some(Message::Ack), Vec::new(), false)
        }
        Message::DestroySurface { surface_id } => {
            let mut guard = daemon.graphics.lock().unwrap();
            let hidden = guard.as_mut().is_some_and(|gfx| {
                gfx.is_subsurface(surface_id) && gfx.hide_subsurface(surface_id)
            });
            let destroyed = if hidden {
                false
            } else {
                match guard.as_mut() {
                    Some(gfx) => gfx.destroy_surface(surface_id),
                    None => false,
                }
            };
            // destroy_surface also retires descendants; don't leave their
            // ownership entries behind after an EGL window is replaced.
            daemon
                .surface_owner
                .lock()
                .unwrap()
                .retain(|id, _| guard.as_ref().is_some_and(|gfx| gfx.contains_surface(*id)));
            daemon
                .surface_creators
                .lock()
                .unwrap()
                .retain(|id, _| guard.as_ref().is_some_and(|gfx| gfx.contains_surface(*id)));
            if destroyed || hidden {
                daemon.input_sinks.lock().unwrap().remove(&surface_id);
                daemon
                    .window_layers
                    .lock()
                    .unwrap()
                    .retain(|_, layer| layer.surface_id != surface_id);
            }
            (Some(Message::Ack), vec![], false)
        }

        Message::PresentFrame { surface_id } => {
            let mut guard = daemon.graphics.lock().unwrap();
            let presented = match guard.as_mut() {
                Some(gfx) => gfx.present(surface_id),
                None => false,
            };
            // A frame for a surface that no longer exists (or whose window was
            // closed) is reported as an error so the guest stops repainting.
            if presented {
                (Some(Message::Ack), vec![], false)
            } else {
                (
                    Some(Message::Error {
                        code: -19,
                        message: format!("surface {surface_id} is gone or closed"),
                    }),
                    vec![],
                    false,
                )
            }
        }

        Message::RegisterProc {
            pid,
            package,
            component,
            surface_id,
        } => {
            let mut procs = daemon.procs.lock().unwrap();
            procs.retain(|p| p.pid != pid);
            procs.push(ProcInfo {
                pid,
                package,
                component,
                surface_id,
            });
            crate::info!("tracking guest pid {pid}");
            (Some(Message::Ack), vec![], false)
        }

        Message::UnregisterProc { pid } => {
            daemon.procs.lock().unwrap().retain(|p| p.pid != pid);
            let removed = daemon.services.lock().unwrap().remove_owned_by(pid);
            crate::debug!(
                "guest pid {pid} unregistered ({} service(s) dropped)",
                removed.len()
            );
            (Some(Message::Ack), vec![], false)
        }

        Message::ListProcs => {
            let mut procs = daemon.procs.lock().unwrap();
            procs.retain(|p| pid_alive(p.pid));
            (
                Some(Message::ProcList {
                    procs: procs.clone(),
                }),
                vec![],
                false,
            )
        }

        Message::RunApk {
            path,
            component,
            args,
        } => (
            Some(run_apk(daemon, &path, component, &args)),
            vec![],
            false,
        ),

        Message::QueryRun { pid } => {
            let mut spawned = daemon.spawned.lock().unwrap();
            let reply = match spawned.iter_mut().find(|r| r.pid == pid) {
                Some(run) => match run.status {
                    Some(exit) => {
                        // One collector: the reporter needs the status once.
                        run.reported = true;
                        Some(Message::RunStatus {
                            pid,
                            running: false,
                            exit_code: exit.code,
                            signal: exit.signal,
                        })
                    }
                    None => Some(Message::RunStatus {
                        pid,
                        running: pid_alive(pid),
                        exit_code: 0,
                        signal: 0,
                    }),
                },
                None => Some(Message::Error {
                    code: -3,
                    message: format!("pid {pid} was not started by RunApk"),
                }),
            };
            (reply, vec![], false)
        }

        Message::GetAudioRing => {
            let (rate, channels, size) = daemon.audio.params();
            match daemon.audio.dup_ring_fd() {
                Ok(fd) => (
                    Some(Message::AudioRing {
                        rate,
                        channels,
                        size,
                    }),
                    vec![fd],
                    false,
                ),
                Err(e) => (
                    Some(Message::Error {
                        code: -5,
                        message: format!("audio ring fd: {e}"),
                    }),
                    vec![],
                    false,
                ),
            }
        }

        Message::AudioWrite { offset, len } => match daemon.audio.write_ring(offset, len) {
            Ok(()) => (Some(Message::Ack), vec![], false),
            Err(e) => (
                Some(Message::Error {
                    code: -5,
                    message: e,
                }),
                vec![],
                false,
            ),
        },

        Message::Shutdown => {
            crate::info!("shutdown requested by client");
            SHUTDOWN.store(true, Ordering::Relaxed);
            (Some(Message::Goodbye), vec![], true)
        }
        Message::VideoDecoderOpen { .. }
        | Message::VideoPacket { .. }
        | Message::VideoDecoderFlush
        | Message::VideoDecoderClose
        | Message::VideoDecoderPoll
        | Message::VideoHeldOpen { .. }
        | Message::VideoHeldDecode { .. }
        | Message::VideoHeldPresent { .. }
        | Message::StreamCameraOpen { .. }
        | Message::StreamCameraDecode { .. }
        | Message::StreamCameraNativeOpen { .. }
        | Message::StreamCameraRelease { .. } => (
            Some(Message::Error {
                code: -22,
                message: "video decoding requires a connection-local session".into(),
            }),
            vec![],
            false,
        ),
        Message::PresentDmabuf { .. } | Message::PresentShm { .. } | Message::PresentYv12 { .. } => (
            Some(Message::Error {
                code: -22,
                message: "buffer presentation must carry an fd".into(),
            }),
            vec![],
            false,
        ),
        Message::Goodbye => (None, vec![], true),
        Message::Error { .. }
        | Message::ProcList { .. }
        | Message::ShmemAllocd { .. }
        | Message::ServiceRegistered { .. }
        | Message::BinderReply { .. }
        | Message::SurfaceCreated { .. }
        | Message::SubsurfaceCreated { .. }
        | Message::WindowLayer { .. }
        | Message::PropValue { .. }
        | Message::PropList { .. }
        | Message::ServiceList { .. }
        | Message::RunStatus { .. }
        | Message::GuestCall { .. }
        | Message::RunStarted { .. }
        | Message::AudioRing { .. }
        | Message::VideoDecoderReady
        | Message::VideoDecodeStatus { .. }
        | Message::VideoHeldFrame { .. }
        | Message::StreamCameraFrame { .. }
        | Message::StreamCameraNativeFrame { .. }
        | Message::Pong
        | Message::Ack => {
            crate::debug!("unexpected inbound message kind {:?}", msg.kind());
            (None, vec![], false)
        }
    }
}

include!("server_forward.rs");

/// Spawn `pengudroid __guest ...` for an APK, detached from the caller.
fn run_apk(
    daemon: &Arc<Daemon>,
    path: &str,
    component: Option<String>,
    args: &[String],
) -> Message {
    let Some(cli) = daemon.cli_path.clone() else {
        return Message::Error {
            code: -2,
            message: "the `pengudroid` CLI was not found next to the daemon \
                      (set PENGUDROID_CLI); RunApk needs it to fork guests"
                .into(),
        };
    };
    // `pengudroid start --demo` addresses the built-in demo with a marker path.
    let demo = path == "-";
    if !demo && !std::path::Path::new(path).exists() {
        return Message::Error {
            code: -2,
            message: format!("no such file: {path}"),
        };
    }
    // The CLI may ship without the executable bit (the Aurora regular profile
    // only allows /usr/bin/<package> to be executable): the Qt host marks such
    // packages with PENGUDROID_SPAWN_LOADER and every spawn goes through the
    // dynamic loader, which maps the binary regardless of its mode.
    let mut cmd = if let Some(loader) = std::env::var_os("PENGUDROID_SPAWN_LOADER") {
        let mut wrapped = std::process::Command::new(loader);
        wrapped.arg(&cli);
        wrapped
    } else {
        std::process::Command::new(&cli)
    };
    if demo {
        // The built-in demo is the EGL/Wayland exercise, not an Android app.
        cmd.arg("__guest").arg("--socket").arg(&daemon.socket_path);
        cmd.arg("--package")
            .arg("com.pengudroid.demo")
            .arg("--title")
            .arg("PenguDroid demo");
    } else {
        // A real APK has to go through `launch`, which is the path that runs it
        // under ART: `__guest` only opens a window and paints a gradient, so
        // nothing the GUI started ever executed the app.
        cmd.arg("launch").arg(path);
        if let Some(c) = &component {
            cmd.arg("--component").arg(c);
        }
        if !args.is_empty() {
            cmd.arg("--").args(args);
        }
        // `launch` needs a sysroot for the ART backend; inherit whatever the
        // daemon was started with.
        for var in ["PENGUDROID_ART_SYSROOT", "PENGUDROID_APK_SYSROOT"] {
            if let Some(v) = std::env::var_os(var) {
                cmd.env(var, v);
            }
        }
    }
    if demo {
        if let Some(c) = &component {
            cmd.arg("--component").arg(c);
        }
        cmd.args(args);
    }
    // A daemon started before the session existed (or from a cron job) still
    // hands the guest the session when the caller knows it.
    for var in [
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "DISPLAY",
        "PULSE_SERVER",
    ] {
        if std::env::var_os(var).is_some() {
            cmd.env(var, std::env::var_os(var).unwrap());
        }
    }

    match cmd.spawn() {
        Ok(mut child) => {
            let pid = child.id() as i32;
            daemon.spawned.lock().unwrap().push(SpawnedRun {
                pid,
                status: None,
                reported: false,
            });
            crate::info!("RunApk: started guest pid {pid} for {path}");
            let d = Arc::clone(daemon);
            std::thread::spawn(move || {
                if let Ok(status) = child.wait() {
                    let d = d;
                    d.note_exit(pid, decode_status(status));
                }
            });
            // The package is known once the guest registers; the surface id is
            // reported by the guest in `pengudroid ps`/`ps` itself.
            Message::RunStarted {
                pid,
                package: String::new(),
                surface_id: 0,
            }
        }
        Err(e) => Message::Error {
            code: -5,
            message: format!("cannot spawn `{}`: {e}", cli.display()),
        },
    }
}

fn decode_status(status: std::process::ExitStatus) -> RunExit {
    use std::os::unix::process::ExitStatusExt;
    RunExit {
        code: status.code().unwrap_or(0),
        signal: status.signal().unwrap_or(0),
    }
}

/// Handle a `PresentDmabuf`: present a GPU-rendered buffer on an existing
/// surface, zero-copy.
#[allow(clippy::too_many_arguments)]
fn handle_present_dmabuf(
    daemon: &Arc<Daemon>,
    surface_id: u32,
    width: u32,
    height: u32,
    stride: u32,
    fourcc: u32,
    modifier: u64,
    offset: u32,
    top_down: bool,
    immutable: bool,
    in_fds: Vec<OwnedFd>,
) -> (Option<Message>, Vec<OwnedFd>, bool) {
    let Ok([fd]) = <[OwnedFd; 1]>::try_from(in_fds) else {
        return (
            Some(Message::Error {
                code: -libc::EINVAL,
                message: "PresentDmabuf: expected exactly one fd".into(),
            }),
            vec![],
            false,
        );
    };
    let mut guard = daemon.graphics.lock().unwrap();
    let Some(gfx) = guard.as_mut() else {
        return (
            Some(Message::Error {
                code: -19,
                message: "graphics unavailable".into(),
            }),
            vec![],
            false,
        );
    };
    let result = gfx.present_dmabuf(
        surface_id, fd, width, height, stride, fourcc, modifier, offset, top_down, immutable,
    );
    drop(guard);
    match result.and_then(|submission| match submission {
        Some(submission) => submission.check_first_import(),
        None => Ok(()),
    }) {
        Ok(()) => {
            crate::debug!("presented dmabuf on surface {surface_id} ({width}x{height})");
            (Some(Message::Ack), vec![], false)
        }
        Err(e) => (
            Some(Message::Error {
                code: if e == crate::qthost::DMABUF_UNAVAILABLE {
                    -libc::EOPNOTSUPP
                } else {
                    -libc::EIO
                },
                message: e,
            }),
            vec![],
            false,
        ),
    }
}

/// Is `pid` still a live process? Uses `/proc`, so it needs no privileges.
pub(crate) fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_daemon() -> Arc<Daemon> {
        let dir = std::env::temp_dir();
        Arc::new(Daemon::new(
            dir.join("pd-test.sock"),
            dir.join("pd-test.props"),
            false, // no Wayland in unit tests
        ))
    }

    /// A peer not backed by a socket. `handle` never touches the socket, so this
    /// is enough to exercise every dispatch path.
    fn peer(_role: pengudroid_proto::Role) -> (Peer, Sender<Message>) {
        let (tx, inbox) = std::sync::mpsc::channel();
        let peer = Peer {
            pid: std::process::id() as i32,
            pid_verified: true,
            connection_id: NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed),
            inbox,
            input_wake: OnceLock::new(),
            pending: Arc::new(Mutex::new(Vec::new())),
        };
        (peer, tx)
    }

    fn call(
        daemon: &Arc<Daemon>,
        peer: &Peer,
        m: Message,
    ) -> (Option<Message>, Vec<OwnedFd>, bool) {
        let (tx, _rx) = std::sync::mpsc::channel();
        handle(daemon, peer, &tx, m)
    }

    #[cfg(feature = "wayland")]
    #[test]
    fn guest_power_is_verified_combined_and_released_by_its_connection() {
        use pengudroid_proto::{POWER_KEEP_SCREEN_ON, POWER_MASK, POWER_PARTIAL_WAKE_LOCK};

        let mut daemon = test_daemon();
        let (link, host) = crate::qthost::QtHostLink::test_pair();
        Arc::get_mut(&mut daemon).unwrap().qt_host = Some(link);
        let (mut owner, _) = peer(pengudroid_proto::Role::Guest);
        let (other_conn, _) = peer(pengudroid_proto::Role::Guest);
        let (mut other_pid, _) = peer(pengudroid_proto::Role::Guest);
        other_pid.pid = i32::MAX; // synthetic credentials for this handler test
        let request = |surface_id, flags| Message::GuestPower { surface_id, flags };

        assert!(matches!(call(&daemon, &owner, request(12, POWER_PARTIAL_WAKE_LOCK)).0, Some(Message::Error { .. })));
        daemon.remember_surface_owner(12, owner.pid);
        daemon.remember_surface_owner(13, other_pid.pid);
        owner.pid_verified = false;
        assert!(matches!(call(&daemon, &owner, request(12, POWER_PARTIAL_WAKE_LOCK)).0, Some(Message::Error { .. })));
        owner.pid_verified = true;
        assert!(matches!(call(&daemon, &owner, request(12, 0x80)).0, Some(Message::Error { .. })));
        assert_eq!(call(&daemon, &owner, request(12, POWER_PARTIAL_WAKE_LOCK)).0, Some(Message::Ack));
        assert_eq!(host.recv_frame().unwrap().0, [0x0f, POWER_PARTIAL_WAKE_LOCK]);
        assert!(matches!(call(&daemon, &other_conn, request(12, 0)).0, Some(Message::Error { .. })));
        forget_peer(&daemon, &other_conn);

        assert_eq!(call(&daemon, &other_pid, request(13, POWER_KEEP_SCREEN_ON)).0, Some(Message::Ack));
        assert_eq!(host.recv_frame().unwrap().0, [0x0f, POWER_MASK]);
        assert_eq!(call(&daemon, &owner, request(12, 0)).0, Some(Message::Ack));
        assert_eq!(host.recv_frame().unwrap().0, [0x0f, POWER_KEEP_SCREEN_ON]);
        assert_eq!(call(&daemon, &owner, request(12, POWER_PARTIAL_WAKE_LOCK)).0, Some(Message::Ack));
        assert_eq!(host.recv_frame().unwrap().0, [0x0f, POWER_MASK]);
        forget_peer(&daemon, &other_pid);
        assert_eq!(host.recv_frame().unwrap().0, [0x0f, POWER_PARTIAL_WAKE_LOCK]);
        forget_peer(&daemon, &owner);
        assert_eq!(host.recv_frame().unwrap().0, [0x0f, 0]);
        assert!(daemon.power_leases.lock().unwrap().is_empty());
    }

    #[cfg(feature = "wayland")]
    #[test]
    fn guest_status_bar_is_scoped_to_the_verified_root_and_connection() {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return;
        }
        let mut d = test_daemon();
        let (link, host) = crate::qthost::QtHostLink::test_pair();
        let mut gfx = Graphics::connect().expect("Wayland compositor");
        gfx.set_qt_host(link.clone());
        let daemon = Arc::get_mut(&mut d).unwrap();
        daemon.qt_host = Some(link);
        *daemon.graphics.get_mut().unwrap() = Some(gfx);
        let (mut owner, _) = peer(pengudroid_proto::Role::Guest);
        let (replacement, _) = peer(pengudroid_proto::Role::Guest);
        let (mut stranger, _) = peer(pengudroid_proto::Role::Guest);
        stranger.pid = i32::MAX;
        let (Some(Message::SurfaceCreated { surface_id, .. }), _, _) = call(&d, &owner, Message::CreateSurface {
            width: 720, height: 1280, title: "Status bar test".into(),
        }) else { panic!("expected a Qt root surface") };
        assert_eq!(host.recv_frame().unwrap().0[0], 0x02);
        let request = |surface_id, hidden| Message::GuestStatusBar { surface_id, hidden };
        let expect = |hidden| {
            let (body, fds) = host.recv_frame().unwrap();
            assert!(fds.is_empty());
            assert_eq!(body, [vec![0x14], surface_id.to_le_bytes().to_vec(), vec![u8::from(hidden)]].concat());
        };

        for (peer, id) in [(&stranger, surface_id), (&owner, 0), (&owner, surface_id + 1)] {
            assert!(matches!(call(&d, peer, request(id, true)).0, Some(Message::Error { .. })));
        }
        owner.pid_verified = false;
        assert!(matches!(call(&d, &owner, request(surface_id, true)).0, Some(Message::Error { .. })));
        owner.pid_verified = true;
        assert_eq!(call(&d, &owner, request(surface_id, true)).0, Some(Message::Ack));
        expect(true);
        assert_eq!(call(&d, &owner, request(surface_id, false)).0, Some(Message::Ack));
        expect(false);
        assert_eq!(call(&d, &owner, request(surface_id, true)).0, Some(Message::Ack));
        expect(true);
        assert_eq!(call(&d, &replacement, request(surface_id, true)).0, Some(Message::Ack));
        expect(true);
        forget_peer(&d, &owner);
        assert!(host.recv_frame().is_err(), "displaced connection must not restore the bar");
        forget_peer(&d, &replacement);
        expect(false);
        assert!(d.status_bar_lease.lock().unwrap().is_none());
    }

    #[cfg(feature = "wayland")]
    #[test]
    fn telecom_updates_require_the_watch_connection_and_close_with_it() {
        use pengudroid_proto::{CallState, CallUpdate};
        let mut daemon = test_daemon();
        let (link, host) = crate::qthost::QtHostLink::test_pair();
        link.test_enable_telecom();
        Arc::get_mut(&mut daemon).unwrap().qt_host = Some(link);
        let (mut owner, tx) = peer(pengudroid_proto::Role::Guest);
        let watch = || Message::TelecomWatch { surface_id: 12 };
        assert!(matches!(handle(&daemon, &owner, &tx, watch()).0, Some(Message::Error { .. })));
        daemon.surface_owner.lock().unwrap().insert(12, owner.pid);
        owner.pid_verified = false;
        assert!(matches!(handle(&daemon, &owner, &tx, watch()).0, Some(Message::Error { .. })));
        owner.pid_verified = true;
        assert_eq!(handle(&daemon, &owner, &tx, watch()).0, Some(Message::Ack));

        let (other, _) = peer(pengudroid_proto::Role::Guest);
        let update = || Message::TelecomUpdate {
            call: CallUpdate { id: 7, state: CallState::Ringing, incoming: true, holdable: false, name: "probe".into() }
        };
        assert_eq!(call(&daemon, &other, update()).0, None);
        assert!(daemon.telecom_sinks.lock().unwrap()[&owner.pid].calls.is_empty());
        assert_eq!(call(&daemon, &owner, update()).0, None);
        let frame = host.recv_frame().unwrap().0;
        assert_eq!(&frame[1..5], &owner.pid.to_le_bytes());
        assert_eq!(frame[9], CallState::Ringing as u8);
        forget_peer(&daemon, &owner);
        let disconnected = host.recv_frame().unwrap().0;
        assert_eq!(disconnected[9], CallState::Disconnected as u8);
        assert!(daemon.telecom_sinks.lock().unwrap().is_empty());
    }

    #[cfg(feature = "wayland")]
    #[test]
    fn notification_wire_uses_verified_pid_and_preserves_operations() {
        use pengudroid_proto::{NotificationKey, NotificationUpdate, NOTIFICATION_PUBLIC};

        let mut daemon = test_daemon();
        let (link, host) = crate::qthost::QtHostLink::test_pair();
        Arc::get_mut(&mut daemon).unwrap().qt_host = Some(link);
        let (mut peer, _tx) = peer(pengudroid_proto::Role::Guest);
        let request = |update| Message::GuestNotification { surface_id: 12, update };
        assert!(matches!(call(&daemon, &peer, request(NotificationUpdate::CancelAll)).0,
                         Some(Message::Error { .. })));
        daemon.surface_owner.lock().unwrap().insert(12, peer.pid);
        peer.pid_verified = false;
        assert!(matches!(call(&daemon, &peer, request(NotificationUpdate::CancelAll)).0,
                         Some(Message::Error { .. })));
        peer.pid_verified = true;

        let key = NotificationKey { id: -5, tag: Some("chat".into()) };
        let updates = [
            NotificationUpdate::Post {
                key: key.clone(),
                title: "hello".into(),
                body: "сообщение".into(),
                visibility: NOTIFICATION_PUBLIC,
                silent: false,
            },
            NotificationUpdate::Cancel(key),
            NotificationUpdate::CancelAll,
        ];
        for (opcode, update) in updates.into_iter().enumerate() {
            assert_eq!(call(&daemon, &peer, request(update)).0, Some(Message::Ack));
            let (wire, fds) = host.recv_frame().unwrap();
            assert!(fds.is_empty());
            assert_eq!(wire[0], 0x0d);
            assert_eq!(wire[1..5], peer.pid.to_le_bytes());
            assert_eq!(wire[5], opcode as u8);
        }
    }

    #[cfg(feature = "wayland")]
    #[test]
    fn web_url_reaches_qt_only_for_the_verified_surface_owner() {
        let mut daemon = test_daemon();
        let (link, host) = crate::qthost::QtHostLink::test_pair();
        Arc::get_mut(&mut daemon).unwrap().qt_host = Some(link);
        let (mut peer, _tx) = peer(pengudroid_proto::Role::Shim);
        let url = "https://example.org/путь?q=%2F#test";
        let open = |url: &str| Message::OpenWebUrl { surface_id: 7, url: url.into() };
        assert!(matches!(call(&daemon, &peer, open(url)).0, Some(Message::Error { .. })));
        daemon.surface_owner.lock().unwrap().insert(7, peer.pid);
        peer.pid_verified = false;
        assert!(matches!(call(&daemon, &peer, open(url)).0, Some(Message::Error { .. })));
        peer.pid_verified = true;
        assert!(matches!(call(&daemon, &peer, open("file:///tmp/test")).0, Some(Message::Error { .. })));

        assert_eq!(call(&daemon, &peer, open(url)).0, Some(Message::Ack));
        let (packet, fds) = host.recv_frame().unwrap();
        assert!(fds.is_empty());
        assert_eq!(packet[0], 0x0c);
        assert_eq!(&packet[1..], url.as_bytes());
    }

    #[test]
    fn input_sink_wakes_an_idle_socket_reader() {
        use pengudroid_proto::InputKind;
        let wake = Arc::new(InputWake::new().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let sink = InputSink {
            pid: 1,
            connection_id: 1,
            inbox: tx,
            wake: Some(Arc::clone(&wake)),
        };
        let mut fd = libc::pollfd {
            fd: wake.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 0);
        for pressed in [true, false] {
            sink.send_event(7, InputKind::PointerButton { button: 272, pressed });
        }
        assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 1);
        wake.clear();
        assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 0);
        for expected in [true, false] {
            assert!(matches!(rx.try_recv().unwrap(), Message::InputEvent {
                surface_id: 7,
                event: InputKind::PointerButton { button: 272, pressed },
            } if pressed == expected));
        }
    }

    #[test]
    fn packed_streamcamera_reply_survives_slow_reader() {
        use std::{io::Read, os::unix::net::UnixStream};

        let (send, mut recv) = UnixStream::pair().unwrap();
        let conn = Connection::from_stream(send);
        conn.set_read_timeout(Some(INBOX_POLL)).unwrap();
        configure_video_connection(&conn, &Message::StreamCameraOpen {
            width: 1920,
            height: 810,
            extra: vec![],
        }).unwrap();
        // Force backpressure even if a test host has a large socket buffer.
        let fd = conn.as_raw_fd();
        let buffer: libc::c_int = 64 * 1024;
        let result = unsafe {
            libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_SNDBUF,
                (&buffer as *const libc::c_int).cast(), std::mem::size_of_val(&buffer) as _)
        };
        assert_eq!(result, 0, "{}", io::Error::last_os_error());
        let writer = std::thread::spawn(move || {
            conn.send_message(&Message::StreamCameraFrame {
                drained: false,
                frame: Some((42, 1920, 816, vec![0x5a; 1920 * 816 * 3 / 2])),
            }, &[])
        });
        let mut length = [0; 4];
        recv.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        recv.read_exact(&mut length).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let mut body = vec![0; u32::from_le_bytes(length) as usize];
        recv.read_exact(&mut body).unwrap();
        writer.join().unwrap().unwrap();
        assert!(matches!(Message::from_body(&body).unwrap(), Message::StreamCameraFrame {
            frame: Some((42, 1920, 816, bytes)), drained: false,
        } if bytes.len() == 1920 * 816 * 3 / 2 && bytes.iter().all(|&b| b == 0x5a)));
    }

    #[test]
    fn software_crop_protocol_rejects_mismatched_handshakes() {
        let daemon = test_daemon();
        for version in [PROTO_VERSION - 1, PROTO_VERSION + 1] {
            let (client, server) = std::os::unix::net::UnixStream::pair().unwrap();
            let daemon = daemon.clone();
            let thread = std::thread::spawn(move || serve(daemon, Connection::from_stream(server)));
            let conn = Connection::from_stream(client);
            conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            conn.send_message(
                &Message::Hello {
                    version,
                    role: pengudroid_proto::Role::Guest,
                    pid: std::process::id() as i32,
                },
                &[],
            )
            .unwrap();
            assert!(matches!(conn.recv_message().unwrap().0,
                Message::Error { code, message } if code == -libc::EPROTO && message.contains("protocol")));
            thread.join().unwrap().unwrap();
            assert!(
                conn.recv_message().is_err(),
                "a mismatched peer must not enter request dispatch"
            );
        }
    }

    #[test]
    fn sibling_connection_close_preserves_the_current_input_subscriber() {
        fn connect(daemon: &Arc<Daemon>) -> (Connection, std::thread::JoinHandle<io::Result<()>>) {
            let (client, server) = std::os::unix::net::UnixStream::pair().unwrap();
            let daemon = daemon.clone();
            let thread = std::thread::spawn(move || serve(daemon, Connection::from_stream(server)));
            let conn = Connection::from_stream(client);
            conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            conn.send_message(
                &Message::Hello {
                    version: PROTO_VERSION,
                    role: pengudroid_proto::Role::Guest,
                    pid: std::process::id() as i32,
                },
                &[],
            )
            .unwrap();
            assert!(matches!(
                conn.recv_message().unwrap().0,
                Message::Welcome { .. }
            ));
            (conn, thread)
        }
        fn subscribe(conn: &Connection) {
            conn.send_message(&Message::SubscribeInput { surface_id: 77 }, &[])
                .unwrap();
            assert_eq!(conn.recv_message().unwrap().0, Message::Ack);
        }
        fn receive_key(conn: &Connection) {
            let message = Message::InputEvent {
                surface_id: 77,
                event: pengudroid_proto::InputKind::Key {
                    keycode: 30,
                    pressed: true,
                },
            };
            conn.send_message(&message, &[]).unwrap();
            assert_eq!(conn.recv_message().unwrap().0, Message::Ack);
            assert_eq!(conn.recv_message().unwrap().0, message);
        }
        let daemon = test_daemon();
        let (first, first_thread) = connect(&daemon);
        subscribe(&first);
        let (unrelated, unrelated_thread) = connect(&daemon);
        drop(unrelated);
        unrelated_thread.join().unwrap().unwrap();
        receive_key(&first);
        // A replacement subscription has the same process id. Retiring its
        // predecessor must not erase the new connection's input routing.
        let (replacement, replacement_thread) = connect(&daemon);
        subscribe(&replacement);
        drop(first);
        first_thread.join().unwrap().unwrap();
        receive_key(&replacement);
        drop(replacement);
        replacement_thread.join().unwrap().unwrap();
        assert!(daemon.input_sinks.lock().unwrap().is_empty());
    }

    #[test]
    fn loading_surface_options_do_not_wait_for_guest_input_subscription() {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return;
        }
        let d = Arc::new(Daemon::new(
            std::env::temp_dir().join("pd-loading-options-test.sock"),
            std::env::temp_dir().join("pd-loading-options-test.props"),
            true,
        ));
        let (owner, _) = peer(pengudroid_proto::Role::Cli);
        let (reply, _, _) = call(
            &d,
            &owner,
            Message::CreateSurface {
                width: 160,
                height: 120,
                title: "Loading".into(),
            },
        );
        let Some(Message::SurfaceCreated { surface_id, .. }) = reply else {
            panic!("{reply:?}");
        };
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let (mut guest, _) = peer(pengudroid_proto::Role::Guest);
        guest.pid = child.id() as i32;
        let options = Message::SetSurfaceOptions {
            surface_id,
            fps_meter: false,
        };
        let (before_subscribe, _, _) = call(&d, &guest, options.clone());
        let owner_before_subscribe = d.surface_owner.lock().unwrap().get(&surface_id).copied();
        let (subscribed, _, _) = call(&d, &guest, Message::SubscribeInput { surface_id });
        let (after_subscribe, _, _) = call(&d, &guest, options.clone());
        let (unrelated, _, _) = call(&d, &owner, options);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(owner_before_subscribe, Some(owner.pid));
        assert_eq!(before_subscribe, Some(Message::Ack));
        assert_eq!(subscribed, Some(Message::Ack));
        assert_eq!(after_subscribe, Some(Message::Ack));
        assert!(matches!(unrelated, Some(Message::Error { .. })));
    }

    #[test]
    fn exited_guest_windows_are_retired_without_a_guest_destroy_message() {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return;
        }
        let d = Arc::new(Daemon::new(
            std::env::temp_dir().join("pd-exit-test.sock"),
            std::env::temp_dir().join("pd-exit-test.props"),
            true,
        ));
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let (mut p, _tx) = peer(pengudroid_proto::Role::Guest);
        p.pid = child.id() as i32;
        let (reply, fds, _) = call(
            &d,
            &p,
            Message::CreateSurface {
                width: 160,
                height: 120,
                title: "Guest exit cleanup".into(),
            },
        );
        drop(fds);
        let Some(Message::SurfaceCreated { surface_id, .. }) = reply else {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{reply:?}")
        };
        child.kill().unwrap();
        child.wait().unwrap();
        d.reap_surfaces();
        assert!(!d
            .graphics
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .contains_surface(surface_id));
        assert!(!d.surface_owner.lock().unwrap().contains_key(&surface_id));
        assert!(!d.surface_processes.lock().unwrap().contains_key(&p.pid));
    }

    #[test]
    fn ping_pong() {
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Cli);
        let (reply, fds, close) = call(&d, &p, Message::Ping);
        assert_eq!(reply, Some(Message::Pong));
        assert!(fds.is_empty() && !close);
    }

    #[test]
    fn android_window_metadata_roundtrips_per_guest() {
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Guest);
        let (reply, _, _) = call(
            &d,
            &p,
            Message::RegisterWindowLayer {
                native_window: 0x1234,
                root_id: 99,
                window_type: 1000,
                visible: true,
                frame: [0, 0, 720, 1600],
                surface_insets: [60, 60, 60, 60],
            },
        );
        assert_eq!(reply, Some(Message::Ack));
        let (reply, _, _) = call(
            &d,
            &p,
            Message::ResolveWindowLayer {
                native_window: 0x1234,
                presenter_serial: 1,
            },
        );
        assert_eq!(
            reply,
            Some(Message::WindowLayer {
                native_window: 0x1234,
                root_id: 99,
                window_type: 1000,
                visible: true,
                frame: [0, 0, 720, 1600],
                surface_insets: [60, 60, 60, 60],
            })
        );
        assert!(!d.stale_window_frame(0x1234, p.pid));
        assert_eq!(d.retired_presenter_serial(0x1234, p.pid, 1), None);
        let (reply, _, _) = call(
            &d,
            &p,
            Message::ResolveWindowLayer {
                native_window: 0x1234,
                presenter_serial: 2,
            },
        );
        assert_eq!(
            reply,
            Some(Message::WindowLayer {
                native_window: 0x1234,
                root_id: 99,
                window_type: 1000,
                visible: true,
                frame: [0, 0, 720, 1600],
                surface_insets: [60, 60, 60, 60],
            })
        );
        assert_eq!(d.retired_presenter_serial(0x1234, p.pid, 2), None);
        assert_eq!(d.retired_presenter_serial(0x1234, p.pid, 1), Some(2));
        assert!(!d.stale_window_frame(0x1234, p.pid));
        for native_window in [0x2000, 0x3000] {
            let (reply, _, _) = call(
                &d,
                &p,
                Message::RegisterWindowLayer {
                    native_window,
                    root_id: native_window,
                    window_type: 1,
                    visible: true,
                    frame: [0, 0, 720, 1600],
                    surface_insets: [0; 4],
                },
            );
            assert_eq!(reply, Some(Message::Ack));
        }
        assert!(d.stale_window_frame(0x2000, p.pid));
        assert!(!d.stale_window_frame(0x3000, p.pid));
        let (reply, _, _) = call(
            &d,
            &p,
            Message::RegisterWindowLayer {
                native_window: 0x3000,
                root_id: 0x3000,
                window_type: 1,
                visible: false,
                frame: [0, 0, 720, 1600],
                surface_insets: [0; 4],
            },
        );
        assert_eq!(reply, Some(Message::Ack));
        assert!(d.stale_window_frame(0x3000, p.pid));
        let (reply, _, _) = call(
            &d,
            &p,
            Message::ResolveWindowLayer {
                native_window: 0x9999,
                presenter_serial: 1,
            },
        );
        assert_eq!(
            reply,
            Some(Message::WindowLayer {
                native_window: 0x9999,
                root_id: 0,
                window_type: 0,
                visible: false,
                frame: [0; 4],
                surface_insets: [0; 4],
            })
        );
        assert!(
            d.stale_window_frame(0x9999, p.pid),
            "an unresolved root must not replace the visible main frame"
        );
        d.pending_wlegl_frames.lock().unwrap().insert(
            (p.pid, 0x9999),
            PendingWleglFrame {
                surface_id: 1,
                fds: Vec::new(),
                ints: Vec::new(),
                width: 720,
                height: 1600,
                stride: 720 * 4,
                format: pengudroid_proto::abi::WLEGL_FD_FLAG,
                alloc_id: 7,
                presenter_serial: 1,
            },
        );
        let (reply, _, _) = call(
            &d,
            &p,
            Message::RegisterWindowLayer {
                native_window: 0x9999,
                root_id: 100,
                window_type: 1,
                visible: true,
                frame: [0, 0, 720, 1600],
                surface_insets: [0; 4],
            },
        );
        assert_eq!(reply, Some(Message::Ack));
        assert!(
            !d.stale_window_frame(0x9999, p.pid),
            "real ViewRoot metadata releases the pending presentation hold"
        );
        assert!(
            !d.pending_wlegl_frames
                .lock()
                .unwrap()
                .contains_key(&(p.pid, 0x9999)),
            "visible metadata consumes the queued native frame"
        );

        let surface = 0xa090;
        let native_window = surface + Daemon::native_window_alias_delta();
        let resolve = || {
            call(
                &d,
                &p,
                Message::ResolveWindowLayer {
                    native_window,
                    presenter_serial: 1,
                },
            )
            .0
        };
        assert!(matches!(
            resolve(),
            Some(Message::WindowLayer { window_type: 0, .. })
        ));
        assert!(d.stale_window_frame(native_window, p.pid));
        d.pending_wlegl_frames.lock().unwrap().insert(
            (p.pid, native_window),
            PendingWleglFrame {
                surface_id: 1,
                fds: Vec::new(),
                ints: Vec::new(),
                width: 720,
                height: 1600,
                stride: 720 * 4,
                format: pengudroid_proto::abi::WLEGL_FD_FLAG,
                alloc_id: 8,
                presenter_serial: 1,
            },
        );
        let frame = [440, 36, 720, 200];
        let surface_insets = [8, 8, 8, 8];
        let register = |visible| {
            call(
                &d,
                &p,
                Message::RegisterWindowLayer {
                    native_window: surface,
                    root_id: 101,
                    window_type: 1000,
                    visible,
                    frame,
                    surface_insets,
                },
            )
            .0
        };
        assert_eq!(register(true), Some(Message::Ack));
        assert_eq!(
            resolve(),
            Some(Message::WindowLayer {
                native_window,
                root_id: 101,
                window_type: 1000,
                visible: true,
                frame,
                surface_insets,
            }),
            "HWUI must resolve the popup from its ANativeWindow without probing another address"
        );
        assert!(
            !d.stale_window_frame(native_window, p.pid),
            "the lower BLAST alias releases the upper ANativeWindow placeholder"
        );
        assert!(
            !d.pending_wlegl_frames
                .lock()
                .unwrap()
                .contains_key(&(p.pid, native_window)),
            "visible lower metadata also replays the upper alias frame"
        );
        assert_eq!(register(false), Some(Message::Ack));
        assert!(d.stale_window_frame(native_window, p.pid));
    }

    #[test]
    fn unresolved_frame_is_allowed_only_before_the_first_visible_root() {
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Guest);
        let _ = call(
            &d,
            &p,
            Message::ResolveWindowLayer {
                native_window: 0x5000,
                presenter_serial: 1,
            },
        );
        let destination = || d.wlegl_destination(&d.window_layers.lock().unwrap(), 0x5000, p.pid, 1);
        assert_eq!(destination(), WleglDestination::Present(1));
        let _ = call(
            &d,
            &p,
            Message::RegisterWindowLayer {
                native_window: 0x6000,
                root_id: 1,
                window_type: 1,
                visible: true,
                frame: [0, 0, 720, 1600],
                surface_insets: [0; 4],
            },
        );
        assert_eq!(destination(), WleglDestination::Defer);
    }

    #[cfg(feature = "wayland")]
    #[test]
    fn qt_surface_views_preserve_android_order_even_when_the_overlay_draws_first() {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return;
        }
        let mut d = test_daemon();
        let (link, host) = crate::qthost::QtHostLink::test_pair();
        let mut gfx = Graphics::connect().expect("Wayland compositor");
        gfx.set_qt_host(link.clone());
        let daemon = Arc::get_mut(&mut d).unwrap();
        daemon.qt_host = Some(link);
        *daemon.graphics.get_mut().unwrap() = Some(gfx);
        let (p, _tx) = peer(pengudroid_proto::Role::Guest);
        let (reply, _, _) = call(&d, &p, Message::CreateSurface {
            width: 720, height: 1440, title: "Activity".into(),
        });
        let Some(Message::SurfaceCreated { surface_id: base, .. }) = reply else {
            panic!("expected a Qt activity surface, got {reply:?}");
        };
        assert_eq!(host.recv_frame().unwrap().0[0], 0x02);
        let create = |parent, control, sub_layer| Message::CreateSurfaceView {
            parent, control,
            layout: pengudroid_proto::SurfaceViewLayout {
                sub_layer, rect: [0, 0, 720, 1440], window_root: 42,
            },
        };
        let draw = |control: u32, z: i32| {
            let (reply, _, _) = call(&d, &p, create(base, control, z));
            let Some(Message::SubsurfaceCreated { surface_id }) = reply else {
                panic!("expected a dedicated SurfaceView, got {reply:?}");
            };
            assert_ne!(surface_id, base);
            let layout = host.recv_frame().unwrap().0;
            assert_eq!(layout[0], 0x09);
            assert_eq!(&layout[1..5], &surface_id.to_le_bytes());
            assert_eq!(&layout[5..9], &base.to_le_bytes());
            let order = host.recv_frame().unwrap().0;
            assert_eq!(order[0], 0x11);
            assert_eq!(&order[1..5], &surface_id.to_le_bytes());
            assert_eq!(&order[5..9], &z.to_le_bytes());
            assert_eq!(&order[9..13], &control.to_le_bytes());
            assert_eq!(&order[13..17], &42u32.to_le_bytes());
            d.submit_wlegl_frame(0, p.pid, PendingWleglFrame {
                surface_id, fds: vec![], ints: vec![], width: 720, height: 1440,
                stride: 2880, format: pengudroid_proto::abi::WLEGL_FD_FLAG | 1,
                alloc_id: control, presenter_serial: 1,
            }).unwrap();
            let frame = host.recv_frame().unwrap().0;
            assert_eq!(frame[0], 0x03);
            assert_eq!(&frame[1..5], &surface_id.to_le_bytes());
            surface_id
        };
        let overlay = draw(65, -1);
        let map = draw(51, -2);
        assert_ne!(overlay, map);
        let scene = |surface_id, ids: &[u32]| Message::WindowScene {
            surface_id,
            planes: ids.iter().map(|&root| pengudroid_proto::WindowPlane {
                root, opacity: if root == 0 { 255 } else { 128 },
            }).collect(),
        };
        assert!(matches!(call(&d, &p, scene(map, &[0])).0, Some(Message::Error { .. })));
        assert!(matches!(call(&d, &p, scene(base, &[0, 0])).0, Some(Message::Error { .. })));
        assert!(matches!(call(&d, &p, scene(base, &[42])).0, Some(Message::Error { .. })));
        assert!(matches!(call(&d, &p, scene(base, &[0, 42])).0, Some(Message::Ack)));
        let snapshot = host.recv_frame().unwrap().0;
        assert_eq!(snapshot[0], 0x12);
        assert_eq!(&snapshot[1..5], &base.to_le_bytes());
        assert_eq!(&snapshot[5..], &[0, 0, 0, 0, 255, 42, 0, 0, 0, 128]);

        let move_view = |surface_id, rect| Message::SetSurfaceViewRect { surface_id, rect };
        for rect in [[-8, 24, 712, 984], [0; 4], [0, 0, 720, 1440]] {
            assert!(matches!(call(&d, &p, move_view(map, rect)).0, Some(Message::Ack)));
            let layout = host.recv_frame().unwrap().0;
            let [x, y, r, b] = rect;
            assert_eq!(layout[0], 0x09);
            assert_eq!(&layout[1..5], &map.to_le_bytes());
            assert_eq!(&layout[5..9], &base.to_le_bytes());
            assert_eq!(layout[9..], [x, y, r - x, b - y].map(i32::to_le_bytes).concat());
        }
        for (id, rect) in [(base, [0, 0, 1, 1]), (map, [1, 2, 0, 0]), (map, [0, 0, i32::MAX, 1])] {
            assert!(matches!(call(&d, &p, move_view(id, rect)).0, Some(Message::Error { .. })));
        }
        assert!(matches!(call(&d, &p, create(map, 77, 1)).0, Some(Message::Error { .. })));
        assert!(matches!(call(&d, &p, create(base, 0, 1)).0, Some(Message::Error { .. })));
    }

    #[cfg(feature = "wayland")]
    #[test]
    fn qt_dialog_frames_never_replace_the_activity_frame() {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return;
        }
        let mut d = test_daemon();
        let (link, host) = crate::qthost::QtHostLink::test_pair();
        let mut gfx = Graphics::connect().expect("Wayland compositor");
        gfx.set_qt_host(link.clone());
        let daemon = Arc::get_mut(&mut d).unwrap();
        daemon.qt_host = Some(link);
        *daemon.graphics.get_mut().unwrap() = Some(gfx);
        let (p, _tx) = peer(pengudroid_proto::Role::Guest);
        let (reply, _, _) = call(&d, &p, Message::CreateSurface {
            width: 720,
            height: 1440,
            title: "Activity".into(),
        });
        let Some(Message::SurfaceCreated { surface_id: base, .. }) = reply else {
            panic!("expected a Qt activity surface, got {reply:?}");
        };
        let receive = |tag, surface: u32| {
            let (body, fds) = host.recv_frame().unwrap();
            assert!(fds.is_empty());
            assert_eq!(body[0], tag);
            assert_eq!(&body[1..5], &surface.to_le_bytes());
        };
        receive(0x02, base); // STATUS
        let bounds = [0, 0, 720, 1440];
        let register = |surface, window_type, visible| {
            assert_eq!(call(&d, &p, Message::RegisterWindowLayer {
                native_window: surface,
                root_id: surface,
                window_type,
                visible,
                frame: bounds,
                surface_insets: [0; 4],
            }).0, Some(Message::Ack));
        };
        register(0x1000, 1, true);

        let dialog = 0x2000;
        let anw = dialog + Daemon::native_window_alias_delta();
        assert!(matches!(call(&d, &p, Message::ResolveWindowLayer {
            native_window: anw,
            presenter_serial: 1,
        }).0, Some(Message::WindowLayer { window_type: 0, .. })));
        let submit = |native_window, alloc_id| {
            d.submit_wlegl_frame(native_window, p.pid, PendingWleglFrame {
                // The EGL presenter can still hold the early activity's ID.
                surface_id: base,
                fds: vec![],
                ints: vec![],
                width: 720,
                height: 1440,
                stride: 2880,
                format: pengudroid_proto::abi::WLEGL_FD_FLAG | 1,
                alloc_id,
                presenter_serial: 1,
            }).unwrap();
        };
        submit(anw, 1);
        register(dialog, 2, true);
        assert!(host.recv_frame().is_err(), "visible metadata must not replay a dialog on the activity");
        submit(anw, 2);
        assert_eq!(d.pending_wlegl_frames.lock().unwrap()[&(p.pid, anw)].alloc_id, 2);

        let (reply, _, _) = call(&d, &p, Message::CreateSubsurface {
            parent_pid: p.pid,
            native_window: anw,
            x: 0,
            y: 0,
            width: 720,
            height: 1440,
        });
        let Some(Message::SubsurfaceCreated { surface_id: popup }) = reply else {
            panic!("expected a dedicated Qt popup surface, got {reply:?}");
        };
        assert_ne!(popup, base);
        receive(0x09, popup); // LAYOUT
        receive(0x11, popup); // ORDER with owning ViewRoot
        receive(0x03, popup); // queued FRAME
        assert!(d.pending_wlegl_frames.lock().unwrap().is_empty());
        submit(anw, 3);
        receive(0x03, popup); // later frames on the old base ID are also routed
        register(dialog, 2, false);
        receive(0x04, popup); // CLOSED
        submit(anw, 4); // late frame must not re-open the dialog or cover the base
        let next_dialog = 0x3000;
        register(next_dialog, 2, true);
        submit(next_dialog, 5);
        register(next_dialog, 2, false); // closed before a child was created
        assert!(d.pending_wlegl_frames.lock().unwrap().is_empty());
        submit(0x1000, 6);
        receive(0x03, base);
    }

    #[test]
    fn getprop_reports_sdk() {
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Cli);
        let (reply, _, _) = call(
            &d,
            &p,
            Message::GetProp {
                name: "ro.build.version.sdk".into(),
            },
        );
        assert_eq!(
            reply,
            Some(Message::PropValue {
                name: "ro.build.version.sdk".into(),
                value: Some(pengudroid_proto::abi::ANDROID_API_LEVEL.to_string())
            })
        );
    }

    #[test]
    fn setprop_rejects_platform_identity_changes_over_the_protocol() {
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Cli);
        let (reply, _, _) = call(
            &d,
            &p,
            Message::SetProp {
                name: "ro.build.version.sdk".into(),
                value: "33".into(),
            },
        );
        assert!(matches!(reply, Some(Message::Error { code, .. }) if code == -libc::EPERM));
        assert_eq!(
            d.props.lock().unwrap().get("ro.build.version.sdk"),
            Some("37")
        );
    }

    #[test]
    fn list_props_enumerates_the_store() {
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Cli);
        match call(&d, &p, Message::ListProps).0 {
            Some(Message::PropList { pairs, more }) => {
                assert!(!more);
                assert!(pairs.iter().any(|(k, v)| k == "ro.build.version.sdk"
                    && v == &pengudroid_proto::abi::ANDROID_API_LEVEL.to_string()));
                assert!(pairs.windows(2).all(|w| w[0].0 < w[1].0), "ordered by name");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn list_services_reports_platform_stubs() {
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Cli);
        match call(&d, &p, Message::ListServices).0 {
            Some(Message::ServiceList { services }) => {
                assert!(services
                    .iter()
                    .any(|(n, i, _)| n == "activity" && i.contains("IActivityManager")));
                assert!(services.len() >= 6);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn guest_can_register_a_service() {
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Guest);
        let reply = call(
            &d,
            &p,
            Message::RegisterService {
                name: "com.x.Svc".into(),
                iface: "IX".into(),
            },
        )
        .0;
        match reply {
            Some(Message::ServiceRegistered { handle }) => {
                assert!(d.services.lock().unwrap().guest_owner(handle).is_some());
            }
            other => panic!("unexpected {other:?}"),
        }
        // A guest may not shadow a platform service.
        let reply = call(
            &d,
            &p,
            Message::RegisterService {
                name: "activity".into(),
                iface: "IX".into(),
            },
        )
        .0;
        assert!(matches!(reply, Some(Message::Error { code: -17, .. })));
    }

    #[test]
    fn alloc_shmem_returns_a_fd() {
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Guest);
        let (reply, fds, _) = call(
            &d,
            &p,
            Message::AllocShmem {
                name: "t".into(),
                size: 4096,
            },
        );
        assert!(matches!(reply, Some(Message::ShmemAllocd { .. })));
        assert_eq!(fds.len(), 1);
        assert!(fds[0].as_raw_fd() >= 0);
    }

    #[test]
    fn create_surface_without_wayland_errors() {
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Guest);
        let (reply, fds, _) = call(
            &d,
            &p,
            Message::CreateSurface {
                width: 100,
                height: 100,
                title: "x".into(),
            },
        );
        assert!(matches!(reply, Some(Message::Error { code: -19, .. })));
        assert!(fds.is_empty());
    }

    #[test]
    fn register_and_list_procs() {
        let d = test_daemon();
        let me = std::process::id() as i32;
        let (p, _tx) = peer(pengudroid_proto::Role::Guest);
        let (r, _, _) = call(
            &d,
            &p,
            Message::RegisterProc {
                pid: me,
                package: "com.x".into(),
                component: "com.x/.M".into(),
                surface_id: 1,
            },
        );
        assert_eq!(r, Some(Message::Ack));

        let (cli, _tx2) = peer(pengudroid_proto::Role::Cli);
        match call(&d, &cli, Message::ListProcs).0 {
            Some(Message::ProcList { procs }) => {
                assert_eq!(procs.len(), 1);
                assert_eq!(procs[0].pid, me);
            }
            other => panic!("unexpected {other:?}"),
        }

        let _ = call(&d, &p, Message::UnregisterProc { pid: me });
        match call(&d, &cli, Message::ListProcs).0 {
            Some(Message::ProcList { procs }) => assert!(procs.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn binder_transact_to_camera_stub() {
        let d = test_daemon();
        let handle_id = d.services.lock().unwrap().lookup("media.camera").unwrap();
        let (p, _tx) = peer(pengudroid_proto::Role::Cli);
        let (reply, _, _) = call(
            &d,
            &p,
            Message::BinderTransact {
                handle: handle_id,
                code: 1,
                flags: 0,
                data: vec![],
            },
        );
        assert_eq!(
            reply,
            Some(Message::BinderReply {
                status: 0,
                data: 0i32.to_le_bytes().to_vec()
            })
        );
    }

    #[test]
    fn binder_transact_to_unknown_handle_is_invalid() {
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Cli);
        let (reply, _, _) = call(
            &d,
            &p,
            Message::BinderTransact {
                handle: 9999,
                code: 0,
                flags: 0,
                data: vec![],
            },
        );
        assert_eq!(
            reply,
            Some(Message::BinderReply {
                status: -22,
                data: vec![]
            })
        );
    }

    #[test]
    fn query_run_unknown_pid_is_an_error() {
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Cli);
        let (reply, _, _) = call(&d, &p, Message::QueryRun { pid: 999_999 });
        assert!(matches!(reply, Some(Message::Error { code: -3, .. })));
    }

    #[test]
    fn surface_geometry_without_graphics_is_an_error() {
        // The test daemon runs without a compositor, so the distinct failure is
        // worth pinning: a caller polling a live session must be able to tell
        // "graphics are gone" from "that window is being replaced" (-3).
        let d = test_daemon();
        let (p, _tx) = peer(pengudroid_proto::Role::Cli);
        let (reply, _, _) = call(&d, &p, Message::query_surface_geometry(999));
        assert!(matches!(reply, Some(Message::Error { code: -19, .. })));
    }

    #[test]
    fn runtime_descendants_can_update_the_launchers_loading_surface() {
        let pid = std::process::id() as i32;
        assert!(same_process_or_descendant(pid, pid));
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let end = stat.rfind(')').unwrap();
        let parent: i32 = stat[end + 1..]
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        assert!(same_process_or_descendant(pid, parent));
        assert!(!same_process_or_descendant(pid, 999_999));
        assert!(!same_process_or_descendant(0, pid));
    }

    #[test]
    fn run_apk_reports_missing_cli_and_missing_file() {
        let mut daemon = Daemon::new(
            std::env::temp_dir().join("pd-test.sock"),
            std::env::temp_dir().join("pd-test.props"),
            false,
        );
        daemon.cli_path = None;
        let d = Arc::new(daemon);
        let (p, _tx) = peer(pengudroid_proto::Role::Cli);
        let (reply, _, _) = call(
            &d,
            &p,
            Message::RunApk {
                path: "/nonexistent.apk".into(),
                component: None,
                args: vec![],
            },
        );
        assert!(matches!(reply, Some(Message::Error { code: -2, .. })));
    }
}
