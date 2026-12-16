//! The `run` workflow: parse an APK, make sure the daemon is up, and launch a
//! guest process that owns its own Wayland window.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use pengudroid_proto::default_socket_path;

use crate::apk::{self, ApkInfo};
use crate::client::Client;
use pengudroid_proto::{Message, Role};

/// Default window size for a phone-shaped app.
const DEFAULT_W: u32 = crate::geometry::DEFAULT_WIDTH;
const DEFAULT_H: u32 = crate::geometry::DEFAULT_HEIGHT;

/// Set when the CLI receives SIGINT/SIGTERM; used to take the guest down with us.
static STOP: AtomicBool = AtomicBool::new(false);

/// Package name and title of the built-in demo guest (`pengudroid demo`).
pub const DEMO_PACKAGE: &str = "com.pengudroid.demo";
pub const DEMO_TITLE: &str = "PenguDroid demo";

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

/// The real path of the multi-call binary.
///
/// Hosts that ship the binary without the executable bit (the Aurora
/// regular profile only allows `/usr/bin/<package>` to be executable) run it
/// through the dynamic loader; `/proc/self/exe` then names the *loader*, so
/// such hosts set `PENGUDROID_SELF_EXE` to the real path.
pub fn self_exe() -> PathBuf {
    if let Some(path) = std::env::var_os("PENGUDROID_SELF_EXE") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    std::env::current_exe().unwrap_or_default()
}

/// A command that re-executes this multi-call binary, wrapped in the dynamic
/// loader when the host requires it (`PENGUDROID_SPAWN_LOADER`).
pub fn self_command() -> Command {
    if let Some(loader) = std::env::var_os("PENGUDROID_SPAWN_LOADER") {
        if !loader.is_empty() {
            let mut command = Command::new(loader);
            command.arg(self_exe());
            return command;
        }
    }
    Command::new(self_exe())
}

/// Configure only the final guest exec: glibc reads these settings before
/// main(), and the outer launcher has already applied pengudroid.env here.
/// Never change the allocator of the broker, Qt host or launching process.
pub(crate) fn apply_guest_allocator_defaults(cmd: &mut Command) {
    if cfg!(target_env = "gnu") {
        allocator_defaults(cmd, |key| std::env::var_os(key));
    }
}

fn allocator_defaults(cmd: &mut Command, inherited: impl Fn(&str) -> Option<std::ffi::OsString>) {
    if inherited("PENGUDROID_MALLOC_TUNING").is_some_and(|v| v != "1") {
        return;
    }
    let tunables = inherited("GLIBC_TUNABLES").unwrap_or_default();
    let tunables = tunables.to_string_lossy();
    const THRESHOLD: &str = "131072"; // 128 KiB
    for (key, tunable, value) in [
        ("MALLOC_ARENA_MAX", "glibc.malloc.arena_max", "2"),
        (
            "MALLOC_MMAP_THRESHOLD_",
            "glibc.malloc.mmap_threshold",
            THRESHOLD,
        ),
        (
            "MALLOC_TRIM_THRESHOLD_",
            "glibc.malloc.trim_threshold",
            THRESHOLD,
        ),
    ] {
        let configured = tunables
            .split(':')
            .any(|pair| pair.split_once('=').is_some_and(|(k, _)| k == tunable));
        if !configured && inherited(key).is_none() {
            cmd.env(key, value);
        }
    }
}

