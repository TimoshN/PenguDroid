//! In-process control broker for `pengudroid launch`.
//!
//! One desktop launcher process serves exactly one Android package, so the
//! broker — Wayland surface ownership, binder services, properties, vsync and
//! input fan-out — runs as threads of the launcher process instead of a forked
//! `__daemon` child. The wire protocol is unchanged: the launcher, the ART
//! helper and the Bionic shim all connect to the same Unix socket, which now
//! loops back into this process. Nothing outside `launch` changes; `run`,
//! `demo` and `start` keep their shared standalone daemon, and a live external
//! daemon on the selected socket (smoke harness, wrapper scripts) is used as
//! a client instead of being replaced.
//!
//! Lifetime and ownership:
//! * `launch` keeps the [`Broker`] alive for the whole application run;
//! * when ART exits, the launcher sends `Shutdown`, the accept loop stops, and
//!   the broker thread kills every registered guest before ending;
//! * a SIGTERM/SIGINT to this process unwinds the same path: the handler sets
//!   the daemon's [`SHUTDOWN`] flag, the loop stops, guests die, the supervised
//!   child wait unblocks, and the window is destroyed in order;
//! * if this process dies outright, the socket disappears with it and gleshim's
//!   daemon watchdog terminates the ART helper — no guest is orphaned.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pengudroid_proto::{Message, Role, PROTO_VERSION};
use pengudroid_socket::Connection;

use pengudroid_daemon::server::SHUTDOWN;

/// How long `shutdown` waits for the accept loop to stop before leaving the
/// thread behind (the process is exiting anyway).
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// Set by the SIGTERM/SIGINT handler; watched by [`supervise`] so the direct
/// `art-test` child is taken down with the broker.
static STOP: AtomicBool = AtomicBool::new(false);

/// The pid that delivered the stop signal (`si_pid`), 0 when unknown. A
/// diagnostic: the Aurora session manager kills applications whose launch it
/// considers failed, and naming the sender in the log turns that guess into
/// evidence.
static SENDER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

extern "C" fn on_signal(_: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    STOP.store(true, Ordering::Relaxed);
    // Reading one u32 field of the kernel-provided siginfo is async-signal-safe
    // for our purposes; it is only stored for later reporting.
    if !info.is_null() {
        let pid = unsafe { (*info).si_pid() };
        if pid != 0 {
            SENDER.store(pid as u32, Ordering::Relaxed);
        }
    }
    // The accept loop polls this flag between socket reads. Once it stops,
    // the broker thread kills every registered guest, which is what unblocks
    // the supervised child wait in the main thread.
    SHUTDOWN.store(true, Ordering::Relaxed);
}

