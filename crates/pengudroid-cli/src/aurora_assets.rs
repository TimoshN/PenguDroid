//! Build the Android view of Aurora's fonts and TLS trust store before loading
//! the guest libraries. Only the lean, data-only Packager template opts in.
use std::collections::HashMap;
use std::ffi::{c_int, c_ulong, c_void};
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::sync::{Once, OnceLock};
use std::path::Path;

use libloading::Library;
use tempfile::TempDir;

pub(crate) fn prepare(runtime: &Path, cache: &Path) -> io::Result<Option<TempDir>> {
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(runtime.join("pengudroid-runtime.json"))?)?;
    if manifest["aurora_system_assets"] != true {
        return Ok(None);
    }
    system_view(Path::new("/"), cache).map(Some)
}

// Tests can supply the filesystem of an Aurora SDK target. In production the
// root is fixed: never take the CA bundle or libcrypto path from the guest.
fn system_view(system: &Path, cache: &Path) -> io::Result<TempDir> {
    let assets = private_dir(cache)?;
    fonts(&system.join("usr/share/fonts"), assets.path())?;
    let bundle =
        match fs::read_to_string(system.join("etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem")) {
            Ok(bundle) => bundle,
            // Without Internet permission Sailjail hides /etc/pki. Offline APKs
            // still need fonts. Never substitute untrusted or previously cached CAs.
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) =>
            {
                eprintln!("pengudroid: Aurora CA bundle unavailable; no system TLS roots: {err}");
                fs::create_dir(assets.path().join("cacerts"))?;
                return Ok(assets);
            }
            Err(err) => return Err(err),
        };
    let crypto = ["usr/lib/libcrypto.so.1.1", "usr/lib/libcrypto.so.3"]
        .into_iter()
        .map(|name| system.join(name))
        .find(|path| path.is_file())
        .ok_or_else(|| io::Error::other("system libcrypto not found"))?;
    certificates(&bundle, &crypto, assets.path())?;
    Ok(assets)
}

// exec replaces the helper; TempDir cannot clean up after that. Keep
// building a fresh private view every time, but never scan/unlink older
// certificate trees on the critical path to JNI_CreateJavaVM.
const ASSETS: &str = "pengudroid-system-assets";
const MANAGED: &str = ".lease-v1";

fn private_dir(cache: &Path) -> io::Result<TempDir> {
    let parent = cache.join(ASSETS);
    fs::create_dir_all(&parent)?;
    tempfile::Builder::new()
        .prefix(&format!("art-{}-", std::process::id()))
        .rand_bytes(6)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
}

fn asset_pid(path: &Path) -> Option<libc::pid_t> {
    let (pid, suffix) = path.file_name()?.to_str()?.strip_prefix("art-")?.split_once('-')?;
    if suffix.len() != 6 || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    pid.parse().ok().filter(|&p| p > 0)
}

// Linux flock is tied to the open directory, not the sandbox's PID
// namespace. Recycled PIDs (very common under Sailjail) are not leases.
fn lock_dir(path: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(path)?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

static ACTIVE: OnceLock<(std::path::PathBuf, fs::File)> = OnceLock::new();

/// Called in __art after exec, before application code. Only directories
/// bearing this marker participate in lease-based reclamation.
pub(crate) fn claim() {
    let Some(path) = std::env::var_os("PENGUDROID_SYSTEM_ASSETS").map(std::path::PathBuf::from) else {
        return;
    };
    let Some(cache) = std::env::var_os("ANDROID_DATA") else { return };
    let parent = Path::new(&cache).join(ASSETS);
    if path.parent() != Some(&parent) || asset_pid(&path) != Some(std::process::id() as i32) {
        return;
    }
    if let Ok(lease) = lock_dir(&path) {
        if fs::OpenOptions::new().write(true).create_new(true).open(path.join(MANAGED)).is_ok() {
            let _ = ACTIVE.set((parent, lease));
        }
    }
}

fn reclaim(parent: &Path) -> usize {
    let Ok(entries) = fs::read_dir(parent) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if asset_pid(&path).is_none() {
            continue;
        }
        let Ok(_lock) = lock_dir(&path) else { continue };
        // A new helper may still be writing a tree before exec; old
        // versions didn't use a lease at all. Never guess from a PID.
        if path.join(MANAGED).symlink_metadata().is_ok_and(|m| m.is_file())
            && fs::remove_dir_all(&path).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

pub(crate) fn activity_layer_visible() {
    let Some((parent, _)) = ACTIVE.get() else { return };
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("asset-reclaim".into()).spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(3));
            let started = std::time::Instant::now();
            let removed = reclaim(parent);
            println!("system-assets: removed {removed} stale views in {} ms", started.elapsed().as_millis());
        });
    });
}

