//! Optional, runtime-only compatibility for PSB Mobile 3.110.0.
//!
//! The original APK remains untouched. When explicitly requested, the app class
//! loader receives a memfd ZIP containing one patched `classes9.dex` before the
//! original APK. The two patched methods only suppress the local root signals:
//! `RootChecker.d(Context)` returns false and `sf3.b.e(Context)` returns zero.
//! All other classes and resources continue to come from the original APK.

use std::ffi::CStr;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::sync::OnceLock;

const ENV_FLAG: &str = "PENGUDROID_PSB_ROOT_COMPAT";
const DIAG_FLAG: &str = "PENGUDROID_PSB_ROOT_DIAGNOSTIC";
const ENV_DISABLE_FLAG: &str = "PENGUDROID_PSB_ROOT_ENV_DISABLE";
const OVERLAY_FLAG: &str = "PENGUDROID_PSB_ROOT_DEX_OVERLAY";
const PACKAGE: &str = "logo.com.mbanking";
const VERSION: &str = "3.110.0";
const DEX_NAME: &str = "classes9.dex";
const DEX_LEN: usize = 5_822_424;
const ORIGINAL_DEX_SHA1: [u8; 20] = [
    0x0c, 0xd6, 0xa3, 0xef, 0x8f, 0x11, 0x29, 0xec, 0x57, 0x98, 0x6c, 0xcd, 0x45, 0xf3, 0x46, 0xb3,
    0xaa, 0xa2, 0x32, 0x64,
];

struct Patch {
    name: &'static str,
    offset: usize,
    code_units: usize,
    prefix: &'static [u8],
}

const PATCHES: &[Patch] = &[
    Patch {
        name: "RootChecker.d(Landroid/content/Context;)Z",
        offset: 0x197_dc4,
        code_units: 24,
        prefix: &[0x12, 0x00, 0x39, 0x02],
    },
    Patch {
        name: "sf3.b.e(Landroid/content/Context;)I",
        offset: 0x27e_0dc,
        code_units: 36,
        prefix: &[0x12, 0x30, 0x23, 0x01],
    },
];

static OVERLAY_FD: OnceLock<OwnedFd> = OnceLock::new();

fn configured() -> bool {
    // The dedicated PSB RPM opts in at build time through the existing package
    // selection variable. Generic/debug builds require the explicit env flag.
    let packaged_psb = matches!(
        option_env!("PENGUDROID_AURORA_PACKAGE"),
        Some("io.github.denizomer10.PsbMobile")
    );
    packaged_psb || env_flag(ENV_FLAG)
}

fn enabled() -> bool {
    // Diagnostics must execute the original Java methods rather than an overlay.
    !env_flag(DIAG_FLAG) && configured()
}

