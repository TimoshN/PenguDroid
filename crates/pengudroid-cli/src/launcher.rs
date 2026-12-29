//! `pengudroid launch` — a Proton-style front end.
//!
//! A "prefix" is a per-application directory that holds the app's writable
//! state and its environment overrides, exactly like Proton's `compatdata`.
//! Launching picks the best backend for the APK:
//!
//! * **native** — a host-ABI `NativeActivity` app. Its own `libmain.so` runs on
//!   the host GPU through the shim, no Java runtime involved.
//! * **art** — a Java application. ART is started from an extracted Android
//!   system tree and the APK's DEX files are put on the system class path.
//!
//! The choice does not depend on the graphics vendor: everything goes through
//! the host's EGL/Vulkan, so NVIDIA, AMD and Intel drivers are handled the same.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::apk::{self, ApkInfo};
use crate::aurora_settings::{NightMode, Setting, COLOR_SCHEME_KEY, NIGHT_MODE_ENV, WATCH_FD_ENV};

mod settings;
pub(crate) mod storage;

use settings::{Execution, Settings};

/// Which runtime to use.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    Native,
    Art,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Backend::Native => "native",
            Backend::Art => "art",
        }
    }
}

/// Why a backend was chosen, for the launch banner.
pub struct Plan {
    pub backend: Backend,
    pub reason: String,
}

/// Decide which backend can actually run `apk`.
///
/// `native` wins whenever the APK ships a host-ABI `NativeActivity` payload,
/// because that path needs no Java runtime at all. Otherwise the presence of
/// `classes.dex` means ART is the only option.
pub fn plan(apk_path: &str) -> Result<(ApkInfo, Plan), String> {
    let path = std::path::Path::new(apk_path);
    if crate::bundle::is_bundle(path) {
        return plan_bundle(path);
    }
    let info = apk::read_apk(apk_path)?;
    if !packaged_split_paths(path)?.is_empty() {
        return Ok((info, Plan {
            backend: Backend::Art,
            reason: "installed split APKs require the Android runtime".into(),
        }));
    }
    let entries = apk::apk_entries(apk_path).unwrap_or_default();
    let host_abi = crate::nativelib::host_abi();
    let native_prefix = format!("lib/{host_abi}/");
    let has_host_lib = entries
        .iter()
        .any(|e| e.starts_with(&native_prefix) && e.ends_with(".so"));
    let has_dex = entries
        .iter()
        .any(|e| e.ends_with(".dex") || e == "classes.dex");
    let has_native_activity = entries
        .iter()
        .any(|e| e.starts_with(&native_prefix) && e.ends_with("libmain.so"));

    if has_native_activity {
        Ok((
            info,
            Plan {
                backend: Backend::Native,
                reason: format!("{host_abi} NativeActivity payload (libmain.so)"),
            },
        ))
    } else if has_dex {
        // Native libraries alone do not make an app runnable without ART: the
        // Java entry point still has to exist. Only a NativeActivity payload
        // (`lib/<abi>/libmain.so` + the NativeActivity manifest entry) can skip
        // the Java runtime.
        Ok((
            info,
            Plan {
                backend: Backend::Art,
                reason: if has_host_lib {
                    format!("{host_abi} libraries but no NativeActivity entry point")
                } else {
                    "DEX only, needs the Android runtime".into()
                },
            },
        ))
    } else {
        Err(format!(
            "{apk_path} has neither a {host_abi} native payload nor classes.dex"
        ))
    }
}

/// Decide a backend for a bundle, whose libraries live in an ABI split.
fn plan_bundle(path: &std::path::Path) -> Result<(ApkInfo, Plan), String> {
    let b = crate::bundle::Bundle::open(path)?;
    let info = b.info()?;
    let host = crate::nativelib::host_abi();
    let libs = b.native_libs()?;
    let host_lib = libs.iter().any(|(_, l)| l.abi == host);
    let host_native_activity = libs
        .iter()
        .any(|(_, l)| l.abi == host && l.file == "libmain.so");
    let has_dex = b
        .base_bytes()
        .ok()
        .and_then(|d| apk::extract_named_bytes(&d, "classes.dex").ok())
        .is_some();

    if host_native_activity && b.splits.is_empty() {
        Ok((
            info,
            Plan {
                backend: Backend::Native,
                reason: format!("bundle ships a {host} NativeActivity payload"),
            },
        ))
    } else if !b.abis.is_empty() && !host_lib {
        Ok((
            info,
            Plan {
                backend: Backend::Art,
                reason: format!(
                    "bundle is {}-only; ART plus an ARM translator is required",
                    b.abis.join("/")
                ),
            },
        ))
    } else if has_dex {
        Ok((
            info,
            Plan {
                backend: Backend::Art,
                reason: if host_lib {
                    format!("bundle has {host} libraries but no NativeActivity entry point")
                } else {
                    "DEX only, needs the Android runtime".into()
                },
            },
        ))
    } else {
        Err(format!(
            "{}: bundle has neither native libraries nor classes.dex",
            path.display()
        ))
    }
}

/// Where an app's private data lives (`/data/data/<pkg>`, its external files,
/// downloaded game resources): `$PENGUDROID_DATA_ROOT/<pkg>`, by default
/// `$XDG_DATA_HOME/pengudroid/data/<pkg>`. It must survive a reboot and must
/// not live in RAM: `/tmp` is a tmpfs on most desktops, and a game that
/// downloads 20+ GB of resources would fill memory and lose them on reboot.
fn app_data_path(package: &str) -> PathBuf {
    let root = std::env::var_os("PENGUDROID_DATA_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
                .unwrap_or_else(std::env::temp_dir)
                .join("pengudroid/data")
        });
    root.join(package)
}

/// Data an earlier version left in `/tmp/pengudroid-data/<pkg>` is moved here
/// the first time, so an existing login survives the change.
pub fn app_data_dir(package: &str) -> PathBuf {
    let dir = app_data_path(package);
    let legacy = std::env::temp_dir().join("pengudroid-data").join(package);
    if !dir.exists() && legacy.is_dir() && legacy != dir {
        match move_tree(&legacy, &dir) {
            Ok(()) => println!("data: moved {} to {}", legacy.display(), dir.display()),
            Err(e) => eprintln!(
                "data: could not move {} to {}: {e}",
                legacy.display(),
                dir.display()
            ),
        }
    }
    dir
}

/// Move a directory tree, across filesystems if need be (tmpfs to disk).
fn move_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    // A partial copy goes to a sibling name first, so an interrupted move
    // never looks like a complete data directory.
    let staging = to.with_extension("moving");
    let _ = std::fs::remove_dir_all(&staging);
    copy_tree(from, &staging)?;
    std::fs::rename(&staging, to)?;
    std::fs::remove_dir_all(from)
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(entry.path())?, &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// The default prefix for a package: `$XDG_DATA_HOME/pengudroid/prefixes/<pkg>`.
pub fn default_prefix(package: &str) -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    data.join("pengudroid/prefixes").join(package)
}

/// Create the prefix layout and return the environment it defines.
///
/// The layout mirrors what an app expects to be writable: `files`, `cache`,
/// `code_cache` and a `shared_prefs` directory, plus `pengudroid.env` for the
/// user's own overrides (`KEY=VALUE`, `#` comments).
pub fn create_prefix(prefix: &Path, package: &str) -> Result<Vec<(String, String)>, String> {
    for sub in ["files", "cache", "code_cache", "shared_prefs"] {
        let dir = prefix.join(sub);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let env_file = prefix.join("pengudroid.env");
    if !env_file.exists() {
        let mut f = std::fs::File::create(&env_file)
            .map_err(|e| format!("cannot create {}: {e}", env_file.display()))?;
        let _ = writeln!(
            f,
            "# PenguDroid environment overrides for {package}\n\
             # One KEY=VALUE per line; lines starting with '#' are ignored.\n\
             # Example:\n\
             #   PENGUDROID_WINDOW_WIDTH=1600\n"
        );
    }
    let mut out = vec![
        ("ANDROID_DATA".to_string(), prefix.display().to_string()),
        (
            "PENGUDROID_PREFIX".to_string(),
            prefix.display().to_string(),
        ),
        ("HOME".to_string(), prefix.display().to_string()),
    ];
    let text = std::fs::read_to_string(&env_file).unwrap_or_default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            out.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Ok(out)
}

/// The ART runtime to use: `--sysroot`, else `$PENGUDROID_ART_SYSROOT`, else the
/// per-user cache / in-checkout tree. `--sysroot` is an override, not a requirement.
fn art_sysroot(explicit: Option<&str>) -> Option<PathBuf> {
    // Absolute, because the guest runs with the app's asset directory as its
    // working directory: a relative `--sysroot` would resolve against that.
    let absolute = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    if let Some(p) = explicit {
        return Some(absolute(PathBuf::from(p)));
    }
    if let Some(p) = std::env::var_os("PENGUDROID_ART_SYSROOT") {
        return Some(absolute(PathBuf::from(p)));
    }
    crate::runtime::locate()
}

/// Ask once, on a terminal, before spending a gigabyte of bandwidth. Anything
/// non-interactive (the desktop app, scripts, CI) gets instructions instead of
/// a prompt it could never answer.
fn offer_runtime_install() -> Option<PathBuf> {
    use std::io::{IsTerminal, Write};
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return None;
    }
    if std::env::var_os("PENGUDROID_AUTO_RUNTIME").is_some_and(|v| v == "0") {
        return None;
    }
    eprint!(
        "pengudroid launch: no Android runtime found. Download the pinned API-37 runtime now \
         (one time, ~1 GiB)? [y/N] "
    );
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer).is_err() {
        return None;
    }
    if !matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes" | "e" | "evet"
    ) {
        return None;
    }
    match crate::runtime::provision(true) {
        Ok(tree) => Some(tree),
        Err(error) => {
            eprintln!("pengudroid launch: {error}");
            None
        }
    }
}