/// Build a daemon command, selecting the hidden entry point of a multi-call build.
pub fn daemon_command(binary: &Path) -> Command {
    let mut command = if let Some(loader) = std::env::var_os("PENGUDROID_SPAWN_LOADER") {
        if loader.is_empty() {
            Command::new(binary)
        } else {
            let mut wrapped = Command::new(loader);
            wrapped.arg(binary);
            wrapped
        }
    } else {
        Command::new(binary)
    };
    if option_env!("PENGUDROID_AURORA_UNIFIED").is_some() {
        command.arg("__daemon");
        // Propagate the verified native-buffer transport and compositor clock
        // into the broker process itself; the daemon is spawned before any
        // guest-specific environment is applied.
        // Opt-in only: forward these switches when the caller set them.
        for name in [
            "PENGUDROID_GRALLOC_WLEGL",
            "PENGUDROID_VSYNC_COMPOSITOR",
            "PENGUDROID_EGL_RED_TEST",
            "PENGUDROID_FPS_LOG",
            "PENGUDROID_QT_HOST",
            "PENGUDROID_QT_HOST_SOCK",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
    }
    command
}

/// Ensure a daemon is listening on `socket`, starting one if needed.
pub fn ensure_daemon(socket: &Path) -> Result<(), String> {
    if is_daemon_up(socket) {
        return Ok(());
    }
    let bin = find_daemon_binary()?;
    // The daemon logs to stderr. Keeping it attached to ours means a failure to
    // bind (sandboxed or read-only runtime dir) is explained where the user is
    // looking; `--daemonize` redirects its own stdio to /dev/null afterwards.
    let bin_arg = bin.display().to_string();
    let mut child = daemon_command(&bin)
        .arg("--socket")
        .arg(socket)
        .arg("--daemonize")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .map_err(|e| format!("cannot start {bin_arg}: {e}"))?;

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if is_daemon_up(socket) {
            // `--daemonize` double-forks; reap the intermediate child so this
            // process does not leave a zombie behind.
            let _ = child.try_wait();
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            if !status.success() {
                return Err(format!(
                    "{} exited during startup ({status})",
                    bin.display()
                ));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(format!(
        "daemon did not start within 5s (tried {})",
        bin.display()
    ))
}

fn is_daemon_up(socket: &Path) -> bool {
    Client::connect_to(socket)
        .and_then(|c| c.handshake(Role::Cli))
        .is_ok()
}

/// Locate the `pengudroid-daemon` binary: explicit override, then a sibling of
/// this executable, then `PATH`.
pub fn find_daemon_binary() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("PENGUDROID_DAEMON") {
        return Ok(PathBuf::from(p));
    }
    if option_env!("PENGUDROID_AURORA_UNIFIED").is_some() {
        return Ok(self_exe());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("pengudroid-daemon");
            if candidate.exists() {
                return Ok(candidate);
            }
        }
    }
    Ok(PathBuf::from("pengudroid-daemon"))
}

/// Parse the APK and launch a guest.
///
/// A missing or unreadable APK is an error: pretending to run an app that does
/// not exist only produces a confusing "window is live" and an immediate exit.
pub fn run(apk_path: &str, component: Option<&str>, extra: &[String]) -> Result<(), String> {
    let info = apk::read_apk(apk_path)?;
    print_apk_summary(&info);

    let socket = default_socket_path();
    ensure_daemon(&socket)?;

    let resolved_component = component
        .map(|c| info.resolve(c))
        .or_else(|| info.main_activity_name().map(str::to_string))
        .unwrap_or_default();
    let title = info.label.clone().unwrap_or_else(|| {
        if info.package.is_empty() {
            "PenguDroid app".to_string()
        } else {
            info.package.clone()
        }
    });

    let mut cmd = self_command();
    cmd.arg("__guest")
        .arg("--socket")
        .arg(&socket)
        .arg("--package")
        .arg(&info.package)
        .arg("--component")
        .arg(&resolved_component)
        .arg("--title")
        .arg(&title)
        .arg("--width")
        .arg(DEFAULT_W.to_string())
        .arg("--height")
        .arg(DEFAULT_H.to_string())
        .args(extra);

    launch_guest(cmd, &info.package, &resolved_component)
}

/// Launch the built-in demo guest: a window with a live animation, no APK.
///
/// This is the smoke test for the whole graphics path (daemon → Wayland →
/// shared buffer → guest painting) and the fastest way to see PenguDroid work.
pub fn run_demo(extra: &[String]) -> Result<(), String> {
    let socket = default_socket_path();
    ensure_daemon(&socket)?;

    let mut cmd = self_command();
    cmd.arg("__guest")
        .arg("--socket")
        .arg(&socket)
        .arg("--package")
        .arg(DEMO_PACKAGE)
        .arg("--component")
        .arg(format!("{DEMO_PACKAGE}/.DemoActivity"))
        .arg("--title")
        .arg(DEMO_TITLE)
        .arg("--width")
        .arg(DEFAULT_W.to_string())
        .arg("--height")
        .arg(DEFAULT_H.to_string())
        .args(extra);

    launch_guest(cmd, DEMO_PACKAGE, &format!("{DEMO_PACKAGE}/.DemoActivity"))
}

/// `pengudroid start <app.apk>`: ask the daemon itself to fork the guest, so it
/// survives the CLI exiting and `pengudroid ps` tracks it.
pub fn start_detached(
    apk_path: &str,
    component: Option<&str>,
    extra: &[String],
) -> Result<i32, String> {
    run_detached(apk_path, component, extra)
}

/// `pengudroid start --demo`: the detached variant of [`run_demo`].
///
/// The demo has no APK, so it is addressed by a marker path the daemon
/// recognises; `__guest` then takes the package/component from `--component`.
pub fn start_demo_detached(extra: &[String]) -> Result<i32, String> {
    run_detached(
        DEMO_APK,
        Some(&format!("{DEMO_PACKAGE}/.DemoActivity")),
        extra,
    )
}

/// Marker path used to launch the built-in demo through the daemon.
pub const DEMO_APK: &str = "-";

fn run_detached(apk_path: &str, component: Option<&str>, extra: &[String]) -> Result<i32, String> {
    let socket = default_socket_path();
    ensure_daemon(&socket)?;
    let client = Client::connect_to(&socket)?;
    client.handshake(Role::Cli)?;
    let resolved = component.map(str::to_string);
    let reply = client.request(&Message::RunApk {
        path: apk_path.to_string(),
        component: resolved,
        args: extra.to_vec(),
    });
    // Say goodbye before dropping the socket: the daemon then logs a clean
    // close instead of observing a reset, and it reaps the connection eagerly.
    let _ = client.send(&Message::Goodbye);
    match reply {
        Ok((Message::RunStarted { pid, .. }, _)) => Ok(pid),
        Ok((Message::Error { message, .. }, _)) => Err(message),
        Ok((other, _)) => Err(format!("unexpected reply: {other:?}")),
        Err(e) => Err(e),
    }
}

/// The daemon polls each connection for server-initiated messages with this
/// read timeout; keep it in sync with `pengudroid-daemon`'s `INBOX_POLL`.
const SOCKET_POLL_MS: Duration = Duration::from_millis(5);

/// Wait for a guest started with [`start_detached`] to exit.
pub fn wait_detached(pid: i32) -> Result<String, String> {
    let socket = default_socket_path();
    let client = Client::connect_to(&socket)?;
    client.handshake(Role::Cli)?;
    match wait_for_run(&client, pid) {
        Ok(how) => {
            let _ = client.send(&Message::Goodbye);
            Ok(how)
        }
        Err(e) => Err(e),
    }
}

fn wait_for_run(client: &Client, pid: i32) -> Result<String, String> {
    loop {
        match client.request(&Message::QueryRun { pid })? {
            (Message::RunStatus { running: true, .. }, _) => {
                // Sleep longer than the daemon's per-read timeout: if we closed
                // the socket while it sat in a timed-out read, Linux would send
                // RST and the daemon could lose a queued reply.
                std::thread::sleep(SOCKET_POLL_MS + Duration::from_millis(20));
            }
            (
                Message::RunStatus {
                    exit_code, signal, ..
                },
                _,
            ) => {
                return Ok(if signal != 0 {
                    format!("signal {signal}")
                } else {
                    format!("exit code {exit_code}")
                });
            }
            (Message::Error { message, .. }, _) => return Err(message),
            (other, _) => return Err(format!("unexpected reply: {other:?}")),
        }
    }
}

/// Launch a fully prepared `__guest` command and supervise it.
fn launch_guest(mut cmd: Command, package: &str, component: &str) -> Result<(), String> {
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to start guest: {e}"))?;
    println!(
        "started guest: pid {} ({}{})",
        child.id(),
        package,
        if component.is_empty() {
            String::new()
        } else {
            format!(" :: {component}")
        }
    );
    println!("the window is live; press Ctrl-C to stop the guest");

    // Take the guest down when we are interrupted, and exit when it does.
    // SAFETY: `on_signal` has the correct handler signature.
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }
    loop {
        if STOP.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            println!("stopped guest");
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    println!("guest exited: {status}");
                    return Ok(());
                }
                // A guest that dies before drawing almost always means the
                // daemon has no graphics path; name the next diagnostic step
                // instead of leaving a bare exit code.
                eprintln!(
                    "hint: check the daemon's graphics backend with \
                     `pengudroid-daemon --wayland-selftest`"
                );
                return Err(format!("guest exited: {status}"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("waiting on guest failed: {e}")),
        }
    }
}