// Android's TrustedCertificateStore looks up <subject_hash_old>.<collision>.
// This hash is just a filename, not a trust decision: keep each PEM verbatim
// and leave chain validation and application pinning to Android.
fn certificates(bundle: &str, crypto: &Path, out: &Path) -> io::Result<()> {
    type Ptr = *mut c_void;
    type Password = unsafe extern "C" fn(*mut libc::c_char, c_int, c_int, Ptr) -> c_int;
    // SAFETY: host OpenSSL 1.1 and 3 share these public C signatures. Each
    // allocation is released through the same handle before unloading it.
    let lib = unsafe { Library::new(crypto) }.map_err(io::Error::other)?;
    type ReadCert = unsafe extern "C" fn(Ptr, *mut Ptr, Option<Password>, Ptr) -> Ptr;
    let (new_bio, read, hash, free_cert, free_bio) = unsafe {
        (
            lib.get::<unsafe extern "C" fn(*const c_void, c_int) -> Ptr>(b"BIO_new_mem_buf\0")
                .map_err(io::Error::other)?,
            lib.get::<ReadCert>(b"PEM_read_bio_X509\0")
                .map_err(io::Error::other)?,
            lib.get::<unsafe extern "C" fn(Ptr) -> c_ulong>(b"X509_subject_name_hash_old\0")
                .map_err(io::Error::other)?,
            lib.get::<unsafe extern "C" fn(Ptr)>(b"X509_free\0")
                .map_err(io::Error::other)?,
            lib.get::<unsafe extern "C" fn(Ptr) -> c_int>(b"BIO_free\0")
                .map_err(io::Error::other)?,
        )
    };
    let dir = out.join("cacerts");
    fs::create_dir(&dir)?;
    let mut counts = HashMap::<u32, usize>::new();
    let mut lines = bundle.lines().map(str::trim);
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid or empty Aurora TLS CA bundle",
        )
    };
    while let Some(line) = lines.next() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line != "-----BEGIN CERTIFICATE-----" {
            return Err(invalid());
        }
        let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
        loop {
            let line = lines.next().ok_or_else(invalid)?;
            pem.push_str(line);
            pem.push('\n');
            if line == "-----BEGIN CERTIFICATE-----" {
                return Err(invalid());
            }
            if line == "-----END CERTIFICATE-----" {
                break;
            }
        }
        let len = c_int::try_from(pem.len()).map_err(|_| invalid())?;
        // SAFETY: the BIO borrows pem only until free_bio. No password callback
        // is needed for public X.509 certificates.
        let subject = unsafe {
            let bio = new_bio(pem.as_ptr().cast(), len);
            if bio.is_null() {
                return Err(invalid());
            }
            let cert = read(bio, std::ptr::null_mut(), None, std::ptr::null_mut());
            free_bio(bio);
            if cert.is_null() {
                return Err(invalid());
            }
            let subject = hash(cert) as u32;
            free_cert(cert);
            subject
        };
        let index = counts.entry(subject).or_default();
        let file = dir.join(format!("{subject:08x}.{index}"));
        fs::write(&file, pem)?;
        fs::set_permissions(file, fs::Permissions::from_mode(0o400))?;
        *index += 1;
    }
    if counts.is_empty() {
        return Err(invalid());
    }
    Ok(())
}