/// `pengudroid launch <app.apk> [options]`
pub fn launch(args: &[String]) -> i32 {
    let window = match crate::qt_transport::take_window() {
        Ok(fd) => fd,
        Err(e) => { eprintln!("pengudroid launch: {e}"); return 1; }
    };
    let preview_grant = crate::camera_discovery::take_inherited_grant();
    let webview_fd = crate::qt_transport::take(crate::qt_transport::WEBVIEW);
    let mut apk_path: Option<String> = None;
    let mut prefix_arg: Option<String> = None;
    let mut sysroot_arg: Option<String> = None;
    let mut backend_arg: Option<String> = None;
    let mut original_libs = false;
    let mut component: Option<String> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut density: Option<i32> = None;
    let mut signature_apk: Option<String> = None;
    let mut app_args: Vec<String> = Vec::new();
    let mut log_arg: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--prefix" => prefix_arg = it.next().cloned(),
            "--sysroot" => sysroot_arg = it.next().cloned(),
            "--backend" => backend_arg = it.next().cloned(),
            "--original-libs" => original_libs = true,
            "--component" => component = it.next().cloned(),
            "--width" => match it.next().and_then(|v| v.parse().ok()) {
                Some(v) => width = Some(v),
                None => {
                    eprintln!("pengudroid launch: --width needs a number");
                    return 2;
                }
            },
            "--height" => match it.next().and_then(|v| v.parse().ok()) {
                Some(v) => height = Some(v),
                None => {
                    eprintln!("pengudroid launch: --height needs a number");
                    return 2;
                }
            },
            "--log" => log_arg = it.next().cloned(),
            "--signature-apk" => signature_apk = it.next().cloned(),
            "--density" => match it.next().and_then(|v| v.parse().ok()) {
                Some(v) => density = Some(v),
                None => {
                    eprintln!("pengudroid launch: --density needs a number (dpi)");
                    return 2;
                }
            },
            "--" => {
                app_args.extend(it.by_ref().cloned());
                break;
            }
            other if other.starts_with('-') => {
                eprintln!("pengudroid launch: unknown option {other}");
                return 2;
            }
            other => apk_path = Some(other.to_string()),
        }
    }
    if let Some(path) = log_arg {
        if let Err(error) = enable_launch_log(&path) {
            eprintln!("pengudroid launch: cannot open launch log {path}: {error}");
            return 1;
        }
    }
    report_startup_detail("Preparing the Aurora data and cache directories");
    configure_aurora_user_dirs();
    ensure_hybris_static_tls_surplus();
    let Some(apk_path) = apk_path.map(expand_user_path).map(resolve_package_apk_path) else {
        eprintln!(
            "usage: pengudroid launch <app.apk> [--backend auto|native|art] [--original-libs] [--prefix DIR] \
             [--sysroot DIR] [--width PX] [--height PX] [--density DPI] [-- ARGS]"
        );
        return 2;
    };
    if signature_apk.is_some() || std::env::var_os("PENGUDROID_SIGNATURE_APK").is_some() {
        eprintln!("pengudroid: --signature-apk is obsolete; only the launched APK is verified");
    }

    report_startup_detail("Reading the APK manifest and choosing a launch backend");
    let (info, planned) = match plan(&apk_path) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("pengudroid launch: {e}");
            return 1;
        }
    };
    let backend = match backend_arg.as_deref() {
        None | Some("auto") => planned.backend,
        Some("native") => Backend::Native,
        Some("art") => Backend::Art,
        Some(other) => {
            eprintln!("pengudroid launch: unknown backend {other}");
            return 2;
        }
    };

    report_startup_detail("Opening the private Android application data directory");
    let prefix = prefix_arg
        .map(PathBuf::from)
        .unwrap_or_else(|| default_prefix(&info.package));
    let mut env = match create_prefix(&prefix, &info.package) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("pengudroid launch: {e}");
            return 1;
        }
    };

    original_libs |= prefix_flag(&env, "PENGUDROID_ORIGINAL_LIBS");
    if original_libs && (backend != Backend::Art || !cfg!(any(target_arch = "arm", target_arch = "aarch64"))) {
        eprintln!("pengudroid launch: --original-libs requires native ARMv7 or AArch64 and --backend art");
        return 2;
    }

    // RPMs install the APKs in place. Only direct bundle launches need to
    // materialise the base and additional APKs in the app's private prefix.
    let mut app_path = apk_path.clone();
    let mut split_paths = match packaged_split_paths(Path::new(&apk_path)) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("pengudroid launch: {error}");
            return 1;
        }
    };
    let mut bundle_selected_abi: Option<String> = None;
    if crate::bundle::is_bundle(std::path::Path::new(&apk_path)) {
        match crate::bundle::Bundle::open(std::path::Path::new(&apk_path)) {
            Ok(b) => {
                let dir = prefix.join("bundle");
                let abi = bundle_abi(&b, backend);
                bundle_selected_abi = abi.clone();
                match b.extract_to(&dir, abi.as_deref()) {
                    Ok(written) => {
                        println!(
                            "  bundle  : {} ({} members -> {})",
                            b.kind.name(),
                            written.len(),
                            dir.display()
                        );
                        if !b.obb.is_empty() {
                            println!("  obb     : {} file(s)", b.obb.len());
                        }
                        if let Some(base) = written.first() {
                            app_path = base.display().to_string();
                        }
                        for extra in written.iter().skip(1) {
                            split_paths.push(extra.display().to_string());
                        }
                        if !split_paths.is_empty() {
                            println!("  splits  : {}", split_paths.len());
                        }
                    }
                    Err(e) => {
                        eprintln!("pengudroid launch: {e}");
                        return 1;
                    }
                }
            }
            Err(e) => {
                eprintln!("pengudroid launch: {e}");
                return 1;
            }
        }
    }

    if backend == Backend::Native && !split_paths.is_empty() {
        eprintln!("pengudroid launch: split APKs require --backend art");
        return 2;
    }

    // The guest runs in the asset directory, so every path handed to it has to be
    // absolute.
    app_path = std::fs::canonicalize(&app_path)
        .map(|p| p.display().to_string())
        .unwrap_or(app_path);
    for split in &mut split_paths {
        if let Ok(p) = std::fs::canonicalize(&*split) {
            *split = p.display().to_string();
        }
    }

    println!("PenguDroid launch");
    println!("  package : {}", info.package);
    if let Some(v) = &info.version_name {
        println!("  version : {v}");
    }
    if let Some(code) = info.version_code {
        println!("  version code : {code}");
    }
    println!("  apk     : {apk_path}");
    println!("  prefix  : {}", prefix.display());
    println!("  cpu     : {}", host_simd_tier());
    println!("  backend : {} ({})", backend.name(), planned.reason);
    if backend != planned.backend {
        println!("  note    : forced with --backend");
    }
    let _ = std::io::Write::flush(&mut std::io::stdout());

    if bundle_selected_abi.as_deref() == Some("armeabi-v7a") && !cfg!(target_arch = "arm") {
        eprintln!(
            "pengudroid launch: {} only ships 32-bit armeabi-v7a libraries; \
             this PenguDroid build requires a 64-bit arm64-v8a or x86_64 runtime",
            info.package
        );
        return 1;
    }

    let early_broker = if window.is_some() {
        let _span = launch_span("qt.await_broker");
        match crate::broker::Broker::wait_for_qt(&pengudroid_proto::default_socket_path()) {
            Ok(broker) => Some(broker),
            Err(error) => { eprintln!("pengudroid launch: {error}"); return 1; }
        }
    } else {
        None
    };
    let _launch_lock = match acquire_launch_lock(&info.package) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            eprintln!("pengudroid launch: {} is already running", info.package);
            return 0;
        }
        Err(error) => {
            eprintln!("pengudroid launch: cannot create instance lock: {error}");
            return 1;
        }
    };

    match backend {
        Backend::Native => {
            let mut cmd = crate::runner::self_command();
            cmd.arg("native").arg(&app_path);
            if let Some(c) = &component {
                cmd.arg("--component").arg(c);
            }
            if let Some(w) = width {
                cmd.arg("--width").arg(w.to_string());
            }
            if let Some(h) = height {
                cmd.arg("--height").arg(h.to_string());
            }
            apply_env(&mut cmd, &env);
            if let Some(dir) = asset_root(&app_path, &prefix, &split_paths) {
                cmd.current_dir(dir);
            }
            run_child(cmd)
        }
        Backend::Art => {
            report_launch_stage("1/25 LOCATING ANDROID RUNTIME...");
            let Some(sysroot) = art_sysroot(sysroot_arg.as_deref()).or_else(offer_runtime_install)
            else {
                eprintln!(
                    "pengudroid launch: this app needs ART; run `pengudroid runtime --download` \
                     once, pass --sysroot <dir>, or set PENGUDROID_ART_SYSROOT"
                );
                return 1;
            };
            // One broker per Android package, served by threads of this
            // process instead of a forked `__daemon` child: the standalone
            // desktop process already owns the window, so the control socket
            // simply loops back into it. An explicit PENGUDROID_SOCKET (test
            // isolation, wrapper scripts) keeps overriding the location.
            if std::env::var_os("PENGUDROID_SOCKET").is_none() {
                let socket = crate::broker::socket_path_for(&info.package);
                // SAFETY: no thread has been started yet; the broker thread
                // and the ART helper below inherit this environment.
                unsafe { std::env::set_var("PENGUDROID_SOCKET", &socket) };
            }
            // The old __daemon child inherited the launcher's environment.
            // Keep that contract for package-level broker/presenter settings
            // now that the broker is in-process; without this an opt-in such
            // as PENGUDROID_WLEGL_EGL in pengudroid.env would reach only ART.
            crate::broker::apply_configured_environment(&env);
            // Give the broker's Wayland toplevel the desktop file id so Lipstick
            // can attribute the window to this application: an anonymous window
            // makes runtime-manager kill the "failed" launch a few seconds in.
            if std::env::var_os("PENGUDROID_DESKTOP_ID").is_none() {
                if let Some(desktop_id) = aurora_package_name() {
                    // SAFETY: same condition as above — no thread yet.
                    unsafe { std::env::set_var("PENGUDROID_DESKTOP_ID", desktop_id) };
                }
            }
            report_launch_stage("2/25 STARTING RUNTIME BROKER...");
            let mut broker =
                match early_broker.map_or_else(
                    || crate::broker::Broker::start(&pengudroid_proto::default_socket_path()), Ok,
                ) {
                    Ok(broker) => broker,
                    Err(error) => {
                        eprintln!("pengudroid launch: {error}");
                        return 1;
                    }
                };
            // After the broker is up, a stop signal unwinds the whole
            // application (broker, guests, window) in order instead of
            // relying on the sandbox to reap the tree.
            crate::broker::install_signal_handlers();
            let mut surface_size = (width.unwrap_or(720), height.unwrap_or(1280));
            let mut cmd = crate::runner::self_command();
            cmd.arg("art-test")
                .arg("--sysroot")
                .arg(&sysroot)
                .arg("--classpath")
                .arg(&app_path);
            for split in &split_paths {
                cmd.arg("--classpath").arg(split);
            }
            // The guest geometry is one decision for the whole tree, so it is
            // passed to the ART launcher rather than set piecemeal here.
            if let Some(w) = width {
                cmd.arg("--width").arg(w.to_string());
            }
            if let Some(h) = height {
                cmd.arg("--height").arg(h.to_string());
            }
            if let Some(d) = density {
                cmd.arg("--density").arg(d.to_string());
            }
            // The framework's JNI natives live in libandroid_runtime.so and
            // are registered by calling every exported `register_*` entry
            // point, which is what app_process does. libhwui.so registers the
            // renderer's natives (`ThreadedRenderer`, `RenderNode`), without
            // which hardware drawing cannot start.
            cmd.arg("--register-natives")
                .arg("libandroid_runtime.so,libhwui.so");
            // An Activity has no `main(String[])`; the closest honest entry
            // point is the app_process one, `ActivityThread.main`, which is
            // what a device's zygote calls for every app. `--component` only
            // picks *which* activity the host launches, never the entry point.
            let main = "android.app.ActivityThread".to_string();
            // With `--bind-app` the host plays the part `system_server` plays on
            // a device: it posts `BIND_APPLICATION` and then calls
            // `handleLaunchActivity` for the manifest's launcher activity. That
            // is the only path that reaches `ViewRootImpl.performTraversals` and
            // therefore the only one that draws.
            // `--component` overrides only the initial activity. Later activity
            // transitions still need the hosted framework lifecycle.
            let activity = component
                .clone()
                .or_else(|| info.main_activity_name().map(|s| s.to_string()));
            // The display is created in the orientation the activity asks
            // for: a landscape-only game must not be laid out on a portrait
            // panel. `PENGUDROID_DISPLAY=WxH` picks an exact size, and an
            // explicit `PENGUDROID_SURFACE_W`/`_H` pair is left alone.
            let automatic = automatic_viewport(width.is_some() || height.is_some(), |name| {
                std::env::var_os(name).is_some() || env.iter().any(|(k, _)| k == name)
            });
            let tablet_size = std::env::var("PENGUDROID_QT_TABLET_SIZE").ok();
            let tablet = tablet_size.as_deref().filter(|_| automatic)
                .and_then(|size| crate::display::parse_size(size).ok());
            // On a phone the bottom system panel can settle *after* the
            // early VM handoff. Follow the actual Qt item, as for rotating
            // tablets, without enabling screen rotation in the phone UI.
            let phone = tablet_size.is_none() && std::env::var_os("PENGUDROID_QT_HOST").is_some();
            if automatic && (phone || (tablet.is_some() && std::env::var_os("PENGUDROID_QT_ROTATE").is_some())) {
                cmd.env("PENGUDROID_QT_ROTATE", "1");
                cmd.env("PENGUDROID_FOLLOW_RESIZE", "1");
            } else {
                cmd.env_remove("PENGUDROID_QT_ROTATE");
            }
            if let Some(size) = tablet {
                surface_size = (size.width as u32, size.height as u32);
                cmd.env(crate::display::SURFACE_W_ENV, size.width.to_string());
                cmd.env(crate::display::SURFACE_H_ENV, size.height.to_string());
                println!("  display : {}x{} (Qt tablet)", size.width, size.height);
            } else if std::env::var_os(crate::display::SURFACE_W_ENV).is_none()
                && std::env::var_os(crate::display::SURFACE_H_ENV).is_none()
            {
                let orientation = activity
                    .as_deref()
                    .and_then(|name| info.screen_orientation(&info.resolve(name)));
                let requested = std::env::var(crate::display::DISPLAY_ENV).ok();
                let geometry = match crate::display::choose(requested.as_deref(), orientation) {
                    Ok(geometry) => geometry,
                    Err(e) => {
                        eprintln!("pengudroid launch: {e}");
                        return 2;
                    }
                };
                println!(
                    "  display : {}x{} ({})",
                    geometry.width,
                    geometry.height,
                    if requested.as_deref().is_some_and(|t| !t.trim().is_empty()) {
                        crate::display::DISPLAY_ENV
                    } else if geometry.is_landscape() {
                        "the activity is landscape-only"
                    } else {
                        "portrait default"
                    }
                );
                surface_size = (
                    width.unwrap_or(geometry.width.max(1) as u32),
                    height.unwrap_or(geometry.height.max(1) as u32),
                );
                cmd.env(crate::display::SURFACE_W_ENV, geometry.width.to_string());
                cmd.env(crate::display::SURFACE_H_ENV, geometry.height.to_string());
            }
            // Show a host window immediately instead of leaving Lipstick's
            // splash up while ART interprets the application startup code.
            // With no explicit size, Aurora takes the current wl_output mode
            // instead of inventing a fixed phone resolution.
            let use_wayland_output = tablet.is_none()
                && aurora_hybris_host()
                && automatic;
            let requested_size = if use_wayland_output {
                (0, 0)
            } else {
                surface_size
            };
            report_startup_detail("Requesting an Android surface and negotiating its viewport");
            let _loading_surface = match precreate_loading_surface(
                requested_size.0,
                requested_size.1,
                &info.package,
            ) {
                Ok((client, id, output_size)) => {
                    report_launch_stage_to(id, "3/25 APPLICATION WINDOW READY...");
                    if use_wayland_output {
                        cmd.env(crate::display::SURFACE_W_ENV, output_size.0.to_string());
                        cmd.env(crate::display::SURFACE_H_ENV, output_size.1.to_string());
                        println!("  wayland : output {}x{} px", output_size.0, output_size.1,);
                    }
                    cmd.env("PENGUDROID_SURFACE_ID", id.to_string());
                    Some((client, id, output_size))
                }
                Err(error) => {
                    eprintln!("pengudroid launch: loading surface unavailable: {error}");
                    if window.is_some() {
                        return 1;
                    }
                    None
                }
            };
            if let Some(activity) = &activity {
                cmd.arg("--bind-app");
                cmd.env("PENGUDROID_LAUNCH_ACTIVITY", activity);
                println!("  activity: {activity}");
            } else {
                println!(
                    "  note    : no launcher activity in the manifest; starting via \
                     ActivityThread.main"
                );
            }
            // The prefix overrides the guest's `HOME`, so the keymap for this
            // package has to be resolved against the host's configuration now
            // and passed through (the GUI writes the same path).
            cmd.env(
                "PENGUDROID_KEYMAP_PATH",
                pengudroid_input::keymap::keymap_path(&info.package),
            );
            // Export MangoHud configuration only when the overlay was
            // explicitly requested. A non-empty MANGOHUD_CONFIG itself enables
            // the in-frame overlay, so setting it unconditionally enabled the
            // FPS widget for every production launcher invocation.
            let fps_requested = std::env::var("PENGUDROID_FPS_METER")
                .is_ok_and(|v| v == "1" || v == "true")
                || std::env::var("MANGOHUD").is_ok_and(|v| v == "1" || v == "true");
            if std::env::var_os("MANGOHUD").is_none()
                && std::env::var("PENGUDROID_FPS_METER").is_ok_and(|v| v == "1" || v == "true")
            {
                cmd.env("MANGOHUD", "1");
            }
            if fps_requested && std::env::var_os("MANGOHUD_CONFIG").is_none() {
                cmd.env(
                    "MANGOHUD_CONFIG",
                    "fps,frametime,gpu_stats,position=top-left",
                );
            }
            // Same for app data: resolved against the host's HOME, before the
            // prefix replaces it, so data persists across launches and prefixes.
            if std::env::var_os("PENGUDROID_DATA_ROOT").is_none() {
                if let Some(root) = app_data_dir(&info.package).parent() {
                    cmd.env("PENGUDROID_DATA_ROOT", root);
                }
            }
            cmd.arg("--main").arg(main);
            // Enable the ARM64 translator whenever explicitly requested via
            // `PENGUDROID_NATIVE_BRIDGE_LIB` OR automatically when launching an
            // ARM64-only app (`arm64-v8a` without `x86_64`) and an installed
            // bridge tree (next to the exe or in the AppImage cache) is found.
            // Native ARM64 payloads need no translation on an AArch64 host.
            // Berberis in this tree is strictly an ARM64-to-x86_64 bridge.
            let needs_arm64_bridge = cfg!(target_arch = "x86_64")
                && is_arm64_only_payload(bundle_selected_abi.as_deref(), &app_path, &split_paths);
            let explicit_bridge = std::env::var("PENGUDROID_NATIVE_BRIDGE_LIB").ok();
            #[cfg(not(target_arch = "x86_64"))]
            if explicit_bridge.is_some() {
                eprintln!("pengudroid launch: the bundled Berberis bridge is only supported on x86_64 hosts");
                return 1;
            }
            let bridge_setup = if let Some(explicit) = explicit_bridge {
                let path = PathBuf::from(&explicit);
                let dir = if path.is_dir() {
                    path.clone()
                } else {
                    path.parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| path.clone())
                };
                let guest = std::env::var_os("PENGUDROID_ARM64_GUEST_ROOT")
                    .map(PathBuf::from)
                    .or_else(|| guest_root_for_bridge(&dir));
                Some((path, dir, guest))
            } else if needs_arm64_bridge {
                find_arm64_bridge_dir().map(|(dir, guest)| (dir.clone(), dir, guest))
            } else {
                None
            };
            if let Some((bridge_arg, bridge_dir, guest_root)) = bridge_setup {
                cmd.arg("--bridge-lib").arg(&bridge_arg);
                let name = std::env::var("PENGUDROID_NATIVE_BRIDGE_NAME")
                    .unwrap_or_else(|_| "libberberis_arm64.so".to_string());
                cmd.arg("--native-bridge").arg(name);
                cmd.arg("--init-bridge")
                    .arg(pengudroid_nativebridge::ARM64_ISA);
                cmd.arg("--xmx").arg("128m");
                if std::env::var_os("PENGUDROID_NATIVE_BRIDGE_LIB").is_none() {
                    cmd.env("PENGUDROID_NATIVE_BRIDGE_LIB", &bridge_arg);
                }
                if std::env::var_os("PENGUDROID_GL_FORWARDERS").is_none()
                    && bridge_dir.join("libEGL.so").exists()
                {
                    cmd.env("PENGUDROID_GL_FORWARDERS", &bridge_dir);
                }
                if std::env::var_os("PENGUDROID_ARM64_GUEST_ROOT").is_none() {
                    if let Some(root) = guest_root {
                        cmd.env("PENGUDROID_ARM64_GUEST_ROOT", root);
                    }
                }
                if std::env::var_os("PENGUDROID_BRIDGE_TLS").is_none() {
                    cmd.env("PENGUDROID_BRIDGE_TLS", "1");
                }
                if std::env::var_os("BERBERIS_FLAGS").is_none() {
                    cmd.env("BERBERIS_FLAGS", "glibc-host-thread-id-handoff");
                }
                if std::env::var_os("BERBERIS_MODE").is_none() {
                    cmd.env("BERBERIS_MODE", "two-gear");
                }
                if std::env::var_os("PENGUDROID_GLESHIM").is_none() {
                    if let Some(g) = crate::nativelib::find_gleshim() {
                        cmd.env("PENGUDROID_GLESHIM", g);
                    }
                }
                println!("  bridge  : arm64 ({})", bridge_dir.display());
            } else if needs_arm64_bridge {
                eprintln!(
                    "  warning : ARM64-only payload detected, but libberberis_arm64.so was not found \
                     (set PENGUDROID_NATIVE_BRIDGE_LIB)"
                );
            }
            let preferences = Settings::load(&prefix).unwrap_or_else(|error| {
                eprintln!("pengudroid launch: ignoring launch.json ({error}); using defaults");
                Settings::default()
            });
            preferences.apply_media(&mut env);
            apply_aurora_package_env(&mut cmd, &info, &env);
            apply_art_guest_env(
                &mut cmd,
                &env,
                std::env::var_os("PENGUDROID_QT_HOST").is_some(),
            );
            // art-test may exec __art. Keep ownership here in the supervising
            // process, and never reuse a directory containing prepared DSOs.
            cmd.env_remove("PENGUDROID_ORIGINAL_LIB_DIR");
            let _original_libraries = if original_libs {
                let mut apks = vec![app_path.clone()];
                apks.extend_from_slice(&split_paths);
                let abi = crate::nativelib::host_abi();
                let prefix = match prefix.canonicalize() {
                    Ok(path) => path,
                    Err(error) => {
                        eprintln!("pengudroid launch: cannot resolve {}: {error}", prefix.display());
                        return 1;
                    }
                };
                let dir = match apk::stage_original_libraries(&prefix.join("code_cache"), &apks, abi) {
                    Ok(dir) => dir,
                    Err(error) => {
                        eprintln!("pengudroid launch: {error}");
                        return 1;
                    }
                };
                println!("pengudroid launch: original {abi} libraries from {} APK(s)", apks.len());
                cmd.env("PENGUDROID_PREFIX", prefix)
                    .env("PENGUDROID_ORIGINAL_LIB_DIR", dir.path())
                    .env("PENGUDROID_NATIVE_LIB_DIR", dir.path())
                    .env("PENGUDROID_NATIVE_LIB_DIRS", dir.path());
                Some(dir)
            } else {
                None
            };
            if info.package == "ru.vk.store" {
                // The child's HOME is the private Android prefix. Export to
                // the launcher's Downloads instead, under Aurora's own grant.
                if let Some(home) = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                {
                    cmd.env("PENGUDROID_RUSTORE_DOWNLOADS", home.join("Downloads"));
                    cmd.env("PENGUDROID_PROP_fw.revocable_fd", "1");
                }
            }
            let setting = |key: &str| {
                std::env::var(key)
                    .ok()
                    .or_else(|| {
                        env.iter()
                            .find(|(name, _)| name == key)
                            .map(|(_, value)| value.clone())
                    })
            };
            // Packaged ODEX pairs target the extracted DEX locations, not the APK.
            let direct = prefix_flag(&env, "PENGUDROID_APK_CLASSPATH");
            configure_art_execution(
                &mut cmd,
                if direct { 0 } else { crate::apk::precompiled_odex_count(&app_path) },
                setting("PENGUDROID_ART_JIT").as_deref(),
                setting("PENGUDROID_ART_VM_OPTIONS").as_deref(),
                &preferences,
            );
            if !app_args.is_empty() {
                cmd.arg("--").args(&app_args);
            }
            if let Some(dir) = asset_root(&app_path, &prefix, &split_paths) {
                cmd.current_dir(dir);
            }
            inherit_launch_timings(&mut cmd);
            crate::camera_discovery::forward_grant(&mut cmd, preview_grant.as_ref());
            crate::qt_transport::forward(&mut cmd, crate::qt_transport::WEBVIEW, webview_fd.as_ref());
            report_startup_detail("Starting the ART helper and waiting for Android framework initialization");
            crate::qt_transport::forward(&mut cmd, crate::qt_transport::WINDOW, window.as_ref());
            let status = crate::broker::supervise(cmd, (preview_grant, webview_fd, window));
            finish_art_application(status, &_loading_surface);
            // Join the broker thread so the process cannot exit while the
            // compositor still holds buffers published by it.
            broker.shutdown();
            status
        }
    }
}