/// Install the launch-path SIGTERM/SIGINT handlers. Call after the broker has
/// started: a signal before that keeps the default disposition, exactly like
/// the old flow where the launcher died before its daemon was up.
pub fn install_signal_handlers() {
    // SAFETY: `on_signal` has the correct SA_SIGINFO handler signature.
    unsafe {
        let action = libc::sigaction {
            sa_sigaction: on_signal as *const () as usize,
            sa_mask: std::mem::zeroed(),
            sa_flags: libc::SA_SIGINFO,
            ..std::mem::zeroed()
        };
        libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
        // A guest closing the pipe must not kill this process with SIGPIPE.
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

/// Forward package-configured broker/presenter options into this process.
///
/// These variables used to reach a separately spawned `__daemon` through the
/// launcher's environment. With an in-process broker the ART child still gets
/// them later through `apply_aurora_package_env`, but the broker needs them
/// before `Daemon::new` connects to Wayland. An already exported host value
/// remains authoritative. `WAYLAND_DEBUG` is included as a diagnostics escape
/// hatch: it makes the Rust Wayland client print the exact compositor exchange.
pub fn apply_configured_environment(configured: &[(String, String)]) {
    const BROKER_VARIABLES: &[&str] = &[
        "PENGUDROID_GRALLOC_WLEGL",
        "PENGUDROID_WLEGL_EGL",
        "PENGUDROID_WLEGL_CLIENT",
        "PENGUDROID_VSYNC_COMPOSITOR",
        "PENGUDROID_TRACE_EGL",
        "PENGUDROID_PROFILE_EGL",
        "PENGUDROID_EGL_SWAP_INTERVAL",
        "PENGUDROID_EGL_NATIVE_SWAP_INTERVAL",
        "PENGUDROID_EGL_NATIVE_BUFFER_COUNT",
        "PENGUDROID_DEPRECATED_WLSHM",
        "PENGUDROID_NO_PRESENT_FLIP",
        "WAYLAND_DEBUG",
    ];
    for name in BROKER_VARIABLES {
        if std::env::var_os(name).is_some() {
            continue;
        }
        if let Some((_, value)) = configured.iter().find(|(key, _)| key == name) {
            // SAFETY: called from `launch` before the broker creates any
            // thread, so changing the inherited process environment is safe.
            unsafe { std::env::set_var(name, value) };
        }
    }
}

/// The per-application control socket: `<runtime>/pengudroid/<package>/daemon.sock`.
/// Two Android applications running side by side must not share a broker, and
/// Android package names (`[A-Za-z0-9_.]`) are already filename-safe; anything
/// else is escaped defensively.
pub fn socket_path_for(package: &str) -> PathBuf {
    let safe: String = package
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let base = pengudroid_proto::default_socket_path();
    let dir = base
        .parent()
        .unwrap_or_else(|| Path::new("/tmp"))
        .to_path_buf();
    dir.join(safe).join("daemon.sock")
}

/// A broker for the launch path. Most runs serve the control protocol in a
/// thread of this process; [`thread`] is `None` only when a live external
/// daemon already owns the socket — the launcher is then a pure client and
/// owns nothing to stop, exactly as it did before the in-process broker.
///
/// [`thread`]: Self::thread
pub struct Broker {
    socket: PathBuf,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Broker {
    /// Bind `socket` and serve the control protocol in a background thread,
    /// or attach to a live external daemon that already owns it.
    ///
    /// The thread mirrors the standalone daemon binary: `Daemon::new` performs
    /// the Wayland/binder/audio initialization, the listener is bound, then
    /// `Daemon::run` serves until `Shutdown`, and every registered guest is
    /// killed with the loop instead of being orphaned.
    pub fn start(socket: &Path) -> Result<Broker, String> {
        // Two owners on one socket would race guest registration and surface
        // ids. A daemon that already answers is used, not replaced; the
        // per-package flock still keeps a second launcher out.
        if let Ok(conn) = Connection::connect_endpoint(socket) {
            if probe(&conn) {
                return Ok(Broker {
                    socket: socket.to_path_buf(),
                    thread: None,
                });
            }
        }
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let socket = socket.to_path_buf();
        let thread_socket = socket.clone();
        let (ready, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = std::thread::Builder::new()
            .name("pengudroid-broker".to_string())
            .spawn(move || {
                let socket = thread_socket;
                let props_path = socket
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join("pengudroid.properties");
                let daemon = Arc::new(pengudroid_daemon::server::Daemon::new(
                    socket.clone(),
                    props_path,
                    true,
                ));
                let listener = match pengudroid_socket::Listener::bind_or_abstract(&socket) {
                    Ok(listener) => listener,
                    Err(e) => {
                        let _ = ready.send(Err(format!("cannot bind {}: {e}", socket.display())));
                        return;
                    }
                };
                let _ = ready.send(Ok(()));
                let run_daemon = Arc::clone(&daemon);
                if let Err(e) = run_daemon.run(listener) {
                    eprintln!("[pengudroid-daemon I] broker loop failed: {e}");
                }
                // Tear down guest processes with the broker instead of leaving
                // orphaned `__art` children running after it is gone.
                daemon.kill_all_guests();
            })
            .map_err(|e| format!("cannot start the broker thread: {e}"))?;
        // A bind failure (sandboxed or read-only runtime dir) must fail the
        // launch here, not at the first client connect.
        use std::sync::mpsc::RecvTimeoutError;
        let startup = match rx.recv_timeout(Duration::from_secs(20)) {
            Ok(result) => result,
            Err(RecvTimeoutError::Disconnected) => {
                Err("the broker thread exited during startup".to_string())
            }
            Err(RecvTimeoutError::Timeout) => {
                // Do not join: the thread may still be initializing. The
                // caller aborts the launch and the process exit reaps it.
                return Err("the broker did not initialize within 20 s".to_string());
            }
        };
        if let Err(e) = startup {
            let _ = thread.join();
            return Err(e);
        }
        Ok(Broker {
            socket,
            thread: Some(thread),
        })
    }

    /// Early Qt launches race the external daemon's setup. Never bind a
    /// second listener, and don't take the APK lock while it checks DEX.
    pub fn wait_for_qt(socket: &Path) -> Result<Broker, String> {
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(15) {
            if let Ok(conn) = Connection::connect_endpoint(socket) {
                if conn.set_read_timeout(Some(Duration::from_secs(2))).is_ok() && probe(&conn) {
                    return Ok(Broker { socket: socket.to_owned(), thread: None });
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err("timed out waiting for the Qt broker".into())
    }

    /// Ask the accept loop to stop and wait for the broker thread. Attaching
    /// to an external daemon owns nothing, so this is a no-op there.
    ///
    /// `finish_art_application` may already have sent `Shutdown` through its
    /// client; a request against a stopped loop simply fails to connect and is
    /// ignored. Joining guarantees the process does not exit while the
    /// compositor still holds buffers published by the broker.
    pub fn shutdown(&mut self) {
        if self
            .thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            if let Ok(client) = crate::client::Client::connect_to(&self.socket) {
                // Do not replace one stuck teardown request with an unbounded
                // handshake/Shutdown pair. Once ART is gone the launcher must
                // reach process exit even if the broker can no longer answer.
                if client
                    .set_request_timeout(Some(Duration::from_millis(500)))
                    .is_ok()
                    && client.handshake(Role::Cli).is_ok()
                {
                    let _ = client.request(&Message::Shutdown);
                }
            }
        }
        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        while Instant::now() < deadline
            && self
                .thread
                .as_ref()
                .is_some_and(|thread| !thread.is_finished())
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Some(thread) = self.thread.take() {
            if thread.is_finished() {
                let _ = thread.join();
            } else {
                // The loop is stuck (blocked client, compositor wait); leave
                // the thread instead of hanging this exiting process.
                eprintln!(
                    "[pengudroid-daemon I] broker thread did not stop within {} s; leaving it",
                    SHUTDOWN_TIMEOUT.as_secs()
                );
            }
        }
    }
}

#[cfg(test)]
#[test]
fn supervised_art_preserves_signal_exit_status() {
    let mut guest = std::process::Command::new("/bin/sh");
    guest.args(["-c", "kill -TERM $$"]);
    assert_eq!(supervise(guest, (None, None, None)), 128 + libc::SIGTERM);
}

/// Spawn the ART launcher command and supervise it for the launch path.
///
/// Identical exit semantics to `run_child`, plus: when a stop signal arrives,
/// the handler has already stopped the broker (which kills the registered
/// `__art` guest); the direct child is escalated only if it survives that.
pub fn supervise(
    mut cmd: std::process::Command,
    inherited_grants: (
        Option<crate::camera_discovery::Grant>,
        Option<std::os::fd::OwnedFd>,
        Option<std::os::fd::OwnedFd>,
    ),
) -> i32 {
    let started = cmd.spawn();
    // The launcher must not keep the transport alive after the ART child exits.
    drop(inherited_grants);
    let mut child = match started {
        Ok(child) => child,
        Err(e) => {
            eprintln!("pengudroid launch: cannot start the guest: {e}");
            return 1;
        }
    };
    let mut reported_stop = false;
    loop {
        if !reported_stop && STOP.load(Ordering::Relaxed) {
            reported_stop = true;
            let sender = SENDER.load(Ordering::Relaxed);
            let who = if sender == 0 {
                "unknown sender".to_string()
            } else {
                let name = std::fs::read_to_string(format!("/proc/{sender}/comm"))
                    .ok()
                    .map(|name| name.trim().to_string())
                    .unwrap_or_else(|| "<gone>".to_string());
                format!("pid {sender} ({name})")
            };
            eprintln!("pengudroid launch: stop signal from {who}");
        }
        if STOP.load(Ordering::Relaxed) {
            let _ = child.kill();
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return 0;
                }
                // The Qt launch path execs ART directly. Preserve the same
                // signal status as art-test, including intentional stops.
                use std::os::unix::process::ExitStatusExt;
                if let Some(signal) = status.signal() {
                    return 128 + signal;
                }
                eprintln!("pengudroid launch: guest exited with {status}");
                return status.code().unwrap_or(1);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                eprintln!("pengudroid launch: waiting for the guest failed: {e}");
                let _ = child.kill();
                let _ = child.wait();
                return 1;
            }
        }
    }
}

/// Connect as a client and do a Hello/Welcome round trip to confirm a live
/// broker, mirroring the standalone daemon's own probe.
fn probe(conn: &Connection) -> bool {
    let hello = Message::Hello {
        version: PROTO_VERSION,
        role: Role::Cli,
        pid: std::process::id() as i32,
    };
    if conn.send_message(&hello, &[]).is_err() {
        return false;
    }
    matches!(conn.recv_message(), Ok((Message::Welcome { .. }, _)))
}