/// Propagated to the ART helper so its native rootfs/binder shims apply the
/// environment fix. Diagnostics deliberately keep this active to verify the
/// original Java checks against the corrected environment.
pub fn runtime_environment_enabled() -> bool {
    configured() && !env_flag(ENV_DISABLE_FLAG)
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|value| {
            matches!(
                value.to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// Return the class-loader path for an app, including the optional in-memory
/// overlay. `Ok(None)` means that the feature is disabled or this is another
/// app. An explicitly requested incompatible PSB build is an error: applying
/// instruction offsets to a different DEX would be unsafe.
pub fn class_path(
    apk: &Path,
    package: &str,
    version_name: Option<&str>,
) -> Result<Option<String>, String> {
    if !enabled() || package != PACKAGE || !env_flag(OVERLAY_FLAG) {
        return Ok(None);
    }
    if version_name != Some(VERSION) {
        return Err(format!(
            "{ENV_FLAG}: unsupported PSB version {version_name:?}; expected {VERSION}"
        ));
    }

    let original = crate::apk::extract_named(&apk.display().to_string(), DEX_NAME)?;
    let patched = patch_dex(original)?;
    let zip = stored_zip(DEX_NAME, &patched)?;
    let fd = create_memfd(&zip)?;
    let path = format!("/proc/self/fd/{fd}:{}", apk.display());
    println!(
        "psb-compat: runtime DEX overlay active for {PACKAGE} {VERSION}; original APK is unchanged ({path})"
    );
    Ok(Some(path))
}

/// Execute the original checks independently and print only security signals,
/// not device identifiers, location, package inventories or network data.
pub fn diagnose(env: &crate::jni::JniEnv, thread: crate::jni::JObject, package: &str) {
    use crate::jni::{JObject, JValue};

    if package != PACKAGE || !env_flag(DIAG_FLAG) {
        return;
    }
    println!("psb-root-diagnostic: running ORIGINAL checks; overlay disabled");
    let Some(_frame) = env.local_frame(512) else {
        return;
    };
    let Some(thread_class) = env.find_class("android/app/ActivityThread") else {
        return;
    };
    let Some(application_field) = env.field_id(
        thread_class,
        "mInitialApplication",
        "Landroid/app/Application;",
    ) else {
        return;
    };
    let app = env.object_field(thread, application_field);
    if app.is_null() {
        eprintln!("psb-root-diagnostic: mInitialApplication is null");
        return;
    }
    let Some(app_class) = env.find_class("android/app/Application") else {
        return;
    };
    let Some(get_loader) = env.method_id(app_class, "getClassLoader", "()Ljava/lang/ClassLoader;")
    else {
        return;
    };
    let Some(loader) = env.call_object(app, get_loader, &[]) else {
        return;
    };

    if let Some(build) = env.find_class("android/os/Build") {
        for field in [
            "PRODUCT",
            "TAGS",
            "FINGERPRINT",
            "HARDWARE",
            "MODEL",
            "DEVICE",
            "BRAND",
        ] {
            if let Some(id) = env.static_field_id(build, field, "Ljava/lang/String;") {
                let value = env.static_object_field(build, id);
                println!(
                    "psb-root-diagnostic: Build.{field}={:?}",
                    env.get_string(value)
                );
            }
        }
    }
    if let Some(props) = env.find_class("android/os/SystemProperties") {
        if let Some(get) =
            env.static_method_id(props, "get", "(Ljava/lang/String;)Ljava/lang/String;")
        {
            for key in ["ro.debuggable", "ro.secure", "ro.build.tags"] {
                let arg = env.new_string(key);
                if let Some(value) = env.call_static_object(props, get, &[JValue { l: arg }]) {
                    println!(
                        "psb-root-diagnostic: property {key}={:?}",
                        env.get_string(value)
                    );
                }
            }
        }
    }

    let Some(rootbeer_class) = load_app_class(env, loader, "g6.b") else {
        eprintln!("psb-root-diagnostic: cannot load g6.b");
        return;
    };
    let Some(ctor) = env.method_id(rootbeer_class, "<init>", "(Landroid/content/Context;)V") else {
        return;
    };
    let Some(rootbeer) = env.new_object(rootbeer_class, ctor, &[JValue { l: app }]) else {
        return;
    };
    for (name, label) in [
        ("j", "root management packages"),
        ("h", "dangerous packages"),
        ("c", "getprop ro.debuggable/ro.secure"),
        ("e", "RW system mounts"),
        ("l", "Build.TAGS test-keys"),
        ("g", "which su"),
        ("f", "native RootBeer su"),
        ("d", "magisk binary"),
        ("n", "RootBeer aggregate"),
    ] {
        report_instance_bool(env, rootbeer, rootbeer_class, name, "()Z", &[], label);
    }
    for binary in ["su", "magisk"] {
        let arg = env.new_string(binary);
        report_instance_bool(
            env,
            rootbeer,
            rootbeer_class,
            "b",
            "(Ljava/lang/String;)Z",
            &[JValue { l: arg }],
            &format!("File.exists in PATH/directories: {binary}"),
        );
    }
    dump_check_lines(
        env,
        rootbeer,
        rootbeer_class,
        "p",
        "getprop",
        &["ro.debuggable", "ro.secure"],
    );
    dump_check_lines(
        env,
        rootbeer,
        rootbeer_class,
        "o",
        "mount",
        &["/system", "/vendor", "/sbin", "/etc"],
    );
    report_root_files(env, loader);
    report_root_packages(env, app, loader);

    if let Some(checker_class) =
        load_app_class(env, loader, "psb.com.mbanking.utility.root.RootChecker")
    {
        if let Some(ctor) = env.method_id(checker_class, "<init>", "(Landroid/content/Context;)V") {
            if let Some(checker) = env.new_object(checker_class, ctor, &[JValue { l: app }]) {
                report_instance_bool(
                    env,
                    checker,
                    checker_class,
                    "c",
                    "(Landroid/content/Context;)Z",
                    &[JValue { l: app }],
                    "RootChecker emulator bypass",
                );
                report_instance_bool(
                    env,
                    checker,
                    checker_class,
                    "d",
                    "(Landroid/content/Context;)Z",
                    &[JValue { l: app }],
                    "RootChecker.d aggregate",
                );
            }
        }
    }

    if let Some(compromised) = load_app_class(env, loader, "sf3.b") {
        report_static_bool(
            env,
            compromised,
            "c",
            "(Landroid/content/Context;)Z",
            &[JValue { l: app }],
            "Compromised bit 4 packages",
        );
        report_static_bool(
            env,
            compromised,
            "a",
            "()Z",
            &[],
            "Compromised bit 2 root APK",
        );
        report_static_bool(
            env,
            compromised,
            "d",
            "()Z",
            &[],
            "Compromised bit 1 su/test-keys/which",
        );
        if let Some(method) = env.static_method_id(compromised, "e", "(Landroid/content/Context;)I")
        {
            if let Some(value) = env.call_static_int(compromised, method, &[JValue { l: app }]) {
                println!(
                    "psb-root-diagnostic: Compromised mask={value} (packages={} apk={} su={})",
                    (value & 4) != 0,
                    (value & 2) != 0,
                    (value & 1) != 0
                );
            }
        }
    }

    if let Some(sdk) = load_app_class(env, loader, "sf3.t") {
        if let Some(get_instance) = env.static_method_id(sdk, "m", "()Lsf3/t;") {
            if let Some(instance) = env.call_static_object(sdk, get_instance, &[]) {
                if let Some(collect) =
                    env.method_id(sdk, "f", "(Landroid/content/Context;)Ljava/util/Map;")
                {
                    if let Some(map) = env.call_object(instance, collect, &[JValue { l: app }]) {
                        report_antifraud_fields(env, map);
                    }
                }
            }
        }
    }

    // Keep this local used in the macro-heavy diagnostic section on all targets.
    let _: JObject = app;
}

fn load_app_class(
    env: &crate::jni::JniEnv,
    loader: crate::jni::JObject,
    name: &str,
) -> Option<crate::jni::JClass> {
    use crate::jni::JValue;
    let class = env.find_class("java/lang/ClassLoader")?;
    let load = env.method_id(class, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;")?;
    let name = env.new_string(name);
    env.call_object(loader, load, &[JValue { l: name }])
}

fn report_instance_bool(
    env: &crate::jni::JniEnv,
    object: crate::jni::JObject,
    class: crate::jni::JClass,
    name: &str,
    signature: &str,
    args: &[crate::jni::JValue],
    label: &str,
) {
    if let Some(method) = env.method_id(class, name, signature) {
        match env.call_boolean(object, method, args) {
            Some(value) => println!("psb-root-diagnostic: {label}={value}"),
            None => println!("psb-root-diagnostic: {label}=EXCEPTION"),
        }
    }
}

fn report_static_bool(
    env: &crate::jni::JniEnv,
    class: crate::jni::JClass,
    name: &str,
    signature: &str,
    args: &[crate::jni::JValue],
    label: &str,
) {
    if let Some(method) = env.static_method_id(class, name, signature) {
        match env.call_static_boolean(class, method, args) {
            Some(value) => println!("psb-root-diagnostic: {label}={value}"),
            None => println!("psb-root-diagnostic: {label}=EXCEPTION"),
        }
    }
}

fn dump_check_lines(
    env: &crate::jni::JniEnv,
    object: crate::jni::JObject,
    class: crate::jni::JClass,
    method: &str,
    label: &str,
    needles: &[&str],
) {
    let Some(method) = env.method_id(class, method, "()[Ljava/lang/String;") else {
        return;
    };
    let Some(lines) = env.call_object(object, method, &[]) else {
        return;
    };
    for index in 0..env.array_length(lines) {
        let line = env.object_array_element(lines, index);
        if let Some(line) = env.get_string(line) {
            if needles.iter().any(|needle| line.contains(needle)) {
                println!("psb-root-diagnostic: {label} line: {line}");
            }
        }
    }
}

fn report_root_files(env: &crate::jni::JniEnv, loader: crate::jni::JObject) {
    use crate::jni::JValue;
    let Some(paths_class) = load_app_class(env, loader, "g6.a") else {
        return;
    };
    let Some(get_paths) = env.static_method_id(paths_class, "a", "()[Ljava/lang/String;") else {
        return;
    };
    let Some(paths) = env.call_static_object(paths_class, get_paths, &[]) else {
        return;
    };
    let Some(file_class) = env.find_class("java/io/File") else {
        return;
    };
    let Some(ctor) = env.method_id(
        file_class,
        "<init>",
        "(Ljava/lang/String;Ljava/lang/String;)V",
    ) else {
        return;
    };
    let Some(exists) = env.method_id(file_class, "exists", "()Z") else {
        return;
    };
    for index in 0..env.array_length(paths) {
        let directory = env.object_array_element(paths, index);
        let Some(directory_text) = env.get_string(directory) else {
            continue;
        };
        for binary in ["su", "magisk"] {
            let name = env.new_string(binary);
            if let Some(file) = env.new_object(
                file_class,
                ctor,
                &[JValue { l: directory }, JValue { l: name }],
            ) {
                if env.call_boolean(file, exists, &[]) == Some(true) {
                    println!("psb-root-diagnostic: FILE MATCH {directory_text}{binary}");
                }
            }
        }
    }
}

fn report_root_packages(
    env: &crate::jni::JniEnv,
    app: crate::jni::JObject,
    loader: crate::jni::JObject,
) {
    use crate::jni::JValue;
    let Some(lists) = load_app_class(env, loader, "g6.a") else {
        return;
    };
    let Some(app_class) = env.find_class("android/app/Application") else {
        return;
    };
    let Some(get_pm) = env.method_id(
        app_class,
        "getPackageManager",
        "()Landroid/content/pm/PackageManager;",
    ) else {
        return;
    };
    let Some(pm) = env.call_object(app, get_pm, &[]) else {
        return;
    };
    let Some(pm_class) = env.find_class("android/content/pm/PackageManager") else {
        return;
    };
    let Some(get_info) = env.method_id(
        pm_class,
        "getPackageInfo",
        "(Ljava/lang/String;I)Landroid/content/pm/PackageInfo;",
    ) else {
        return;
    };
    for field in ["a", "b"] {
        let Some(id) = env.static_field_id(lists, field, "[Ljava/lang/String;") else {
            continue;
        };
        let packages = env.static_object_field(lists, id);
        for index in 0..env.array_length(packages) {
            let package = env.object_array_element(packages, index);
            let result = env.call_object(pm, get_info, &[JValue { l: package }, JValue { i: 0 }]);
            if result.is_some() {
                println!(
                    "psb-root-diagnostic: PACKAGE MATCH {:?}",
                    env.get_string(package)
                );
            } else {
                env.exception_clear();
            }
        }
    }
}

fn report_antifraud_fields(env: &crate::jni::JniEnv, map: crate::jni::JObject) {
    use crate::jni::JValue;
    let Some(map_class) = env.find_class("java/util/Map") else {
        return;
    };
    let Some(get) = env.method_id(map_class, "get", "(Ljava/lang/Object;)Ljava/lang/Object;")
    else {
        return;
    };
    for key in [
        "Compromised",
        "Emulator",
        "DeveloperTools",
        "AdbUsbEnabled",
        "AdbWifiEnabled",
        "InstallationSource",
        "UnknownSources",
        "AccessibilityEnabled",
        "RdpConnection",
        "AppInMultiWindowMode",
        "AppInPictureInPictureMode",
    ] {
        let name = env.new_string(key);
        if let Some(value) = env.call_object(map, get, &[JValue { l: name }]) {
            if value.is_null() {
                continue;
            }
            let Some(class) = env.object_class(value) else {
                continue;
            };
            let Some(to_string) = env.method_id(class, "toString", "()Ljava/lang/String;") else {
                continue;
            };
            if let Some(text) = env.call_object(value, to_string, &[]) {
                println!(
                    "psb-root-diagnostic: antifraud {key}={:?}",
                    env.get_string(text)
                );
            }
        }
    }
}

fn patch_dex(mut dex: Vec<u8>) -> Result<Vec<u8>, String> {
    if dex.len() != DEX_LEN || !dex.starts_with(b"dex\n039\0") {
        return Err(format!("{ENV_FLAG}: unexpected {DEX_NAME} format/length"));
    }
    if dex.get(12..32) != Some(ORIGINAL_DEX_SHA1.as_slice()) {
        return Err(format!("{ENV_FLAG}: unexpected original {DEX_NAME} SHA-1"));
    }
    for patch in PATCHES {
        let end = patch.offset + patch.code_units * 2;
        if dex.get(patch.offset..patch.offset + patch.prefix.len()) != Some(patch.prefix) {
            return Err(format!(
                "{ENV_FLAG}: instruction mismatch in {}",
                patch.name
            ));
        }
        let mut replacement = vec![0u8; patch.code_units * 2];
        // const/4 v0, 0; return v0. The rest is unreachable NOP padding, which
        // keeps the code-item size and every following DEX offset unchanged.
        replacement[..4].copy_from_slice(&[0x12, 0x00, 0x0f, 0x00]);
        dex[patch.offset..end].copy_from_slice(&replacement);
    }
    let signature = sha1(&dex[32..]);
    dex[12..32].copy_from_slice(&signature);
    let checksum = adler32(&dex[12..]);
    dex[8..12].copy_from_slice(&checksum.to_le_bytes());
    Ok(dex)
}

fn create_memfd(data: &[u8]) -> Result<i32, String> {
    let name = CStr::from_bytes_with_nul(b"psb-3.110.0-root-compat.zip\0").unwrap();
    // SAFETY: memfd_create has no pointer arguments beyond the valid C string.
    let raw = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw < 0 {
        return Err(format!(
            "{ENV_FLAG}: memfd_create: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: raw is a newly owned descriptor on success.
    let mut file = unsafe { std::fs::File::from_raw_fd(raw) };
    if let Err(error) = file.write_all(data).and_then(|_| file.flush()) {
        return Err(format!("{ENV_FLAG}: writing DEX overlay: {error}"));
    }
    // ART rejects writable DEX files. Make the POSIX mode read-only before
    // exposing /proc/self/fd/N to PathClassLoader.
    // SAFETY: raw remains owned by `file`; no writable mappings exist.
    if unsafe { libc::fchmod(raw, 0o444) } != 0 {
        return Err(format!(
            "{ENV_FLAG}: fchmod(0444): {}",
            std::io::Error::last_os_error()
        ));
    }
    let seals = libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;
    // SAFETY: raw is a live memfd and seals is a valid bitmask for F_ADD_SEALS.
    // Some supported Aurora kernels/sandboxes reject F_ADD_SEALS with EPERM.
    // The read-only mode above is ART's actual requirement, so seals are only
    // an additional hardening measure and must not prevent the launch.
    if unsafe { libc::fcntl(raw, libc::F_ADD_SEALS, seals) } != 0 {
        eprintln!(
            "psb-compat: memfd seals unavailable: {}",
            std::io::Error::last_os_error()
        );
    }
    let owned: OwnedFd = file.into();
    let fd = owned.as_raw_fd();
    OVERLAY_FD
        .set(owned)
        .map_err(|_| format!("{ENV_FLAG}: DEX overlay was already installed"))?;
    Ok(fd)
}

/// Build a ZIP with one uncompressed entry. ART only needs the DEX container;
/// APK signing is intentionally irrelevant to this in-memory class-path item.
fn stored_zip(name: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    let name = name.as_bytes();
    let len = u32::try_from(data.len()).map_err(|_| "DEX is too large for ZIP32")?;
    let name_len = u16::try_from(name.len()).map_err(|_| "ZIP entry name is too long")?;
    let crc = crc32(data);
    let central_offset = 30usize + name.len() + data.len();
    let central_size = 46 + name.len();
    let total = central_offset + central_size + 22;
    let mut out = Vec::with_capacity(total);

    push_u32(&mut out, 0x0403_4b50);
    push_u16(&mut out, 20); // version needed
    push_u16(&mut out, 0); // flags
    push_u16(&mut out, 0); // stored
    push_u16(&mut out, 0); // time
    push_u16(&mut out, 0); // date
    push_u32(&mut out, crc);
    push_u32(&mut out, len);
    push_u32(&mut out, len);
    push_u16(&mut out, name_len);
    push_u16(&mut out, 0); // extra length
    out.extend_from_slice(name);
    out.extend_from_slice(data);

    push_u32(&mut out, 0x0201_4b50);
    push_u16(&mut out, 20); // version made by
    push_u16(&mut out, 20); // version needed
    push_u16(&mut out, 0); // flags
    push_u16(&mut out, 0); // stored
    push_u16(&mut out, 0); // time
    push_u16(&mut out, 0); // date
    push_u32(&mut out, crc);
    push_u32(&mut out, len);
    push_u32(&mut out, len);
    push_u16(&mut out, name_len);
    push_u16(&mut out, 0); // extra length
    push_u16(&mut out, 0); // comment length
    push_u16(&mut out, 0); // disk number
    push_u16(&mut out, 0); // internal attributes
    push_u32(&mut out, 0); // external attributes
    push_u32(&mut out, 0); // local-header offset
    out.extend_from_slice(name);

    push_u32(&mut out, 0x0605_4b50);
    push_u16(&mut out, 0); // disk
    push_u16(&mut out, 0); // central-directory disk
    push_u16(&mut out, 1);
    push_u16(&mut out, 1);
    push_u32(&mut out, central_size as u32);
    push_u32(&mut out, central_offset as u32);
    push_u16(&mut out, 0); // comment length
    Ok(out)
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut a = 1u32;
    let mut b = 0u32;
    for chunk in data.chunks(5_552) {
        for &byte in chunk {
            a += byte as u32;
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}

/// Small SHA-1 implementation used only to repair the DEX header after editing.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());

    let mut h = [
        0x6745_2301u32,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in w[..16].iter_mut().enumerate() {
            *word = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (state, value) in h.iter_mut().zip([a, b, c, d, e]) {
            *state = state.wrapping_add(value);
        }
    }
    let mut result = [0u8; 20];
    for (chunk, word) in result.chunks_exact_mut(4).zip(h) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_match_known_vectors() {
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(
            sha1(b"abc"),
            [
                0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
                0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d
            ]
        );
    }

    #[test]
    fn stored_zip_round_trips_dex() {
        let data = b"dex\n039\0-test";
        let zip = stored_zip(DEX_NAME, data).unwrap();
        assert_eq!(
            crate::apk::extract_named_bytes(&zip, DEX_NAME).unwrap(),
            data
        );
    }

    #[test]
    fn patch_rejects_an_unknown_dex() {
        assert!(patch_dex(vec![0; DEX_LEN]).is_err());
    }

    #[test]
    fn patch_writes_two_returns_and_repairs_headers() {
        let mut dex = vec![0u8; DEX_LEN];
        dex[..8].copy_from_slice(b"dex\n039\0");
        dex[12..32].copy_from_slice(&ORIGINAL_DEX_SHA1);
        for patch in PATCHES {
            dex[patch.offset..patch.offset + patch.prefix.len()].copy_from_slice(patch.prefix);
        }
        let patched = patch_dex(dex).unwrap();
        for patch in PATCHES {
            assert_eq!(
                &patched[patch.offset..patch.offset + 4],
                &[0x12, 0x00, 0x0f, 0x00]
            );
            assert!(
                patched[patch.offset + 4..patch.offset + patch.code_units * 2]
                    .iter()
                    .all(|&byte| byte == 0)
            );
        }
        assert_eq!(&patched[12..32], sha1(&patched[32..]));
        assert_eq!(&patched[8..12], adler32(&patched[12..]).to_le_bytes());
    }
}