/// ART owns the Android lifecycle. Once it exits, do not leave the early
/// Wayland surface (or a last black buffer) looking like a live application.
/// The caller then shuts down and joins the in-process broker; an externally
/// supplied daemon remains owned by its harness.
fn finish_art_application(status: i32, loading_surface: &Option<(crate::Client, u32, (u32, u32))>) {
    eprintln!("pengudroid launch: ART exited; closing the application (status {status})");
    let Some((client, surface_id, _)) = loading_surface else {
        return;
    };
    // The broker can be stuck behind a compositor/graphics lock precisely
    // when ART died. Cleanup is best-effort, but the CLI itself must not stay
    // alive forever waiting for a reply that can never arrive.
    if let Err(error) = client.set_request_timeout(Some(std::time::Duration::from_millis(500))) {
        eprintln!("pengudroid launch: cannot bound ART cleanup requests: {error}");
        return;
    }
    let signal = (129..=192).contains(&status).then_some(status - 128);
    let abnormal = !matches!(signal, Some(9 | 15));
    if status != 0 && abnormal {
        let reason = match signal {
            Some(4) => "SIGILL (4)".to_string(),
            Some(6) => "SIGABRT (6)".to_string(),
            Some(7) => "SIGBUS (7)".to_string(),
            Some(11) => "SIGSEGV (11)".to_string(),
            Some(signal) => format!("SIGNAL {signal}"),
            None => format!("EXIT {status}"),
        };
        let text = format!("ART CRASH: {reason} - SEE LAUNCH LOG");
        // The broker returns the early surface to its living launcher when
        // ART dies, so the existing foreground window becomes the error page.
        let mut shown = false;
        for attempt in 0..40 {
            match client.request(&pengudroid_proto::Message::SetSurfaceStatus {
                surface_id: *surface_id,
                status: text.clone(),
            }) {
                Ok((pengudroid_proto::Message::Ack, _)) => {
                    shown = true;
                    break;
                }
                Ok((_reply, _)) if attempt < 39 => {
                    // Wait for reap_surfaces to return ownership from ART.
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Ok((reply, _)) => {
                    eprintln!("pengudroid launch: cannot show ART crash status: {reply:?}");
                    break;
                }
                Err(error) => {
                    eprintln!("pengudroid launch: cannot show ART crash status: {error}");
                    break;
                }
            }
        }
        // The Qt host retains the error screen independently of this surface.
        if shown && std::env::var_os("PENGUDROID_QT_HOST").is_none() {
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
    }
    if let Err(error) = client.request(&pengudroid_proto::Message::DestroySurface {
        surface_id: *surface_id,
    }) {
        eprintln!("pengudroid launch: cannot destroy ART surface: {error}");
    }
    eprintln!("pengudroid launch: ART cleanup finished");
}

/// Use package-owned executable libraries when running from an Aurora desktop
/// launcher. Home and /tmp are noexec there, and the desktop session does not
/// carry the environment used by interactive art-test debugging.
/// Current APM package's data directory, derived from the resolved executable
/// (/opt/app/<package>/<version>/bin/<executable>). This supports standalone
/// Android application packages instead of assuming the MaxNext package.
pub(crate) fn aurora_package_data_dir() -> Option<PathBuf> {
    // A multi-call binary may sit anywhere in its package (the aurora-qt
    // layout stages it under /usr/share/<package>/runtime-bin so the Silica
    // application can be /usr/bin/<package>). The package name baked at
    // build time resolves the APM data directory in that case; the
    // executable-derived paths below stay authoritative when nothing is
    // baked or the baked name has no install yet.
    if let Some(package) = option_env!("PENGUDROID_AURORA_PACKAGE") {
        let data = PathBuf::from("/opt/app").join(package).join("current/data");
        if data.is_dir() {
            return Some(data);
        }
    }
    // Qt supplies the sidecar path even when a legacy package uses ld-linux.
    // Resolve the APM version once so the runtime and data stay together.
    if let Some(sidecar) = std::env::var_os("PENGUDROID_SELF_EXE")
        .and_then(|path| std::fs::canonicalize(path).ok())
    {
        if let Some(data) = aurora_qt_runtime_data_dir(&sidecar) {
            return Some(data);
        }
    }
    let executable = std::env::current_exe().ok()?;
    if let Some(data) = aurora_qt_runtime_data_dir(&executable) {
        return Some(data);
    }
    // Inside Firejail current_exe may be /usr/bin/<package> even though APM
    // stores its data below /opt/app. The executable name is the package name.
    if let Some(package) = executable.file_name() {
        let data = PathBuf::from("/opt/app").join(package).join("current/data");
        if data.is_dir() {
            return Some(data);
        }
    }
    let executable = std::fs::canonicalize(&executable).unwrap_or(executable);
    let bin = executable.parent()?;
    if bin.file_name()? != "bin" {
        return None;
    }
    let data = bin.parent()?.parent()?.join("data");
    data.is_dir().then_some(data)
}

fn aurora_qt_runtime_data_dir(sidecar: &Path) -> Option<PathBuf> {
    if sidecar.file_name()? != "pengudroid" {
        return None;
    }
    let bin = sidecar.parent()?;
    let version = match bin.file_name()?.to_str()? {
        "libexec" => bin.parent()?,
        "runtime-bin" if bin.parent()?.file_name()? == "data" => bin.parent()?.parent()?,
        _ => return None,
    };
    (version.parent()?.parent()? == Path::new("/opt/app")).then(|| version.join("data"))
}

/// Keep the signed provider separate from libraries supplied by an arbitrary APK.
/// Older MaxNext packages bundled the provider beside the APK's own libraries.
pub(crate) fn aurora_webview_provider_dir(app_lib: &Path) -> Option<PathBuf> {
    let dedicated = app_lib.with_file_name("webview-provider");
    if [
        "libwebviewchromium.so",
        "libwebviewchromium_plat_support.so",
        "libwebviewchromium_loader.so",
        "libcrashpad_handler_trampoline.so",
    ]
    .iter()
    .all(|name| dedicated.join(name).is_file())
    {
        return Some(dedicated);
    }
    app_lib
        .join("libwebviewchromium.so")
        .is_file()
        .then(|| app_lib.to_path_buf())
}

fn aurora_package_name() -> Option<String> {
    // data -> version -> package
    Some(
        aurora_package_data_dir()?
            .parent()?
            .parent()?
            .file_name()?
            .to_string_lossy()
            .into_owned(),
    )
}

fn aurora_application_name() -> Option<String> {
    aurora_package_name()?.rsplit('.').next().map(str::to_owned)
}

/// The organization part of the installed package's name (`ru.example` of
/// `ru.example.MyApp`), which is also the sandbox `OrganizationName` that owns
/// the per-user data directories. Packages built by the PenguDroid Packager
/// may use any organization, so this is derived rather than hardcoded.
fn aurora_organization_name() -> Option<String> {
    let package = aurora_package_name()?;
    let (organization, _) = package.rsplit_once('.')?;
    (!organization.is_empty()).then(|| organization.to_string())
}

/// `~/.local/share/<OrganizationName>/<ApplicationName>` and its cache
/// counterpart for the running package.
fn aurora_user_dirs() -> Option<(PathBuf, PathBuf)> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let application = aurora_application_name()?;
    let organization =
        aurora_organization_name().unwrap_or_else(|| "io.github.denizomer10".to_string());
    Some((
        home.join(format!(".local/share/{organization}/{application}")),
        home.join(format!(".cache/{organization}/{application}")),
    ))
}

/// Never replace explicit dimensions with a Wayland output or a Qt viewport.
fn automatic_viewport(explicit_dimensions: bool, configured: impl Fn(&str) -> bool) -> bool {
    use crate::display::{DISPLAY_ENV, SURFACE_H_ENV, SURFACE_W_ENV};
    !explicit_dimensions && ![DISPLAY_ENV, SURFACE_W_ENV, SURFACE_H_ENV].into_iter().any(configured)
}

fn theme_scaled_density_dpi(ratio: f64) -> Option<i32> {
    let dpi = (ratio * 1.5 * 160.0).round();
    (ratio.is_finite() && ratio > 0.0 && (80.0..=960.0).contains(&dpi)).then_some(dpi as i32)
}

// Aurora's Display settings default the switch to on when the key is
// absent. Only the Qt host mirrors that default in FullPortrait mode.
fn statusbar_enabled(as_inset: Option<bool>, visible: Option<bool>, qt_host: bool) -> bool {
    as_inset.unwrap_or(qt_host) && visible.unwrap_or(true)
}

fn visible_statusbar_inset(visible: bool, statusbar: i32, cutout: i32) -> i32 {
    let statusbar = if visible { statusbar } else { 0 };
    statusbar.max(cutout).clamp(0, 4096)
}

/// Resolve the status-bar height exactly like aurora_embedder's
/// `GetStatusBarHeight()` (`flutter/shell/platform/aurora/view/
/// view_behavior_activity.cc`): a positive `statusbar/height` wins; otherwise
/// the height is `2 * (padding_medium + padding_small) + icon_size_small` with
/// `padding_medium = 2 * padding_small`, where 32 and 6 are the Silica theme
/// defaults used when their dconf keys are missing as well.
fn embedder_statusbar_height(height: Option<i32>, icon_size_small: Option<i32>, padding_small: Option<i32>) -> i32 {
    if let Some(height) = height.filter(|height| *height > 0) {
        return height;
    }
    let icon_size_small = icon_size_small.unwrap_or(32);
    let padding_small = padding_small.unwrap_or(6);
    let padding_medium = 2 * padding_small;
    2 * (padding_medium + padding_small) + icon_size_small
}

#[derive(Clone, Copy, Default)]
struct DconfValues {
    pixel_ratio: Option<f64>,
    top_inset: Option<i32>,
    cutout_inset: Option<i32>,
    night: Option<NightMode>,
}

fn read_aurora_settings(
    client: *mut std::ffi::c_void,
    read_inset: bool,
    read_theme: bool,
) -> Option<DconfValues> {
    use std::ffi::{c_char, c_void, CString};
    type DconfClientNew = unsafe extern "C" fn() -> *mut c_void;
    type DconfClientRead = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
    type VariantGetBoolean = unsafe extern "C" fn(*mut c_void) -> i32;
    type VariantGetTypeString = unsafe extern "C" fn(*mut c_void) -> *const c_char;
    type VariantGetInt16 = unsafe extern "C" fn(*mut c_void) -> i16;
    type VariantGetInt = unsafe extern "C" fn(*mut c_void) -> i32;
    type VariantGetInt64 = unsafe extern "C" fn(*mut c_void) -> i64;
    type VariantGetDouble = unsafe extern "C" fn(*mut c_void) -> f64;
    type Unref = unsafe extern "C" fn(*mut c_void);
    unsafe {
        let library = CString::new("libdconf.so.1").ok()?;
        let handle = libc::dlopen(library.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        if handle.is_null() {
            return None;
        }
        let symbol = |name: &str| {
            let name = CString::new(name).ok()?;
            let symbol = libc::dlsym(handle, name.as_ptr());
            (!symbol.is_null()).then_some(symbol)
        };
        let new: DconfClientNew = std::mem::transmute(symbol("dconf_client_new")?);
        let read: DconfClientRead = std::mem::transmute(symbol("dconf_client_read")?);
        let get_boolean: VariantGetBoolean = std::mem::transmute(symbol("g_variant_get_boolean")?);
        let get_type_string: VariantGetTypeString =
            std::mem::transmute(symbol("g_variant_get_type_string")?);
        let get_int16: VariantGetInt16 = std::mem::transmute(symbol("g_variant_get_int16")?);
        let get_int: VariantGetInt = std::mem::transmute(symbol("g_variant_get_int32")?);
        let get_int64: VariantGetInt64 = std::mem::transmute(symbol("g_variant_get_int64")?);
        let get_double: VariantGetDouble = std::mem::transmute(symbol("g_variant_get_double")?);
        let variant_unref: Unref = std::mem::transmute(symbol("g_variant_unref")?);
        let object_unref: Unref = std::mem::transmute(symbol("g_object_unref")?);
        let owned = client.is_null();
        let client = if owned { new() } else { client };
        if client.is_null() {
            return None;
        }
        let read_variant = |key: &str| {
            let key = CString::new(key).ok()?;
            let value = read(client, key.as_ptr());
            (!value.is_null()).then_some(value)
        };
        let read_bool = |key: &str| {
            let value = read_variant(key)?;
            let result = get_boolean(value) != 0;
            variant_unref(value);
            Some(result)
        };
        // Silica stores theme_pixel_ratio as either an integer (1 on
        // MVK-T2101) or a double (1.25 on R570E). GLib getters require an
        // exact type match; keep fractions until converting pixel lengths.
        let read_number = |key: &str| {
            let value = read_variant(key)?;
            let result = match *get_type_string(value) as u8 {
                b'n' => f64::from(get_int16(value)),
                b'i' => f64::from(get_int(value)),
                b'x' => get_int64(value) as f64,
                b'd' => get_double(value),
                _ => {
                    variant_unref(value);
                    return None;
                }
            };
            variant_unref(value);
            Some(result)
        };
        let read_int = |key: &str| read_number(key).map(|value| value as i32);
        // Density is fixed for the lifetime of the guest, unlike insets.
        let pixel_ratio = if owned {
            read_number("/desktop/sailfish/silica/theme_pixel_ratio")
        } else {
            None
        };
        let cutout_inset = read_inset.then(|| {
            read_int("/desktop/sailfish/silica/cutout_area/height").unwrap_or(0).clamp(0, 4096)
        });
        let top_inset = read_inset.then(|| {
            let configured_height = read_int("/desktop/sailfish/silica/statusbar/height");
            let theme_height = std::env::var("PENGUDROID_QT_STATUSBAR_HEIGHT")
                .ok()
                .and_then(|value| value.parse::<i32>().ok());
            let statusbar = embedder_statusbar_height(
                configured_height.filter(|h| *h > 0).or(theme_height),
                read_int("/desktop/sailfish/silica/icon_size_small"),
                read_int("/desktop/sailfish/silica/padding_small"),
            );
            let as_inset = read_bool("/desktop/sailfish/silica/statusbar/statusbarAsInset");
            let visible = read_bool("/desktop/sailfish/silica/statusbar/visible");
            let qt_host = std::env::var_os("PENGUDROID_QT_HOST").is_some();
            let enabled = statusbar_enabled(as_inset, visible, qt_host);
            let cutout = cutout_inset.unwrap_or(0);
            let inset = visible_statusbar_inset(enabled, statusbar, cutout);
            if owned {
                println!(
                    "pengudroid launch: dconf statusbarAsInset={as_inset:?} statusbar={statusbar}px (height key: {}) cutout={cutout}px visible={enabled} -> top inset={inset}px",
                    configured_height.map_or("unset".to_string(), |value| value.to_string())
                );
            }
            inset
        });
        let night = if read_theme {
            NightMode::from_dconf(read_int(COLOR_SCHEME_KEY).unwrap_or(0))
        } else {
            None
        };
        if owned {
            object_unref(client);
        }
        Some(DconfValues {
            pixel_ratio,
            top_inset,
            cutout_inset,
            night,
        })
    }
}

struct DconfWatch {
    fd: i32,
    inset: bool,
    theme: bool,
    last: DconfValues,
}

impl DconfWatch {
    fn refresh(&mut self, client: *mut std::ffi::c_void) {
        let Some(next) = read_aurora_settings(client, self.inset, self.theme) else {
            return;
        };
        let send = |event: Setting| {
            let bytes = event.encode();
            unsafe { libc::write(self.fd, bytes.as_ptr().cast(), bytes.len()) == 4 }
        };
        if let Some(inset) = next.top_inset.filter(|h| Some(*h) != self.last.top_inset) {
            if send(Setting::TopInset(inset)) {
                self.last.top_inset = Some(inset);
                println!("pengudroid launch: forwarded changed dconf top inset={inset}px");
            }
        }
        if let Some(inset) = next.cutout_inset.filter(|h| Some(*h) != self.last.cutout_inset) {
            if send(Setting::CutoutInset(inset)) {
                self.last.cutout_inset = Some(inset);
            }
        }
        if let Some(mode) = next.night.filter(|m| Some(*m) != self.last.night) {
            if send(Setting::NightMode(mode)) {
                self.last.night = Some(mode);
                println!("pengudroid launch: forwarded changed dconf theme={}", mode.as_str());
            }
        }
    }
}

unsafe extern "C" fn dconf_settings_changed(
    client: *mut std::ffi::c_void,
    _prefix: *const std::ffi::c_char,
    _changes: *const *const std::ffi::c_char,
    _tag: *const std::ffi::c_char,
    user_data: *mut std::ffi::c_void,
) {
    // The DConfClient and callbacks run on this one GLib main context.
    (&mut *user_data.cast::<DconfWatch>()).refresh(client);
}

/// Run DConfClient in the host launcher, and pass only the derived settings
/// to the ART child (which must not load host GLib/DConf).
fn spawn_aurora_dconf_settings_listener(mut state: DconfWatch) {
    std::thread::spawn(move || {
        let mut run = || -> Option<()> {
            use std::ffi::{c_char, c_void, CString};
            type New = unsafe extern "C" fn() -> *mut c_void;
            type Watch = unsafe extern "C" fn(*mut c_void, *const c_char);
            type LoopNew = unsafe extern "C" fn(*mut c_void, i32) -> *mut c_void;
            type LoopRun = unsafe extern "C" fn(*mut c_void);
            type SignalConnect = unsafe extern "C" fn(
                *mut c_void,
                *const c_char,
                *mut c_void,
                *mut c_void,
                *mut c_void,
                i32,
            ) -> u64;
            unsafe {
                let library = CString::new("libdconf.so.1").ok()?;
                let handle = libc::dlopen(library.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                if handle.is_null() {
                    return None;
                }
                let symbol = |name: &str| {
                    let name = CString::new(name).ok()?;
                    let symbol = libc::dlsym(handle, name.as_ptr());
                    (!symbol.is_null()).then_some(symbol)
                };
                let new: New = std::mem::transmute(symbol("dconf_client_new")?);
                let watch: Watch = std::mem::transmute(symbol("dconf_client_watch_sync")?);
                let connect: SignalConnect = std::mem::transmute(symbol("g_signal_connect_data")?);
                let loop_new: LoopNew = std::mem::transmute(symbol("g_main_loop_new")?);
                let loop_run: LoopRun = std::mem::transmute(symbol("g_main_loop_run")?);
                let client = new();
                if client.is_null() {
                    return None;
                }
                let signal = CString::new("changed").ok()?;
                if connect(
                    client,
                    signal.as_ptr(),
                    dconf_settings_changed as *mut c_void,
                    (&mut state as *mut DconfWatch).cast(),
                    std::ptr::null_mut(),
                    0,
                ) == 0
                {
                    return None;
                }
                // The silica directory itself holds icon_size_small and
                // padding_small, the two theme keys behind the embedder's
                // status-bar height fallback.
                if state.inset {
                    for path in [
                        c"/desktop/sailfish/silica/",
                        c"/desktop/sailfish/silica/statusbar/",
                        c"/desktop/sailfish/silica/cutout_area/",
                    ] {
                        watch(client, path.as_ptr());
                    }
                }
                if state.theme {
                    let path = CString::new(COLOR_SCHEME_KEY).ok()?;
                    watch(client, path.as_ptr());
                }
                // A setting can change between the pre-launch read and
                // subscribing. Re-read now so that update cannot be lost.
                state.refresh(client);
                let main_loop = loop_new(std::ptr::null_mut(), 0);
                if main_loop.is_null() {
                    return None;
                }
                println!("pengudroid launch: listening for dconf settings (inset={}, theme={})",
                         state.inset, state.theme);
                loop_run(main_loop);
            }
            Some(())
        };
        let _ = run();
    });
}

fn aurora_theme_density_dpi(pixel_ratio: Option<f64>) -> Option<(f64, i32)> {
    let ratio = pixel_ratio.or_else(|| {
        // Keep a generic-host fallback; on Aurora the in-process path above is
        // required because application launchers run inside Sailjail.
        let output = std::process::Command::new("dconf")
            .args(["read", "/desktop/sailfish/silica/theme_pixel_ratio"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        std::str::from_utf8(&output.stdout)
            .ok()?
            .trim()
            .parse::<f64>()
            .ok()
    })?;
    theme_scaled_density_dpi(ratio).map(|dpi| (ratio, dpi))
}

fn aurora_hybris_host() -> bool {
    let egl = if cfg!(target_arch = "arm") {
        "/usr/libexec/droid-hybris/system/lib/libEGL.so"
    } else {
        "/usr/libexec/droid-hybris/system/lib64/libEGL.so"
    };
    Path::new("/usr/lib/libhybris-common.so.1").is_file() && Path::new(egl).is_file()
}

/// glibc reserves a small static TLS surplus for libraries `dlopen`ed after
/// startup. Host Hybris (`libhybris-common`) is built with an initial-exec TLS
/// segment, and its size is stack-specific: the tetris VM ships
/// `/opt/libhybris-tetris` with a 4240-byte block where Dialog-S needs 128
/// bytes. A process that has already mapped the Android libraries no longer
/// has that much surplus left, so `dlmopen`/`dlopen` of the host `libEGL`
/// fails with "cannot allocate memory in static TLS block"; `eglGetDisplay`
/// then returns `EGL_NO_DISPLAY` and HWUI aborts (the guest) or the broker
/// reports "libEGL.so.1 unavailable" for its presenter. Reserve the surplus in
/// this process so the broker thread and the ART helper inherit it.
const HYBRIS_STATIC_TLS_TUNABLE: &str = "glibc.rtld.optional_static_tls=32768";

/// Append the surplus tunable unless the caller already tuned it explicitly.
fn add_static_tls_surplus(tunables: &str) -> Option<String> {
    if tunables.split(':').any(|entry| {
        entry
            .trim_start()
            .starts_with("glibc.rtld.optional_static_tls=")
    }) {
        return None;
    }
    let mut merged = tunables.to_string();
    if !merged.is_empty() {
        merged.push(':');
    }
    merged.push_str(HYBRIS_STATIC_TLS_TUNABLE);
    Some(merged)
}

fn ensure_hybris_static_tls_surplus() {
    if !cfg!(any(target_arch = "aarch64", target_arch = "arm")) {
        return;
    }
    if !aurora_hybris_host() {
        return;
    }
    let current = std::env::var("GLIBC_TUNABLES").unwrap_or_default();
    let Some(merged) = add_static_tls_surplus(&current) else {
        return;
    };
    // SAFETY: option parsing has finished and no thread has started yet; the
    // daemon and the ART helper are spawned from this process later.
    unsafe { std::env::set_var("GLIBC_TUNABLES", merged) };
}

/// Shared pthread TLS is an ABI requirement of the Hybris graphics stack,
/// not a property of the guest APK. Older packages may lack either DSO.
fn aurora_hybris_pthread_search_path(arch: &str, lib: &Path) -> Option<String> {
    let libdir = match arch {
        "arm" => "lib",
        "aarch64" => "lib64",
        _ => return None,
    };
    if !lib.join("libpengudroid_hybris_pthread.so").is_file() {
        return None;
    }
    let preload = lib.join("libpengudroid_hybris_pthread_bionic.so").canonicalize().ok()?;
    if !preload.is_file() {
        return None;
    }
    Some(format!(
        "/usr/libexec/droid-hybris/system/{libdir}:/system/{libdir}:/odm/{libdir}:/vendor/{libdir}:{}",
        preload.parent()?.display(),
    ))
}

/// The ARMv7 store uses a source-built AVC bridge, not the AArch64 plugin.
/// Check the packaged dynamic symbol strings before replacing in-process AAC.
fn has_armv7_player(lib: &Path) -> bool {
    use std::io::Read;
    let contains = |name: &str, symbols: &[&[u8]]| {
        let Ok(file) = std::fs::File::open(lib.join(name)) else { return false };
        let mut bytes = Vec::new();
        file.take(128 * 1024).read_to_end(&mut bytes).is_ok()
            && symbols.iter().all(|symbol| bytes.windows(symbol.len()).any(|s| s == *symbol))
    };
    ["libcodec2_soft_common.so", "libcodec2_soft_aacdec.so", "libFraunhoferAAC.so"]
        .iter().all(|name| lib.join(name).is_file())
        && contains("libcodec2_soft_avcdec.so", &[b"pengudroid_avc_armv7_bridge_v1\0"])
        && contains("libcodec2_hidl@1.0.so", &[
            b"pengudroid_codec2_arm32_store\0",
            b"pengudroid_codec2_arm32_allocate\0",
            b"pengudroid_codec2_arm32_import\0",
            b"PENGUDROID_CODEC2_AAC\0",
        ])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArmPlayer {
    Disabled,
    Software,
    StreamCamera,
}

fn arm_player(
    lib: &Path,
    auto_streamcamera: bool,
    setting: impl Fn(&str) -> Option<bool>,
) -> ArmPlayer {
    // Opting out of the hardware backend still permits software AVC/AAC.
    let hardware = setting("PENGUDROID_STREAMCAMERA");
    if (setting("PENGUDROID_CODEC2_AVC") != Some(true) && hardware != Some(true))
        || setting("PENGUDROID_NO_CODEC2_SERVICE") == Some(true)
        || setting("PENGUDROID_CODEC2_ARM32") == Some(false)
        || setting("PENGUDROID_CODEC2_AAC") == Some(false)
        || !has_armv7_player(lib)
    {
        ArmPlayer::Disabled
    } else if hardware.unwrap_or(auto_streamcamera) {
        ArmPlayer::StreamCamera
    } else {
        ArmPlayer::Software
    }
}

// A Qt host does not imply a Qt guest. Inspect only this APK's staged ABI
// (including its splits), not the system Qt libraries or the launcher.
fn qt_android_guest(info: &ApkInfo, app_lib: &Path) -> bool {
    if [info.application_class.as_deref(), info.main_activity_name()]
        .into_iter()
        .flatten()
        .any(|class| {
            class.starts_with("org.qtproject.qt.android.")
                || class.starts_with("org.qtproject.qt5.android.")
        })
    {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(app_lib) else { return false };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(stem) = name.strip_suffix(".so") else {
            continue;
        };
        let base = stem.split('_').next().unwrap_or_default();
        if base == "libqtforandroid"
            || stem == "libplugins_platforms_qtforandroid"
            || stem.starts_with("libplugins_platforms_qtforandroid_")
        {
            return true;
        }
        // Some builds link the platform plugin statically. Require Core
        // and Gui from the same Qt major and ABI, not a lone SDK dependency.
        if matches!(base, "libQt5Core" | "libQt6Core")
            && app_lib.join(name.replacen("Core", "Gui", 1)).is_file()
        {
            return true;
        }
    }
    false
}

/// Use JIT for every APK by default, with or without precompiled DEX. Apply
/// this after the prefix environment: ART and the shim must agree on whether
/// to install nterp recovery and the ARM32 anonymous code-cache fallback.
fn configure_art_execution(
    cmd: &mut std::process::Command,
    precompiled: usize,
    jit_setting: Option<&str>,
    extra: Option<&str>,
    preferences: &Settings,
) {
    const JIT: &str = "PENGUDROID_ART_JIT";
    if let Some(heap) = preferences.heap_mb {
        cmd.arg("--xmx").arg(format!("{heap}m"));
    }
    let jit_setting = match preferences.execution {
        Execution::Auto => jit_setting,
        Execution::Jit => Some("1"),
        Execution::Xint => Some("0"),
    };
    let disable_aot = preferences.disable_aot || preferences.execution == Execution::Xint;
    if disable_aot {
        cmd.arg("--disable-app-aot");
    }
    let jit = jit_setting.is_none_or(|value| {
        let value = value.trim();
        value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
    });
    let explicit_xint = preferences.execution == Execution::Auto
        && extra.is_some_and(|s| s.split_whitespace().any(|arg| arg == "-Xint"));
    let auto_aot = !disable_aot && precompiled > 0 && jit_setting.is_none();
    if jit && !explicit_xint {
        cmd.env(JIT, "1");
        eprintln!("pengudroid launch: ART JIT requested ({precompiled} precompiled odex files)");
    } else {
        // Some shim hooks check presence, not the value of the variable.
        cmd.env_remove(JIT);
        if !explicit_xint {
            cmd.arg("--vm-option").arg("-Xint");
        }
    }
    // AOT covers app DEX, not hot framework methods. Leave a CPU for
    // foreground work when asking ART to compile those methods earlier.
    let options = extra.or_else(|| {
        let hosted = cfg!(any(target_arch = "arm", target_arch = "aarch64"))
            && std::env::var_os("PENGUDROID_QT_HOST").is_some();
        default_jit_options(hosted, auto_aot, || {
            std::thread::available_parallelism().map_or(1, usize::from)
        })
    });
    let thresholds = preferences.jit_warmup.zip(preferences.jit_threshold);
    for option in options.unwrap_or_default().split_whitespace() {
        // Preserve unrelated diagnostic options from pengudroid.env.
        if (preferences.heap_mb.is_some() && option.starts_with("-Xmx"))
            || (preferences.execution != Execution::Auto
                && (option == "-Xint" || option.starts_with("-Xusejit:")))
            || (thresholds.is_some()
                && (option.starts_with("-Xjitwarmupthreshold:") || option.starts_with("-Xjitthreshold:")))
        {
            continue;
        }
        cmd.arg("--vm-option").arg(option);
    }
    if let Some((warmup, threshold)) = thresholds.filter(|_| jit && !explicit_xint) {
        cmd.arg("--vm-option").arg(format!("-Xjitwarmupthreshold:{warmup}"));
        cmd.arg("--vm-option").arg(format!("-Xjitthreshold:{threshold}"));
    }
}

fn default_jit_options(hosted: bool, auto_aot: bool, cpus: impl FnOnce() -> usize) -> Option<&'static str> {
    (hosted && auto_aot && cpus() >= 2).then_some("-Xjitwarmupthreshold:512 -Xjitthreshold:4096")
}

fn apply_qt_gralloc_env(
    cmd: &mut std::process::Command,
    player: ArmPlayer,
    overridden: impl Fn(&str) -> bool,
) {
    // Don't change custom presentation profiles. The graphics shim verifies
    // the actual transport, fence support, buffer count and in-flight depth.
    if ![
        "PENGUDROID_GRALLOC",
        "PENGUDROID_GRALLOC_SHM",
        "PENGUDROID_GRALLOC_RING",
        "PENGUDROID_ASYNC_DEPTH",
        "PENGUDROID_GRALLOC_ASYNC",
        "PENGUDROID_GRALLOC_WLEGL",
        "PENGUDROID_WLEGL_BUFFER",
    ].into_iter().any(&overridden) {
        cmd.env("PENGUDROID_GRALLOC_RING", "1");
    }
    // Gralloc and Qt validate allocation and EGLImage import at use time.
    // Only the source-built ARM32 store supplies compatible decoder blocks.
    if !overridden("PENGUDROID_VIDEO_ZERO_COPY") {
        let mode = if player == ArmPlayer::Disabled { "window" } else { "1" };
        cmd.env("PENGUDROID_VIDEO_ZERO_COPY", mode);
    }
}

fn apply_packaged_webview_env(
    cmd: &mut std::process::Command,
    hybris: bool,
    overridden: impl Fn(&str) -> bool,
) {
    // Let the first provider request prepare and verify the APK. The hosted
    // renderer still needs ART's looper; it cannot start an isolated service.
    for key in [
        "PENGUDROID_WEBVIEW",
        "PENGUDROID_WEBVIEW_LAZY",
        "PENGUDROID_WEBVIEW_SINGLE_PROCESS",
        "PENGUDROID_FRAMEWORK_LOOPER",
    ] {
        if !overridden(key) {
            cmd.env(key, "1");
        }
    }
    // Hybris loses Chromium's EGLImage tiles. Use software just for WebView.
    if hybris && !overridden("PENGUDROID_WEBVIEW_SOFTWARE") {
        cmd.env("PENGUDROID_WEBVIEW_SOFTWARE", "1");
    }
}

fn apply_aurora_package_env(
    cmd: &mut std::process::Command,
    info: &ApkInfo,
    configured_env: &[(String, String)],
) {
    let package = info.package.as_str();
    if !cfg!(any(target_arch = "aarch64", target_arch = "arm")) {
        return;
    }
    let Some(lib) = aurora_package_data_dir().map(|data| data.join("lib")) else {
        return;
    };
    if !lib.join("libart.so").is_file() {
        return;
    }
    let overridden = |name: &str| {
        std::env::var_os(name).is_some() || configured_env.iter().any(|(key, _)| key == name)
    };
    let flagged = |name: &str| -> bool {
        std::env::var(name)
            .ok()
            .or_else(|| {
                configured_env
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
            })
            .is_some_and(|value| {
                let value = value.trim();
                value == "1"
                    || value.eq_ignore_ascii_case("true")
                    || value.eq_ignore_ascii_case("yes")
            })
    };
    cmd.env("PENGUDROID_ART_LIBS", &lib);
    let app_lib = lib.join(package);
    if qt_android_guest(info, &app_lib) {
        // Bionic's native locale has a dot decimal separator. With glibc's
        // ru_RU locale, 2GIS rejects its own JSON numbers (e.g. 2.5).
        // Retain the host's UI language for Android before changing libc's locale.
        cmd.env(
            crate::locale::ANDROID_LOCALE_PROPERTY_ENV,
            crate::locale::guest_language_tag(),
        );
        cmd.env("LC_ALL", "C.UTF-8");
        cmd.env("QT_QPA_PLATFORM", "android");
        // Qt APKs can ship only compiled QML units, without sources.
        if !overridden("QML_FORCE_DISK_CACHE") && !overridden("QML_DISABLE_DISK_CACHE") {
            cmd.env("QML_FORCE_DISK_CACHE", "1");
        }
        // Qt consumes real Android objects for AConfiguration and renders
        // into a SurfaceView, not the Java splash screen's ViewRoot.
        if !overridden("PENGUDROID_FRAMEWORK_NATIVE_OBJECTS") {
            cmd.env("PENGUDROID_FRAMEWORK_NATIVE_OBJECTS", "1");
        }
        // Use the logical EGL binding for Qt and support its embedded
        // SurfaceTextures. Do not expose a working current context to a
        // 2GIS still bundled with Bionic's non-forwarded GLES trampolines:
        // the engine then calls their glGetString through an invalid table.
        let marker: &[u8] = if cfg!(target_arch = "arm") {
            b"PENGUDROID_ARMV7_GLES_FORWARDER_1\0"
        } else {
            b"PENGUDROID_AARCH64_GLES_FORWARDER_1\0"
        };
        if !overridden("PENGUDROID_VIDEO_TEXTURES")
            && std::fs::read(lib.join("libGLESv2.so"))
                .is_ok_and(|bytes| bytes.windows(marker.len()).any(|part| part == marker))
        {
            cmd.env("PENGUDROID_VIDEO_TEXTURES", "1");
        }
    }
    if !overridden("PENGUDROID_ANDROID_LAYERS") {
        // Dialogs and popup menus are real ViewRoots with their own Surface.
        // Resolve their type and present them as ARGB subsurfaces instead of
        // replacing the Activity's main surface with an opaque full-screen
        // popup (black background behind Calls -> menu). Explicit 0 retains
        // the old single-surface behavior for comparison.
        cmd.env("PENGUDROID_ANDROID_LAYERS", "1");
    }
    let hybris = aurora_hybris_host();
    if hybris {
        // The daemon already inherited the surplus from this process; merge an
        // application-configured value so an explicit GLIBC_TUNABLES is
        // extended, never replaced or lost.
        if let Some(merged) = std::env::var("GLIBC_TUNABLES")
            .ok()
            .or_else(|| {
                configured_env
                    .iter()
                    .find(|(key, _)| key == "GLIBC_TUNABLES")
                    .map(|(_, value)| value.clone())
            })
            .as_deref()
            .and_then(add_static_tls_surplus)
        {
            cmd.env("GLIBC_TUNABLES", merged);
        }
        if !overridden("PENGUDROID_VSYNC_ON_PRESENT") {
            // Hosted IDisplayEventConnection.requestNextVsync is now a real
            // one-shot scheduler operation. Do not also emit a second pulse
            // from every present. Setting 1 retains the old recovery/
            // compatibility behavior as an explicit override.
            cmd.env("PENGUDROID_VSYNC_ON_PRESENT", "0");
        }
        if !overridden("PENGUDROID_CLEAR_FOCUS_ON_OUTSIDE") {
            // Keep MAX's phone/country editors focused when tapping elsewhere;
            // its nested login/BottomSheet flow relies on that focus. Other
            // Hybris apps retain the compatibility outside-tap hide.
            let enabled = if package == "ru.oneme.app" { "0" } else { "1" };
            cmd.env("PENGUDROID_CLEAR_FOCUS_ON_OUTSIDE", enabled);
        }
        if let Some(paths) = aurora_hybris_pthread_search_path(std::env::consts::ARCH, &lib) {
            // Route Hybris pthread relocations to base glibc. The Android
            // shim defaults to private guest keys when this preload is on.
            if !overridden("PENGUDROID_HYBRIS_BIONIC_PRELOAD") {
                cmd.env("PENGUDROID_HYBRIS_BIONIC_PRELOAD", "1");
            }
            if !overridden("HYBRIS_LD_LIBRARY_PATH") {
                println!("pengudroid launch: HYBRIS_LD_LIBRARY_PATH={paths}");
                cmd.env("HYBRIS_LD_LIBRARY_PATH", paths);
            }
        }
    }
    let qt_host = std::env::var_os("PENGUDROID_QT_HOST").is_some();
    // The daemon checks the actual decoder and opens it for the stream's
    // dimensions. A missing plugin or first-submit failure keeps libavc.
    let player = if cfg!(target_arch = "arm") && qt_host {
        arm_player(
            &lib,
            Path::new("/usr/lib/libstreamcamera-compat.so.0").is_file()
                && Path::new("/usr/lib/libstreamcamera.so.0").is_file(),
            |key| overridden(key).then(|| flagged(key)),
        )
    } else {
        ArmPlayer::Disabled
    };
    let streamcamera = player == ArmPlayer::StreamCamera;
    if player != ArmPlayer::Disabled {
        for key in ["PENGUDROID_CODEC2_ARM32", "PENGUDROID_CODEC2_AAC", "PENGUDROID_VIDEO_TEXTURES"] {
            if !overridden(key) {
                cmd.env(key, "1");
            }
        }
        if streamcamera && !overridden("PENGUDROID_STREAMCAMERA") {
            cmd.env("PENGUDROID_STREAMCAMERA", "1");
        }
        println!("pengudroid launch: ARMv7 {player:?} AVC + Codec2 AAC");
    }
    let force_shm = overridden("PENGUDROID_FORCE_SHM") && !overridden("PENGUDROID_FORCE_DMABUF");
    if hybris && !force_shm && !overridden("PENGUDROID_FORCE_DMABUF") {
        // This Lipstick exposes neither linux-dmabuf nor wl_drm. Native gralloc
        // with an fd-backed wl_shm pool avoids the costly glReadPixels path.
        if !overridden("PENGUDROID_GRALLOC") {
            cmd.env("PENGUDROID_GRALLOC", "1");
        }
        if !overridden("PENGUDROID_GRALLOC_SHM") {
            cmd.env("PENGUDROID_GRALLOC_SHM", "1");
        }
        if qt_host && (!overridden("PENGUDROID_GRALLOC") || flagged("PENGUDROID_GRALLOC")) {
            apply_qt_gralloc_env(cmd, player, overridden);
        }
        // The daemon's WLEGL path imports guest gralloc buffers as EGLImages
        // and presents through its own EGLSurface/eglSwapBuffers. Use it by
        // default on Hybris; PENGUDROID_GRALLOC_WLEGL=0 disables the native
        // transport (wl_shm is deprecated and no longer a fallback).
        if cfg!(any(target_arch = "aarch64", target_arch = "arm"))
            && !overridden("PENGUDROID_GRALLOC_WLEGL")
        {
            // Complete on AArch64 since e660dda. ARM32 uses the manual
            // android_wlegl client-buffer transport; on AArch64 the verified
            // default is the daemon's EGLSurface/eglSwapBuffers presenter.
            // PENGUDROID_WLEGL_CLIENT=1 selects the manual transport for
            // diagnostics; PENGUDROID_WLEGL_EGL=1 explicitly overrides it.
            cmd.env("PENGUDROID_GRALLOC_WLEGL", "1");
            // Qt samples the gralloc texture and corrects its orientation
            // itself. Only a direct compositor buffer needs the guest flip.
            let manual = std::env::var_os("PENGUDROID_QT_HOST").is_none()
                && (cfg!(target_arch = "arm")
                    || (flagged("PENGUDROID_WLEGL_CLIENT") && !flagged("PENGUDROID_WLEGL_EGL")));
            if !manual {
                if !overridden("PENGUDROID_WLEGL_BUFFER") {
                    cmd.env("PENGUDROID_WLEGL_BUFFER", "0");
                }
            } else if !overridden("PENGUDROID_WLEGL_BUFFER") {
                // The daemon attaches the buffer to Lipstick directly; the
                // guest has to deliver it upright (GPU Y-flip).
                cmd.env("PENGUDROID_WLEGL_BUFFER", "1");
            }
        }
        // The compositor frame clock is likewise opt-in
        // (PENGUDROID_VSYNC_COMPOSITOR=1); the existing hosted
        // requestNextVsync path remains the default.
    } else if !overridden("PENGUDROID_FORCE_SHM")
        && !overridden("PENGUDROID_FORCE_DMABUF")
        && !(std::env::var_os("PENGUDROID_QT_HOST").is_some()
            && Path::new("/dev/dma_heap/system").exists())
    {
        // Native Qt hosts with Linux DMA heaps can use EGL import even if
        // the driver lacks MESA export. Other hosts retain the SHM default.
        cmd.env("PENGUDROID_FORCE_SHM", "1");
    }
    if std::env::var_os("PENGUDROID_SUPPRESS_DESTRUCTORS").is_none() {
        cmd.env("PENGUDROID_SUPPRESS_DESTRUCTORS", "1");
    }
    if !overridden("PENGUDROID_NO_CODEC2_SERVICE")
        && !(cfg!(target_arch = "aarch64") && qt_host
            && (flagged("PENGUDROID_STREAMCAMERA") || flagged("PENGUDROID_CODEC2_AVC")))
    {
        cmd.env("PENGUDROID_NO_CODEC2_SERVICE", if player == ArmPlayer::Disabled { "1" } else { "0" });
    }
    let read_inset = !overridden("PENGUDROID_STATUSBAR_HEIGHT");
    let read_theme = qt_host && !overridden(NIGHT_MODE_ENV);
    // Native Mali tablets use Silica too, even without the Hybris loader.
    let read_density = (hybris || std::env::var_os("PENGUDROID_QT_TABLET_SIZE").is_some())
        && !overridden("PENGUDROID_DENSITY_DPI");
    if read_inset || read_theme || read_density {
        let values = read_aurora_settings(std::ptr::null_mut(), read_inset, read_theme);
        let initial = values.unwrap_or_default();
        if read_density {
            if let Some((ratio, dpi)) = aurora_theme_density_dpi(initial.pixel_ratio) {
                cmd.env("PENGUDROID_DENSITY_DPI", dpi.to_string());
                println!(
                    "pengudroid launch: theme_pixel_ratio={ratio} -> Android densityDpi={dpi} (x1.5)"
                );
            }
        }
        if read_inset {
            cmd.env("PENGUDROID_STATUSBAR_HEIGHT", initial.top_inset.unwrap_or(0).to_string());
            cmd.env("PENGUDROID_CUTOUT_HEIGHT", initial.cutout_inset.unwrap_or(0).to_string());
        }
        if let Some(mode) = initial.night {
            cmd.env(NIGHT_MODE_ENV, mode.as_str());
            println!("pengudroid launch: initial dconf theme={}", mode.as_str());
        }
        let inset_disabled = std::env::var_os("PENGUDROID_DCONF_STATUSBAR_WATCH").as_deref()
            == Some(std::ffi::OsStr::new("0"))
            || configured_env
                .iter()
                .any(|(key, value)| key == "PENGUDROID_DCONF_STATUSBAR_WATCH" && value == "0");
        let watch_inset = read_inset && !inset_disabled;
        if values.is_some() && (watch_inset || read_theme) {
            let mut fds = [0; 2];
            if unsafe { libc::pipe(fds.as_mut_ptr()) } == 0 {
                cmd.env(WATCH_FD_ENV, fds[0].to_string());
                spawn_aurora_dconf_settings_listener(DconfWatch {
                    fd: fds[1],
                    inset: watch_inset,
                    theme: read_theme,
                    last: initial,
                });
            } else {
                eprintln!(
                    "pengudroid launch: cannot create dconf settings pipe: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
    }
    if app_lib.is_dir() {
        cmd.env("PENGUDROID_NATIVE_LIB_DIR", &app_lib);
        cmd.env("PENGUDROID_NATIVE_LIB_DIRS", &app_lib);
    }
    if qt_host && !overridden("PENGUDROID_GLESHIM") {
        let egl = lib.join("libEGL.so");
        if egl.is_file() {
            // Preload the same object an Android client opens by its EGL name.
            cmd.env("PENGUDROID_GLESHIM", egl);
        }
    }
    if qt_host
        && aurora_webview_provider_dir(&app_lib).is_some()
        && lib.parent().is_some_and(|share| {
            share
                .join("runtime")
                .join(crate::runtime::RUNTIME_DIR)
                .join("system/product/app/webview/webview.apk")
                .is_file()
        })
    {
        apply_packaged_webview_env(cmd, hybris, overridden);
    }
}

fn configure_aurora_user_dirs() {
    let Some(package_data) = aurora_package_data_dir() else {
        return;
    };
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let Some((data, cache)) = aurora_user_dirs() else {
        return;
    };
    // Environment mutation is process-global. This happens on the launcher
    // thread before any runtime, daemon or render thread has been created.
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &data);
        std::env::set_var("XDG_CACHE_HOME", &cache);
    }
    let packaged = package_data
        .join("runtime")
        .join(crate::runtime::RUNTIME_DIR);
    let runtime = home.join(format!(
        "Documents/PenguDroid/runtime/{}",
        crate::runtime::RUNTIME_DIR
    ));
    let private_runtime = cache.join(format!(
        "pengudroid/runtime/{}",
        crate::runtime::RUNTIME_DIR
    ));
    // New RPMs contain the framework directly. Prefer that read-only tree and
    // never unpack it at launch; legacy extracted trees remain usable overrides
    // for existing installations and development packages.
    for candidate in [packaged, runtime, private_runtime] {
        if candidate.join("system/framework/framework.jar").is_file() {
            eprintln!("pengudroid launch: Android runtime {}", candidate.display());
            unsafe { std::env::set_var("PENGUDROID_ART_SYSROOT", candidate) };
            break;
        }
    }
}

fn aurora_cache_dir() -> Option<PathBuf> {
    aurora_package_data_dir()?;
    // The application home cache is whitelisted in every Firejail instance
    // and needs no privileged /srv/shared provisioning.
    aurora_user_dirs().map(|(_, cache)| cache.join("cache"))
}

/// Capture both the launcher and its child in a persistent per-user log. A
/// bare filename is placed in the usual cache directory, which is especially
/// useful for desktop sandbox launches where stdout is not visible.
fn enable_launch_log(path: &str) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let path = expand_user_path(path.to_string());
    let path = if path.contains('/') {
        PathBuf::from(path)
    } else {
        let home = std::env::var_os("HOME").unwrap_or_default();
        if let Some(cache) = aurora_cache_dir() {
            cache.join(path)
        } else {
            PathBuf::from(home).join(".cache/pengudroid").join(path)
        }
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    unsafe { std::env::set_var("PENGUDROID_DAEMON_KEEP_LOG", "1") };
    for fd in [1, 2] {
        if unsafe { libc::dup2(file.as_raw_fd(), fd) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Expand a literal `$HOME/` or `~/` supplied by a desktop Exec entry. Desktop
/// launchers do not run a shell, so the launcher itself performs this mapping.
fn expand_user_path(path: String) -> String {
    let suffix = path
        .strip_prefix("$HOME/")
        .or_else(|| path.strip_prefix("~/"));
    let Some(suffix) = suffix else { return path };
    let Some(home) = std::env::var_os("HOME") else {
        return path;
    };
    PathBuf::from(home).join(suffix).display().to_string()
}

/// Resolve a bare APK filename from the package's own apps directory. This
/// keeps desktop entries relocatable: `launch MaxNext.apk` needs neither a
/// hardcoded home directory nor shell expansion. Explicit paths still win.
fn resolve_package_apk_path(path: String) -> String {
    if path.contains('/') || PathBuf::from(&path).is_file() {
        return path;
    }
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("PENGUDROID_APK_DIR") {
        dirs.push(PathBuf::from(dir));
    }
    if let Some(data) = aurora_package_data_dir() {
        dirs.push(data.join("apps"));
    }
    if let Some(package) = aurora_package_name() {
        dirs.push(PathBuf::from("/usr/share").join(package).join("apps"));
    }
    for dir in dirs {
        let candidate = dir.join(&path);
        if candidate.is_file() {
            return candidate.display().to_string();
        }
    }
    path
}

/// The dedicated Qt daemon starts before QML. Use that time to refresh an
/// existing ART cache receipt after an RPM update. Do this before listening:
/// the launcher won't race the check or contend for its own package lock.
/// Never build a missing cache or block daemon readiness on a large bundle.
pub(crate) fn prepare_qt_dex_receipt() {
    const KEY: &str = "PENGUDROID_QT_PREPARE_APK";
    let Some(apk) = std::env::var_os(KEY) else { return };
    // SAFETY: __daemon entry, before starting the server or any worker.
    unsafe { std::env::remove_var(KEY) };
    if std::env::var("PENGUDROID_QT_HOST").as_deref() != Ok("1") {
        return;
    }
    let started = std::time::Instant::now();
    let check = || -> Option<bool> {
        let apps = aurora_package_data_dir()?.join("apps").canonicalize().ok()?;
        let base = Path::new(&apk).canonicalize().ok()?;
        if base.parent()? != apps || base.extension()? != "apk" {
            return None;
        }
        let mut paths = vec![base.to_str()?.to_owned()];
        paths.extend(packaged_split_paths(&base).ok()?);
        let mut remaining = 64 * 1024 * 1024u64;
        for path in &paths {
            let metadata = std::fs::symlink_metadata(path).ok()?;
            if !metadata.is_file() || !Path::new(path).canonicalize().ok()?.starts_with(&apps) {
                return None;
            }
            remaining = remaining.checked_sub(metadata.len())?;
        }
        let package = crate::apk::read_apk(&paths[0]).ok()?.package;
        if !storage::valid_package(&package) {
            return None;
        }
        let root = aurora_user_dirs()?.0.join("pengudroid/prefixes").join(&package)
            .join("code_cache/pengudroid-dex-v2");
        if !root.is_dir() {
            return None;
        }
        let _lock = acquire_launch_lock(&package).ok()??;
        Some(crate::apk::existing_dex_cache(&paths, &root).ok()?.is_some())
    };
    println!("startup daemon: ART cache ready={} took {} ms",
        check().unwrap_or(false), started.elapsed().as_millis());
}

/// Read the RPM's numbered split APKs beside its main `apps/<name>.apk`.
/// The same layout can also be used from an unpacked directory for testing.
fn packaged_split_paths(base: &Path) -> Result<Vec<String>, String> {
    if base.extension().and_then(|s| s.to_str()) != Some("apk") {
        return Ok(Vec::new());
    }
    let dir = base.with_extension("splits");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot list {}: {e}", dir.display())),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
        let name = entry.file_name();
        let bytes = name.as_encoded_bytes();
        if bytes.len() == 7 && bytes.ends_with(b".apk") && bytes[..3].iter().all(u8::is_ascii_digit) {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                return Err(format!("not a regular split APK: {}", path.display()));
            }
            paths.push(path.into_os_string().into_string().map_err(|_| "non-UTF-8 split APK path")?);
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

/// Highest SIMD ISA tier supported by the host CPU at runtime.
fn host_simd_tier() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
            && std::arch::is_x86_feature_detected!("bmi2")
        {
            return "x86_64 (AVX2+FMA+BMI2)";
        }
        if std::arch::is_x86_feature_detected!("sse4.2")
            && std::arch::is_x86_feature_detected!("popcnt")
        {
            return "x86_64 (SSE4.2+POPCNT)";
        }
        "x86_64 (baseline SSE2)"
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        std::env::consts::ARCH
    }
}

/// Which ABI split to keep for the chosen backend: the host ABI for a native
/// run, and for ART the architecture the translator can handle best (arm64
/// before armv7, because 32-bit translation needs a 32-bit host process).
fn bundle_abi(b: &crate::bundle::Bundle, backend: Backend) -> Option<String> {
    if b.abis.is_empty() {
        return None;
    }
    match backend {
        Backend::Native => {
            let host = crate::nativelib::host_abi();
            if b.abis.iter().any(|a| a == host) {
                Some(host.to_string())
            } else {
                Some(b.abis[0].clone())
            }
        }
        Backend::Art => {
            // Prefer the host ABI when the bundle has it. An ARM-only bundle has
            // no x86_64 split, so pick the architecture the native bridge can
            // translate: arm64-v8a before armeabi-v7a. Falling back to
            // `abis.first()` made the choice depend on split order, which for a
            // Play bundle is not a contract.
            let host = crate::nativelib::host_abi();
            if b.abis.iter().any(|a| a == host) {
                Some(host.to_string())
            } else if b.abis.iter().any(|a| a == "arm64-v8a") {
                Some("arm64-v8a".to_string())
            } else if b.abis.iter().any(|a| a == "armeabi-v7a") {
                Some("armeabi-v7a".to_string())
            } else {
                b.abis.first().cloned()
            }
        }
    }
}

/// True when the payload ships `arm64-v8a` native libraries and no `x86_64` ones.
fn is_arm64_only_payload(bundle_abi: Option<&str>, app_path: &str, split_paths: &[String]) -> bool {
    if let Some(abi) = bundle_abi {
        return abi == "arm64-v8a";
    }
    let mut has_arm64 = false;
    let mut has_x86_64 = false;
    for path in std::iter::once(app_path).chain(split_paths.iter().map(String::as_str)) {
        if let Ok(entries) = apk::apk_entries(path) {
            has_arm64 |= entries
                .iter()
                .any(|e| e.starts_with("lib/arm64-v8a/") && e.ends_with(".so"));
            has_x86_64 |= entries
                .iter()
                .any(|e| e.starts_with("lib/x86_64/") && e.ends_with(".so"));
        }
    }
    has_arm64 && !has_x86_64
}

/// Find the companion `guest-arm64` sysroot tree next to an installed bridge directory.
fn guest_root_for_bridge(bridge_dir: &Path) -> Option<PathBuf> {
    for anc in bridge_dir.ancestors().take(5) {
        for rel in ["share/pengudroid/guest-arm64", "guest-arm64"] {
            let candidate = anc.join(rel);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Discover an installed ARM64 native-bridge directory (`libberberis_arm64.so`)
/// next to the running binary or inside the cached AppImage tree.
fn find_arm64_bridge_dir() -> Option<(PathBuf, Option<PathBuf>)> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("../lib/pengudroid/bridge"));
            candidates.push(dir.join("bridge"));
        }
    }
    if let Some(cache) = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
    {
        if let Ok(entries) = std::fs::read_dir(cache.join("pengudroid/appimage")) {
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path().join("usr/lib/pengudroid/bridge"))
                .collect();
            dirs.sort();
            candidates.extend(dirs);
        }
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
    {
        candidates.push(data.join("pengudroid/bridge"));
    }
    candidates.push(PathBuf::from("/usr/lib/pengudroid/bridge"));

    for dir in candidates {
        if dir.join("libberberis_arm64.so").is_file() {
            let canon = std::fs::canonicalize(&dir).unwrap_or(dir);
            let guest = guest_root_for_bridge(&canon);
            return Some((canon, guest));
        }
    }
    None
}

fn apply_art_guest_env(
    cmd: &mut std::process::Command,
    env: &[(String, String)],
    qt_host: bool,
) {
    if qt_host {
        // The Aurora launcher uses Wayland; Qt in the APK must pick its
        // Android platform plugin instead. A per-APK override still wins.
        if !cmd.get_envs().any(|(key, _)| key == "QT_QPA_PLATFORM") {
            cmd.env_remove("QT_QPA_PLATFORM");
        }
    }
    apply_env(cmd, env);
}

#[test]
fn art_guest_clears_the_qt_hosts_platform_unless_explicitly_configured() {
    const QPA: &str = "QT_QPA_PLATFORM";
    let mut cmd = std::process::Command::new("guest");
    apply_art_guest_env(&mut cmd, &[], false);
    assert!(cmd.get_envs().next().is_none());

    let key = std::ffi::OsStr::new(QPA);
    apply_art_guest_env(&mut cmd, &[], true);
    assert_eq!(cmd.get_envs().next(), Some((key, None)));

    cmd.env(QPA, "android");
    apply_art_guest_env(&mut cmd, &[], true);
    assert_eq!(cmd.get_envs().next(), Some((key, Some("android".as_ref()))));

    apply_art_guest_env(&mut cmd, &[(QPA.into(), "custom".into())], true);
    assert_eq!(cmd.get_envs().next(), Some((key, Some("custom".as_ref()))));
}

// Match Command's inherited environment and last-write-wins overrides.
fn prefix_flag(env: &[(String, String)], key: &str) -> bool {
    env.iter().rev().find(|(k, _)| k == key).map_or_else(
        || std::env::var(key).as_deref() == Ok("1"),
        |(_, value)| value == "1",
    )
}

fn apply_env(cmd: &mut std::process::Command, env: &[(String, String)]) {
    for (k, v) in env {
        cmd.env(k, v);
    }
}

/// Materialise the APK's `assets/` and return the directory to run the app in.
///
/// Android apps read assets through `AssetManager`, which this project serves
/// straight out of the APK, so extracting them should be unnecessary. Roblox
/// does not: it opens `content/guac/defaultConfigs/GuacDefaultPolicy-GlobalDist.json`
/// with a **relative path**, i.e. against the process working directory. When that
/// open fails its configuration map stays empty, and the next lookup returns
/// null and `libroblox.so + 0x224e4af` dereferences it — the crash that blocked
/// this app for two sessions. Running from the asset root fixes it.
///
/// The directory is created once under the prefix; a marker file records that the
/// extraction finished, so a later launch does not repeat a ~60 MB unpack.
fn asset_root(apk: &str, prefix: &Path, splits: &[String]) -> Option<PathBuf> {
    let root = prefix.join("assets");
    let marker = root.join(".extracted");
    if !marker.exists() {
        // `assets/` is only in the base APK; a split never carries it.
        let Ok(bytes) = crate::apk::extract_prefix(apk, "assets/", &root) else {
            return None;
        };
        if bytes == 0 {
            return None;
        }
        let _ = std::fs::write(&marker, bytes.to_string());
        println!("  assets  : {bytes} byte(s) -> {}", root.display());
    }
    let _ = splits;
    Some(root)
}

#[derive(Clone)]
struct LaunchStageTiming {
    name: String,
    started_ms: u128,
}

struct LaunchTimingState {
    /// CLOCK_MONONOTONIC is shared by the launcher and both runtime helpers.
    origin_ms: u128,
    stages: Vec<LaunchStageTiming>,
    completed: bool,
}

fn launch_monotonic_ms() -> u128 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` points to writable memory and CLOCK_MONOTONIC is always
    // available on the supported Linux/Aurora hosts.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u128 * 1000 + ts.tv_nsec as u128 / 1_000_000
}

fn launch_timing_state() -> &'static std::sync::Mutex<LaunchTimingState> {
    static STATE: std::sync::OnceLock<std::sync::Mutex<LaunchTimingState>> =
        std::sync::OnceLock::new();
    STATE.get_or_init(|| {
        let origin_ms = std::env::var("PENGUDROID_LAUNCH_STARTED_MS")
            .ok()
            .and_then(|value| value.parse::<u128>().ok())
            .unwrap_or_else(launch_monotonic_ms);
        // The launcher, art-test and __art are separate processes. Pass their
        // linear history through the child environment so every duration uses
        // one origin and no stage is lost at a process boundary.
        let stages = std::env::var("PENGUDROID_LAUNCH_HISTORY")
            .ok()
            .map(|history| {
                history
                    .split(';')
                    .filter_map(|entry| entry.split_once(':'))
                    .filter_map(|(started, name)| {
                        Some(LaunchStageTiming {
                            started_ms: started.parse::<u128>().ok()?,
                            name: name.to_string(),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        std::sync::Mutex::new(LaunchTimingState {
            origin_ms,
            stages,
            completed: false,
        })
    })
}

/// Pass the common monotonic origin and all preceding stages to a runtime
/// helper immediately before spawning it.
pub fn inherit_launch_timings(cmd: &mut std::process::Command) {
    let state = launch_timing_state()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let history = state
        .stages
        .iter()
        .map(|stage| format!("{}:{}", stage.started_ms, stage.name))
        .collect::<Vec<_>>()
        .join(";");
    cmd.env("PENGUDROID_LAUNCH_STARTED_MS", state.origin_ms.to_string())
        .env("PENGUDROID_LAUNCH_HISTORY", history);
}

fn record_launch_stage(stage: &str) {
    let (previous, elapsed) = {
        let mut state = launch_timing_state()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let elapsed = launch_monotonic_ms().saturating_sub(state.origin_ms);
        let previous = state.stages.last().cloned();
        state.stages.push(LaunchStageTiming {
            name: stage.to_string(),
            started_ms: elapsed,
        });
        (previous, elapsed)
    };
    if let Some(previous) = previous {
        println!(
            "pengudroid launch timing: {} took {} ms",
            previous.name,
            elapsed.saturating_sub(previous.started_ms)
        );
    }
    println!("pengudroid launch stage: {stage} (at {elapsed} ms)");
}

pub(crate) fn parallel_startup() -> bool {
    std::env::var_os("PENGUDROID_QT_HOST").is_some()
        && std::env::var_os("PENGUDROID_PARALLEL_STARTUP").is_none_or(|v| v != "0")
        && std::thread::available_parallelism().is_ok_and(|cpus| cpus.get() > 1)
}

/// One bounded piece of startup work. Always join on early return, including
/// setup failures before exec. A failed spawn or panic selects the serial path;
/// a normal Err from the work itself must be propagated by the caller.
pub(crate) struct StartupJob<T>(Option<std::thread::JoinHandle<T>>);

impl<T: Send + 'static> StartupJob<T> {
    pub(crate) fn start(name: &'static str, work: impl FnOnce() -> T + Send + 'static) -> Option<Self> {
        let task = std::thread::Builder::new().name(name.into()).spawn(move || {
            // Record the duration without overwriting the main progress step.
            let _span = LaunchSpan { name, started_ms: launch_monotonic_ms() };
            work()
        }).ok()?;
        Some(Self(Some(task)))
    }

    pub(crate) fn wait(mut self, name: &'static str) -> Option<T> {
        let _span = LaunchSpan { name, started_ms: launch_monotonic_ms() };
        self.0.take()?.join().ok()
    }
}

impl<T> Drop for StartupJob<T> {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            let _ = task.join();
        }
    }
}

/// Timed substage within the existing numbered progress stages. Unlike a
/// progress update, this never changes the splash or opens a broker connection.
pub struct LaunchSpan {
    name: &'static str,
    started_ms: u128,
}

fn report_startup_detail(detail: &str) {
    if std::env::var_os("PENGUDROID_QT_HOST").is_some() {
        println!("pengudroid startup step: {detail}");
    }
}

pub fn launch_span(name: &'static str) -> LaunchSpan {
    report_startup_detail(name);
    LaunchSpan { name, started_ms: launch_monotonic_ms() }
}

/// Like `launch_span`, but do not instrument later popup/root creation.
pub fn startup_span(name: &'static str) -> Option<LaunchSpan> {
    let state = launch_timing_state().lock().unwrap_or_else(|e| e.into_inner());
    (!state.stages.is_empty() && !state.completed).then(|| launch_span(name))
}

impl Drop for LaunchSpan {
    fn drop(&mut self) {
        let state = launch_timing_state().lock().unwrap_or_else(|e| e.into_inner());
        if state.stages.is_empty() {
            return;
        }
        let now = launch_monotonic_ms();
        println!("pengudroid startup detail: {} took {} ms (at {} ms, mono_ms={})",
            self.name, now.saturating_sub(self.started_ms), now.saturating_sub(state.origin_ms), now);
    }
}

/// Print the final per-stage timing table when the initial Activity has been
/// created, started, resumed and made visible. This is not a buffer swap.
pub fn report_launch_complete() {
    let (stages, elapsed) = {
        let mut state = launch_timing_state()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.completed || state.stages.is_empty() {
            return;
        }
        state.completed = true;
        (
            state.stages.clone(),
            launch_monotonic_ms().saturating_sub(state.origin_ms),
        )
    };
    println!("pengudroid launch timing report:");
    println!("  {:<48} {:>12}", "STAGE", "DURATION");
    for (index, stage) in stages.iter().enumerate() {
        let end = stages
            .get(index + 1)
            .map(|next| next.started_ms)
            .unwrap_or(elapsed);
        println!(
            "  {:<48} {:>8} ms",
            stage.name,
            end.saturating_sub(stage.started_ms)
        );
    }
    println!("  {:<48} {:>8} ms", "TOTAL", elapsed);
}

/// Report a real runtime bring-up milestone to both the launch log and the
/// early Wayland surface. ART is a descendant of the launcher, so it can update
/// the placeholder through the same per-application broker socket. Status is
/// best-effort: probes without a surface still run normally.
pub fn report_launch_stage(stage: &str) {
    record_launch_stage(stage);
    let surface_id = std::env::var("PENGUDROID_SURFACE_ID")
        .ok()
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse::<u32>().ok());
    if let Some(surface_id) = surface_id {
        send_launch_stage(surface_id, stage);
    }
}

fn report_launch_stage_to(surface_id: u32, stage: &str) {
    record_launch_stage(stage);
    send_launch_stage(surface_id, stage);
}

fn send_launch_stage(surface_id: u32, stage: &str) {
    use pengudroid_proto::{Message, Role};

    let socket = pengudroid_proto::default_socket_path();
    let Ok(client) = crate::client::Client::connect_to(&socket) else {
        return;
    };
    if client.handshake(Role::Cli).is_err() {
        return;
    }
    let _ = client.request(&Message::SetSurfaceStatus {
        surface_id,
        status: stage.to_string(),
    });
    let _ = client.send(&Message::Goodbye);
}

/// Create the visible loading window before starting ART. Keep the returned
/// client alive until the guest exits: the daemon ties surface ownership to
/// the creating process. The GL shim attaches through PENGUDROID_SURFACE_ID.
fn precreate_loading_surface(
    width: u32,
    height: u32,
    package: &str,
) -> Result<(crate::client::Client, u32, (u32, u32)), String> {
    use pengudroid_proto::{Message, Role};
    let socket = pengudroid_proto::default_socket_path();
    let client = crate::client::Client::connect_to(&socket)
        .map_err(|e| format!("cannot connect to {}: {e}", socket.display()))?;
    client.handshake(Role::Cli).map_err(|e| e.to_string())?;
    let title = match package {
        "ru.oneme.app" => "MaxNext".to_string(),
        "ru.sberbankmobile" => "СберБанк".to_string(),
        _ => format!("PenguDroid: {package}"),
    };
    let (reply, _fds) = client
        .request(&Message::CreateSurface {
            width,
            height,
            title,
        })
        .map_err(|e| e.to_string())?;
    match reply {
        Message::SurfaceCreated { surface_id, .. } => {
            // create_toplevel is followed by the compositor's initial
            // configure. Query briefly so Android receives the actual Wayland
            // window size rather than the pre-create fallback.
            let mut geometry = None;
            for _ in 0..50 {
                if let Some((buffer_w, buffer_h, display_w, display_h)) =
                    client.surface_geometry(surface_id).ok().flatten()
                {
                    let (w, h) = if display_w > 0 && display_h > 0 {
                        (display_w, display_h)
                    } else {
                        (buffer_w, buffer_h)
                    };
                    if w > 0 && h > 0 {
                        geometry = Some((w, h));
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Ok((client, surface_id, geometry.unwrap_or((width, height))))
        }
        Message::Error { code, message } => Err(format!("daemon error {code}: {message}")),
        other => Err(format!("unexpected reply: {other:?}")),
    }
}

/// Keep one desktop launcher (and therefore one daemon/window) per Android
/// package. Lipstick's single-instance hint is not sufficient for direct D-Bus
/// or audb launches, so the lifetime of this open file follows `cmd.status()`.
fn acquire_launch_lock(package: &str) -> std::io::Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    let socket = pengudroid_proto::default_socket_path();
    let runtime_dir = socket.parent().unwrap_or_else(|| Path::new("/tmp"));
    let dir = match aurora_user_dirs() {
        Some((_, cache)) if aurora_package_data_dir().is_some() => {
            // Unlike /run/user, this whitelisted home directory is shared by
            // all Firejail instances of the same standalone application.
            cache.join("cache")
        }
        _ => runtime_dir.to_path_buf(),
    };
    std::fs::create_dir_all(&dir)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(dir.join(format!("launch-{package}.lock")))?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(Some(file));
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(error)
    }
}

fn run_child(mut cmd: std::process::Command) -> i32 {
    match cmd.status() {
        Ok(s) if s.success() => 0,
        Ok(s) => {
            eprintln!("pengudroid launch: guest exited with {s}");
            s.code().unwrap_or(1)
        }
        Err(e) => {
            eprintln!("pengudroid launch: cannot start the guest: {e}");
            1
        }
    }
}

#[cfg(test)]
mod data_dir_tests {
    use super::*;

    #[test]
    fn moving_a_tree_keeps_files_links_and_nesting() {
        let base = std::env::temp_dir().join(format!("pd-move-{}", std::process::id()));
        let from = base.join("from");
        std::fs::create_dir_all(from.join("shared_prefs")).unwrap();
        std::fs::write(from.join("shared_prefs/login.xml"), "token").unwrap();
        std::os::unix::fs::symlink("shared_prefs/login.xml", from.join("link")).unwrap();
        let to = base.join("disk/data/pkg");
        // copy_tree is what a cross-device move falls back to.
        copy_tree(&from, &to).unwrap();
        assert_eq!(
            std::fs::read_to_string(to.join("shared_prefs/login.xml")).unwrap(),
            "token"
        );
        assert_eq!(
            std::fs::read_link(to.join("link")).unwrap(),
            PathBuf::from("shared_prefs/login.xml")
        );
        std::fs::remove_dir_all(&to).unwrap();
        move_tree(&from, &to).unwrap();
        assert!(!from.exists());
        assert!(to.join("shared_prefs/login.xml").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qt_runtime_uses_its_own_apm_payload() {
        let data = Path::new("/opt/app/io.github.denizomer10.Troika/3.16.50-2.qt/data");
        let binary = data.join("runtime-bin/pengudroid");
        assert_eq!(aurora_qt_runtime_data_dir(&binary).as_deref(), Some(data));
        let helper = data.parent().unwrap().join("libexec/pengudroid");
        assert_eq!(aurora_qt_runtime_data_dir(&helper).as_deref(), Some(data));
        assert_eq!(aurora_qt_runtime_data_dir(&data.join("libexec/pengudroid")), None);
        assert_eq!(aurora_qt_runtime_data_dir(Path::new("/tmp/app/1/libexec/pengudroid")), None);
        let other = Path::new("/tmp/Troika/3.16.50-2.qt/data/runtime-bin/pengudroid");
        assert_eq!(aurora_qt_runtime_data_dir(other), None);
        let probe = data.join("runtime-bin/diagnostic");
        assert_eq!(aurora_qt_runtime_data_dir(&probe), None);
    }

    #[test]
    fn packaged_webview_prefers_the_complete_dedicated_provider() {
        let root = std::env::temp_dir().join(format!("pd-webview-provider-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let app = root.join("com.example");
        let provider = root.join("webview-provider");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&provider).unwrap();
        std::fs::write(app.join("libwebviewchromium.so"), []).unwrap();
        std::fs::write(provider.join("libwebviewchromium.so"), []).unwrap();
        assert_eq!(aurora_webview_provider_dir(&app), Some(app.clone()));
        for name in [
            "libwebviewchromium_plat_support.so",
            "libwebviewchromium_loader.so",
            "libcrashpad_handler_trampoline.so",
        ] {
            std::fs::write(provider.join(name), []).unwrap();
        }
        assert_eq!(aurora_webview_provider_dir(&app), Some(provider.clone()));
        assert_eq!(aurora_webview_provider_dir(&root.join("no-native-libs")), Some(provider));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn startup_job_preserves_errors_and_joins_on_early_return() {
        let task = StartupJob::start("test.result", || Err::<(), _>(42)).unwrap();
        assert_eq!(task.wait("test.wait"), Some(Err(42)));
        let (tx, rx) = std::sync::mpsc::channel();
        let task = StartupJob::start("test.cleanup", move || tx.send(7).unwrap()).unwrap();
        drop(task);
        assert_eq!(rx.try_recv(), Ok(7));
    }

    #[test]
    fn default_prefix_is_per_package() {
        let p = default_prefix("com.example.game");
        assert!(p.ends_with("com.example.game"));
        assert!(p.to_string_lossy().contains("pengudroid/prefixes"));
    }

    #[test]
    fn art_defaults_to_jit_and_keeps_interpreter_opt_out() {
        for precompiled in [0, 3] {
            for (setting, extra, enabled) in [
                (None, None, true),
                (Some("1"), None, true),
                (Some(" yes "), Some("-verbose:oat"), true),
                (Some("0"), None, false),
                (Some("false"), None, false),
                (None, Some("-Xint -verbose:oat"), false),
            ] {
                let mut cmd = std::process::Command::new("guest");
                cmd.env("PENGUDROID_ART_JIT", "0");
                configure_art_execution(&mut cmd, precompiled, setting, extra, &Settings::default());
                let args: Vec<_> = cmd.get_args().collect();
                assert_eq!(
                    args.windows(2)
                        .filter(|pair| pair[0] == "--vm-option" && pair[1] == "-Xint")
                        .count(),
                    usize::from(!enabled)
                );
                assert_eq!(
                    cmd.get_envs().next(),
                    Some(("PENGUDROID_ART_JIT".as_ref(), enabled.then_some("1".as_ref())))
                );
                if extra.is_some() {
                    assert!(args.contains(&"-verbose:oat".as_ref()));
                }
            }
        }
    }

    #[test]
    fn saved_art_settings_replace_only_the_selected_vm_options() {
        let settings = Settings::parse(
            br#"{"execution":"jit","heapMb":768,"jitWarmup":256,"jitThreshold":4096,"disableAot":true}"#,
        ).unwrap();
        let mut cmd = std::process::Command::new("guest");
        configure_art_execution(
            &mut cmd, 3, Some("0"),
            Some("-Xmx128m -Xint -Xusejit:false -Xjitthreshold:64 -verbose:oat"), &settings,
        );
        let args: Vec<_> = cmd.get_args().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(args, [
            "--xmx", "768m", "--disable-app-aot", "--vm-option", "-verbose:oat",
            "--vm-option", "-Xjitwarmupthreshold:256", "--vm-option", "-Xjitthreshold:4096",
        ]);
        assert_eq!(cmd.get_envs().next(), Some(("PENGUDROID_ART_JIT".as_ref(), Some("1".as_ref()))));

        let mut cmd = std::process::Command::new("guest");
        let settings = Settings::parse(br#"{"execution":"xint"}"#).unwrap();
        configure_art_execution(&mut cmd, 3, Some("1"), Some("-Xusejit:true -Xint"), &settings);
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["--disable-app-aot", "--vm-option", "-Xint"]);
        assert_eq!(cmd.get_envs().next(), Some(("PENGUDROID_ART_JIT".as_ref(), None)));
    }

    #[test]
    fn early_jit_requires_hosted_auto_aot_and_parallelism() {
        assert_eq!(default_jit_options(false, true, || panic!()), None);
        assert_eq!(default_jit_options(true, false, || panic!()), None);
        assert_eq!(default_jit_options(true, true, || 1), None);
        assert_eq!(default_jit_options(true, true, || 2),
                   Some("-Xjitwarmupthreshold:512 -Xjitthreshold:4096"));
    }

    #[test]
    fn qt_gralloc_defaults_follow_the_store_and_preserve_custom_profiles() {
        let profile = |player, key: &str| {
            let mut cmd = std::process::Command::new("guest");
            apply_qt_gralloc_env(&mut cmd, player, |name| name == key);
            cmd
        };
        let ring = "PENGUDROID_GRALLOC_RING";
        let video = "PENGUDROID_VIDEO_ZERO_COPY";
        for (player, mode) in [(ArmPlayer::Disabled, "window"), (ArmPlayer::Software, "1"),
                               (ArmPlayer::StreamCamera, "1")] {
            let cmd = profile(player, "");
            assert!(cmd.get_envs().any(|(k, v)| k == ring && v == Some("1".as_ref())));
            assert!(cmd.get_envs().any(|(k, v)| k == video && v == Some(mode.as_ref())));
            assert!(profile(player, video).get_envs().all(|(k, _)| k != video));
        }
        for key in [ring, "PENGUDROID_ASYNC_DEPTH", "PENGUDROID_GRALLOC_WLEGL",
                    "PENGUDROID_GRALLOC_ASYNC", "PENGUDROID_WLEGL_BUFFER",
                    "PENGUDROID_GRALLOC", "PENGUDROID_GRALLOC_SHM"] {
            assert!(profile(ArmPlayer::Disabled, key).get_envs().all(|(k, _)| k != ring));
        }
    }

    #[test]
    fn armv7_player_requires_both_bridges_and_audio() {
        let dir = std::env::temp_dir().join(format!("pd-armv7-player-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["libcodec2_soft_common.so", "libcodec2_soft_aacdec.so", "libFraunhoferAAC.so"] {
            std::fs::write(dir.join(name), []).unwrap();
        }
        std::fs::write(dir.join("libcodec2_hidl@1.0.so"),
            b"pengudroid_codec2_arm32_store\0pengudroid_codec2_arm32_allocate\0pengudroid_codec2_arm32_import\0PENGUDROID_CODEC2_AAC\0").unwrap();
        std::fs::write(dir.join("libcodec2_soft_avcdec.so"), b"stock").unwrap();
        assert!(!has_armv7_player(&dir));
        std::fs::write(dir.join("libcodec2_soft_avcdec.so"), b"pengudroid_avc_armv7_bridge_v1\0").unwrap();
        assert!(has_armv7_player(&dir));
        let profile = |auto, key: &str, value| arm_player(&dir, auto, |name| {
            if name == key { Some(value) } else { (name == "PENGUDROID_CODEC2_AVC").then_some(true) }
        });
        assert_eq!(arm_player(&dir, true, |_| None), ArmPlayer::Disabled);
        assert_eq!(profile(false, "", false), ArmPlayer::Software);
        assert_eq!(profile(true, "", false), ArmPlayer::StreamCamera);
        assert_eq!(profile(true, "PENGUDROID_STREAMCAMERA", false), ArmPlayer::Software);
        assert_eq!(profile(false, "PENGUDROID_STREAMCAMERA", true), ArmPlayer::StreamCamera);
        assert_eq!(profile(true, "PENGUDROID_CODEC2_ARM32", false), ArmPlayer::Disabled);
        assert_eq!(profile(true, "PENGUDROID_CODEC2_AAC", false), ArmPlayer::Disabled);
        assert_eq!(profile(true, "PENGUDROID_NO_CODEC2_SERVICE", true), ArmPlayer::Disabled);
        std::fs::remove_file(dir.join("libFraunhoferAAC.so")).unwrap();
        assert_eq!(profile(true, "", false), ArmPlayer::Disabled);
        assert!(!has_armv7_player(&dir));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hybris_pthread_preload_defaults_require_a_supported_abi_and_both_libraries() {
        let root = std::env::temp_dir().join(format!("pd-hybris-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lib = root.join("lib");
        let payload = root.join("payload/lib");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::create_dir_all(&payload).unwrap();
        let preload = "libpengudroid_hybris_pthread_bionic.so";
        let bridge = "libpengudroid_hybris_pthread.so";
        assert!(aurora_hybris_pthread_search_path("aarch64", &lib).is_none());
        std::fs::write(lib.join(bridge), []).unwrap();
        std::os::unix::fs::symlink(payload.join(preload), lib.join(preload)).unwrap();
        assert!(aurora_hybris_pthread_search_path("aarch64", &lib).is_none());
        std::fs::write(payload.join(preload), []).unwrap();
        for (arch, dir) in [("arm", "lib"), ("aarch64", "lib64")] {
            let path = aurora_hybris_pthread_search_path(arch, &lib).unwrap();
            assert!(path.starts_with(&format!("/usr/libexec/droid-hybris/system/{dir}:")));
            assert_eq!(path.rsplit(':').next(), payload.canonicalize().unwrap().to_str());
        }
        assert!(aurora_hybris_pthread_search_path("x86_64", &lib).is_none());
        std::fs::remove_file(lib.join(bridge)).unwrap();
        assert!(aurora_hybris_pthread_search_path("aarch64", &lib).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn packaged_splits_are_discovered_in_install_order() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("game.apk");
        assert!(packaged_split_paths(&base).unwrap().is_empty());
        let dir = base.with_extension("splits");
        std::fs::create_dir(&dir).unwrap();
        for name in ["002.apk", "README", "001.apk", "extra.apk"] {
            std::fs::write(dir.join(name), []).unwrap();
        }
        assert_eq!(packaged_split_paths(&base).unwrap(), [
            dir.join("001.apk").display().to_string(),
            dir.join("002.apk").display().to_string(),
        ]);
        assert!(packaged_split_paths(&temp.path().join("other.apk")).unwrap().is_empty());
    }

    #[test]
    fn qt_guest_detection_uses_manifest_or_matching_guest_libraries() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path();
        let mut info = ApkInfo::default();
        assert!(!qt_android_guest(&info, lib));
        let add = |name| std::fs::write(lib.join(name), []).unwrap();
        add("libQt6Core_arm64-v8a.so");
        add("libQt5Gui_arm64-v8a.so");
        add("libQt6Gui_armeabi-v7a.so");
        assert!(!qt_android_guest(&info, lib));
        add("libQt6Gui_arm64-v8a.so");
        assert!(qt_android_guest(&info, lib));
        let plugins = tempfile::tempdir().unwrap();
        std::fs::write(plugins.path().join("libplugins_platforms_qtforandroid_arm64-v8a.so"), []).unwrap();
        assert!(qt_android_guest(&info, plugins.path()));
        info.main_activity = Some("org.qtproject.qt5.android.bindings.QtActivity".into());
        assert!(qt_android_guest(&info, &lib.join("missing")));
    }

    #[test]
    fn packaged_webview_defers_unless_the_profile_overrides_it() {
        const LAZY: &str = "PENGUDROID_WEBVIEW_LAZY";
        let mut defaults = std::process::Command::new("guest");
        apply_packaged_webview_env(&mut defaults, false, |_| false);
        assert!(defaults.get_envs().any(|(key, value)| {
            key == LAZY && value == Some(std::ffi::OsStr::new("1"))
        }));

        let mut eager = std::process::Command::new("guest");
        eager.env(LAZY, "0");
        apply_packaged_webview_env(&mut eager, true, |key| key == LAZY);
        assert!(eager.get_envs().any(|(key, value)| {
            key == LAZY && value == Some(std::ffi::OsStr::new("0"))
        }));
    }

    #[test]
    fn prefix_layout_and_env_overrides() {
        let dir = std::env::temp_dir().join(format!("pd-prefix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let env = create_prefix(&dir, "com.example").unwrap();
        for sub in ["files", "cache", "code_cache", "shared_prefs"] {
            assert!(dir.join(sub).is_dir(), "{sub} missing");
        }
        assert!(env.iter().any(|(k, _)| k == "ANDROID_DATA"));
        assert!(dir.join("pengudroid.env").is_file());

        std::fs::write(
            dir.join("pengudroid.env"),
            "# comment\n\nPENGUDROID_WINDOW_WIDTH=1600\nFOO=bar\n",
        )
        .unwrap();
        let env = create_prefix(&dir, "com.example").unwrap();
        assert!(env.contains(&("PENGUDROID_WINDOW_WIDTH".into(), "1600".into())));
        assert!(env.contains(&("FOO".into(), "bar".into())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backend_names_are_stable() {
        assert_eq!(Backend::Native.name(), "native");
        assert_eq!(Backend::Art.name(), "art");
    }

    #[test]
    fn qt_tablet_uses_oriented_pixels_without_overriding_explicit_sizes() {
        for (text, dp) in [("2000x1200", (1333, 800)), ("1200x2000", (800, 1333))] {
            let px = crate::display::parse_size(text).unwrap();
            let g = crate::geometry::Geometry::for_window(
                px.width as u32, px.height as u32, theme_scaled_density_dpi(1.0),
            );
            assert_eq!((g.width_dp(), g.height_dp()), dp);
            assert!(g.is_tablet());
        }
        assert!(crate::display::parse_size("0x1200").is_err());
        assert!(automatic_viewport(false, |_| false));
        assert!(!automatic_viewport(true, |_| false));
        for key in ["PENGUDROID_DISPLAY", "PENGUDROID_SURFACE_W", "PENGUDROID_SURFACE_H"] {
            assert!(!automatic_viewport(false, |name| name == key));
        }
    }

    #[test]
    fn silica_theme_ratio_drives_android_density() {
        assert_eq!(theme_scaled_density_dpi(1.25), Some(300));
        assert_eq!(theme_scaled_density_dpi(1.75), Some(420));
        assert_eq!(theme_scaled_density_dpi(2.0), Some(480));
        assert_eq!(theme_scaled_density_dpi(1.0), Some(240));
        assert_eq!(theme_scaled_density_dpi(0.0), None);
        assert_eq!(theme_scaled_density_dpi(f64::NAN), None);
    }

    #[test]
    fn qt_statusbar_follows_display_settings_even_with_a_tablet_height() {
        let inset = |setting, visible| {
            visible_statusbar_inset(statusbar_enabled(setting, visible, true), 75, 0)
        };
        assert_eq!(inset(None, None), 75);
        assert_eq!(inset(Some(false), None), 0);
        assert_eq!(inset(Some(true), None), 75);
        assert_eq!(inset(Some(true), Some(false)), 0);
        assert!(!statusbar_enabled(None, None, false));
    }

    #[test]
    fn statusbar_inset_uses_visibility_and_cutout_without_a_device_constant() {
        assert_eq!(visible_statusbar_inset(true, 80, 96), 96);
        assert_eq!(visible_statusbar_inset(true, 96, 80), 96);
        assert_eq!(visible_statusbar_inset(false, 96, 80), 80);
        assert_eq!(visible_statusbar_inset(true, 0, 0), 0);
    }

    #[test]
    fn statusbar_height_matches_aurora_embedder_getstatusbarheight() {
        // A positive configured height always wins over the theme constants.
        assert_eq!(embedder_statusbar_height(Some(132), None, None), 132);
        assert_eq!(embedder_statusbar_height(Some(132), Some(48), Some(8)), 132);
        // Missing, zero or negative height: 2 * (2 * padding_small + padding_small) + icon_size_small.
        assert_eq!(embedder_statusbar_height(None, None, None), 68);
        assert_eq!(embedder_statusbar_height(Some(0), None, None), 68);
        assert_eq!(embedder_statusbar_height(Some(-1), None, None), 68);
        assert_eq!(embedder_statusbar_height(None, Some(48), None), 84);
        assert_eq!(embedder_statusbar_height(None, None, Some(8)), 80);
        assert_eq!(embedder_statusbar_height(None, Some(48), Some(8)), 96);
        assert_eq!(embedder_statusbar_height(Some(0), Some(48), Some(8)), 96);
    }
}