// Use real static faces: the Roboto variable axes and Noto collection indices
// in the GSI's XML don't describe the system faces on Aurora.
fn fonts(root: &Path, out: &Path) -> io::Result<()> {
    let dir = out.join("fonts");
    fs::create_dir(&dir)?;
    let mut xml = String::from("<familyset version=\"23\">\n");
    for (name, liberation, dejavu) in [
        ("sans-serif", "Sans", "Sans"),
        ("serif", "Serif", "Serif"),
        ("monospace", "Mono", "SansMono"),
    ] {
        let base = format!("liberation/Liberation{liberation}");
        let alt = format!("dejavu/DejaVu{dejavu}");
        let italic = if dejavu == "Serif" {
            "Italic"
        } else {
            "Oblique"
        };
        let mut family = String::new();
        for (face, suffix, weight, style) in [
            ("Regular", String::new(), 400, "normal"),
            ("Bold", "-Bold".into(), 700, "normal"),
            ("Italic", format!("-{italic}"), 400, "italic"),
            ("BoldItalic", format!("-Bold{italic}"), 700, "italic"),
        ] {
            let Some(path) = [
                root.join(format!("{base}-{face}.ttf")),
                root.join(format!("{alt}{suffix}.ttf")),
            ]
            .into_iter()
            .find(|p| p.is_file()) else {
                continue;
            };
            let file = path.file_name().unwrap().to_str().unwrap();
            symlink(&path, dir.join(file))?;
            if name == "sans-serif" && face == "Regular" {
                symlink(&path, dir.join("Roboto-Regular.ttf"))?;
            }
            family.push_str(&format!(
                "<font weight=\"{weight}\" style=\"{style}\">{file}</font>\n"
            ));
        }
        if !family.is_empty() {
            xml.push_str(&format!("<family name=\"{name}\">{family}</family>\n"));
        }
    }
    if !dir.join("Roboto-Regular.ttf").is_file() {
        return Err(io::Error::other(
            "no system Liberation Sans or DejaVu Sans font",
        ));
    }
    for (lang, path) in [
        ("und-Zsye", "noto/NotoColorEmoji.ttf"),
        ("und-Zsym", "symbola/Symbola.ttf"),
        ("zh-Hans,zh-Hant,ja,ko", "wqy-zenhei/wqy-zenhei.ttc"),
        ("ar", "amiri/amiri-regular.ttf"),
        ("th", "umpush/Umpush-Light.otf"),
        ("hi", "lohit-devanagari/Lohit-Devanagari.ttf"),
        ("bn", "lohit-bengali/Lohit-Bengali.ttf"),
        ("ta", "lohit-tamil/Lohit-Tamil.ttf"),
        ("te", "lohit-telugu/Lohit-Telugu.ttf"),
        ("gu", "lohit-gujarati/Lohit-Gujarati.ttf"),
        ("kn", "lohit-kannada/Lohit-Kannada.ttf"),
        ("ml", "lohit-malayalam/Lohit-Malayalam.ttf"),
        ("pa", "lohit-punjabi/Lohit-Punjabi.ttf"),
    ] {
        let path = root.join(path);
        if !path.is_file() {
            continue;
        }
        let file = path.file_name().unwrap().to_str().unwrap();
        symlink(&path, dir.join(file))?;
        xml.push_str(&format!("<family lang=\"{lang}\"><font weight=\"400\" style=\"normal\">{file}</font></family>\n"));
    }
    for (name, weight) in [
        ("roboto", 400),
        ("sans-serif-condensed", 400),
        ("sans-serif-light", 300),
        ("sans-serif-medium", 500),
        ("sans-serif-thin", 100),
        ("sans-serif-black", 900),
    ] {
        xml.push_str(&format!(
            "<alias name=\"{name}\" to=\"sans-serif\" weight=\"{weight}\"/>\n"
        ));
    }
    xml.push_str("</familyset>\n");
    fs::write(out.join("fonts.xml"), xml)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reclaim_only_marked_unlocked_views_even_when_pid_is_reused() {
        let cache = tempfile::tempdir().unwrap();
        let parent = cache.path().join(ASSETS);
        let live = private_dir(cache.path()).unwrap();
        let stale = private_dir(cache.path()).unwrap();
        let pending = private_dir(cache.path()).unwrap();
        let lock = lock_dir(live.path()).unwrap();
        for dir in [&live, &stale] {
            fs::File::create(dir.path().join(MANAGED)).unwrap();
        }
        let other = cache.path().join("unrelated");
        fs::create_dir(&other).unwrap();
        fs::File::create(other.join(MANAGED)).unwrap();
        symlink(&other, parent.join("art-1-abcdef")).unwrap();
        assert_eq!(reclaim(&parent), 1);
        assert!(live.path().is_dir() && pending.path().is_dir() && other.is_dir());
        assert!(!stale.path().exists());
        drop(lock);
        assert_eq!(reclaim(&parent), 1);
        assert!(pending.path().is_dir() && other.is_dir());
    }

    #[test]
    fn old_manifest_keeps_bundled_assets() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(
            tmp.path().join("pengudroid-runtime.json"),
            r#"{"data_only":true}"#,
        )
        .unwrap();
        assert!(prepare(tmp.path(), tmp.path()).unwrap().is_none());
    }

    fn check_fonts(out: &Path) {
        let xml = fs::read_to_string(out.join("fonts.xml")).unwrap();
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let first = doc
            .descendants()
            .find(|e| e.has_tag_name("family"))
            .unwrap();
        assert_eq!(first.attribute("name"), Some("sans-serif"));
        for node in doc.descendants().filter(|e| e.has_tag_name("font")) {
            let path = out.join("fonts").join(node.text().unwrap());
            assert!(path.is_symlink() && path.is_file(), "{path:?}");
        }
        assert!(out.join("fonts/Roboto-Regular.ttf").is_file());
    }

    #[test]
    fn offline_sandbox_gets_fonts_but_no_system_trust_anchors() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("usr/share/fonts/liberation");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("LiberationSans-Regular.ttf"), b"fixture").unwrap();
        let view = system_view(tmp.path(), tmp.path()).unwrap();
        check_fonts(view.path());
        assert_eq!(
            fs::read_dir(view.path().join("cacerts")).unwrap().count(),
            0
        );
    }

    #[test]
    fn missing_system_fonts_fail_and_dejavu_alone_works() {
        let tmp = tempfile::tempdir().unwrap();
        let out = private_dir(tmp.path()).unwrap();
        assert!(fonts(tmp.path(), out.path()).is_err());
        let next = private_dir(tmp.path()).unwrap();
        assert!(out.path().is_dir());
        fs::create_dir(tmp.path().join("dejavu")).unwrap();
        fs::write(tmp.path().join("dejavu/DejaVuSans.ttf"), b"fixture").unwrap();
        fonts(tmp.path(), next.path()).unwrap();
        check_fonts(next.path());
    }

    #[test]
    #[ignore = "requires PENGUDROID_TEST_SDK pointing to a matching Aurora target"]
    fn sdk_system_assets() {
        let sdk = std::path::PathBuf::from(std::env::var_os("PENGUDROID_TEST_SDK").unwrap());
        let crypto = sdk.join("usr/lib/libcrypto.so.1.1");
        let cache = tempfile::tempdir().unwrap();
        let out = system_view(&sdk, cache.path()).unwrap();
        check_fonts(out.path());
        let pem = fs::read_to_string(sdk.join("etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem"))
            .unwrap();
        let certs = out.path().join("cacerts");
        assert_eq!(
            fs::read_dir(&certs).unwrap().count(),
            pem.matches("-----BEGIN CERTIFICATE-----").count()
        );
        // openssl x509 -subject_hash_old on the first Aurora 5.1/5.2 root.
        let first = fs::read_to_string(certs.join("3c9a4d3b.0")).unwrap();
        let collision = tempfile::tempdir().unwrap();
        certificates(&first.repeat(2), &crypto, collision.path()).unwrap();
        assert_eq!(
            fs::read_to_string(collision.path().join("cacerts/3c9a4d3b.1")).unwrap(),
            first
        );
        for bad in [
            "",
            "# no roots",
            "-----BEGIN CERTIFICATE-----\nbad\n-----END CERTIFICATE-----",
        ] {
            let empty = tempfile::tempdir().unwrap();
            assert!(certificates(bad, &crypto, empty.path()).is_err());
        }
    }
}