fn print_apk_summary(info: &ApkInfo) {
    println!(
        "package:      {}",
        if info.package.is_empty() {
            "<unknown>"
        } else {
            &info.package
        }
    );
    if let Some(v) = &info.version_name {
        println!("version:      {v}");
    }
    if let Some(sdk) = info.target_sdk {
        println!("targetSdk:    {sdk}");
    }
    if let Some(a) = info.main_activity_name() {
        println!("main activity:{a}");
    }
    if !info.permissions.is_empty() {
        println!("permissions:  {}", info.permissions.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::OsStr;

    #[test]
    fn guest_allocator_defaults_and_opt_out() {
        let mut cmd = Command::new("guest");
        allocator_defaults(&mut cmd, |_| None);
        let vars: BTreeMap<_, _> = cmd.get_envs().collect();
        assert_eq!(vars.len(), 3);
        assert_eq!(vars[OsStr::new("MALLOC_ARENA_MAX")], Some(OsStr::new("2")));
        for key in ["MALLOC_MMAP_THRESHOLD_", "MALLOC_TRIM_THRESHOLD_"] {
            assert_eq!(vars[OsStr::new(key)], Some(OsStr::new("131072")));
        }

        let mut disabled = Command::new("guest");
        allocator_defaults(&mut disabled, |key| {
            (key == "PENGUDROID_MALLOC_TUNING").then(|| "0".into())
        });
        assert!(disabled.get_envs().next().is_none());
    }

    #[test]
    fn guest_allocator_preserves_individual_overrides_and_tls_tunables() {
        let mut cmd = Command::new("guest");
        allocator_defaults(&mut cmd, |key| match key {
            "MALLOC_ARENA_MAX" => Some("4".into()),
            "GLIBC_TUNABLES" => {
                Some("glibc.rtld.optional_static_tls=32768:glibc.malloc.trim_threshold=0".into())
            }
            _ => None,
        });
        let vars: BTreeMap<_, _> = cmd.get_envs().collect();
        assert_eq!(vars.len(), 1);
        let key = OsStr::new("MALLOC_MMAP_THRESHOLD_");
        assert_eq!(vars[key], Some(OsStr::new("131072")));
    }
}
