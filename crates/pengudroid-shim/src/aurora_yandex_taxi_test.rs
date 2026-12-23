//! Opt-in compatibility experiment for the locally signed Yandex Go 5.98.6 RPM.
//! With memdl, verify the cache DSO but leave its path unchanged. Only the
//! legacy control redirects it to a digest-pinned, package-owned library.

use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub(super) mod mapkit;
pub(super) mod psdk;

// The CLI may run this build's secondary Application startup only after
// the package layout, APK and native libraries have all been verified.
static VERIFIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[no_mangle]
pub extern "C" fn __pengudroid_yandex_taxi_5986_verified() -> bool {
    VERIFIED.load(std::sync::atomic::Ordering::Acquire)
}

const PACKAGE: &str = "io.github.denizomer10.ru_yandex_taxi";
const ANDROID_PACKAGE: &str = "ru.yandex.taxi";
const APK: &str = "apps/ru_yandex_taxi.apk";
const LIB_DIR: &str = "lib/ru.yandex.taxi";
const LIBRARY: &str = "libpengudroid_yandex_taxi_compat.so";
const APK_SHA: &str = "7ee7decdf8dd6390e83088d19a9a537a9feeeb8974d32204d0ba2e6d05bc3692";
const CACHE_SHA: &str = "ab6c989f710ebc572094598eab3a7ef0fd518cd5228cedcb6e64236f46994550";
const LIBRARY_SHA: &str = "d4dbc69938433a11a7b8cedd9f2e4f08289e0cad8bd61db7c69e8797925a10c6";

fn is_cache_library_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("xcAKGp"))
        .and_then(|name| name.strip_suffix(".so"))
        .is_some_and(|pid| {
            !pid.is_empty()
                && pid.bytes().all(|byte| byte.is_ascii_digit())
                && pid.parse::<u32>().is_ok_and(|pid| pid != 0)
        })
}

fn cache_dir() -> Option<PathBuf> {
    let root = std::env::var_os("PENGUDROID_DATA_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .map(|dir| dir.join("pengudroid/data"))
        })?;
    root.is_absolute()
        .then(|| root.join(ANDROID_PACKAGE).join("cache"))
}

fn check_digest(path: &Path, size: u64, expected: &str) -> io::Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.is_file() && metadata.len() == size {
        let mut hasher = Sha256::new();
        let bytes = io::copy(&mut File::take(file, size + 1), &mut hasher)?;
        if bytes == size && format!("{:x}", hasher.finalize()) == expected {
            return Ok(());
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "unexpected file",
    ))
}

fn resolve(cache: &Path) -> Result<Option<PathBuf>, &'static str> {
    // Use the path provided by the Qt host, not a hardcoded Aurora install or
    // home directory. Only accept the matching installed package layout.
    let canonical_env =
        |key| std::env::var_os(key).and_then(|p| PathBuf::from(p).canonicalize().ok());
    let executable = canonical_env("PENGUDROID_SELF_EXE").ok_or("no installed runtime")?;
    let data = executable
        .parent()
        .and_then(Path::parent)
        .ok_or("invalid runtime layout")?;
    if executable.strip_prefix(data).ok() != Some(Path::new("runtime-bin/pengudroid"))
        || data.file_name() != Some("data".as_ref())
        || data
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            != Some(PACKAGE.as_ref())
    {
        return Err("invalid runtime layout");
    }
    let apk = data.join(APK);
    let libs = data.join(LIB_DIR);
    if canonical_env("PENGUDROID_APK").as_deref() != Some(&apk)
        || canonical_env("PENGUDROID_NATIVE_LIB_DIR").as_deref() != Some(&libs)
    {
        return Err("unexpected APK or native library directory");
    }
    let library = libs.join(LIBRARY);
    #[cfg(feature = "memdl")]
    let use_memdl = crate::memdl::enabled();
    #[cfg(not(feature = "memdl"))]
    let use_memdl = false;
    if !use_memdl {
        // glibc opens this pathname after validation. Every path component must
        // be root-owned and non-writable to the guest, ruling out path swaps.
        if !library.ancestors().all(|path| {
            std::fs::symlink_metadata(path).is_ok_and(|meta| {
                !meta.file_type().is_symlink() && meta.uid() == 0 && meta.mode() & 0o022 == 0
            })
        }) {
            return Err("packaged library path is not protected");
        }
    }
    check_digest(&apk, 159_888_171, APK_SHA).map_err(|_| "unexpected APK digest")?;
    check_digest(cache, 673_480, CACHE_SHA).map_err(|_| "unexpected cache library digest")?;
    if !use_memdl {
        check_digest(&library, 673_480, LIBRARY_SHA)
            .map_err(|_| "unexpected packaged library digest")?;
    }
    #[cfg(target_arch = "aarch64")]
    psdk::expect_library(&libs)?;
    mapkit::expect_library(&libs);
    VERIFIED.store(true, std::sync::atomic::Ordering::Release);
    Ok((!use_memdl).then_some(library))
}

// No match leaves normal dlopen semantics alone. A recognized but invalid
// request is rejected rather than being redirected to a different file.
pub(super) fn replacement(path: &[u8]) -> Option<Result<PathBuf, &'static str>> {
    use std::os::unix::ffi::OsStrExt;
    let path = Path::new(std::ffi::OsStr::from_bytes(path));
    if !is_cache_library_name(path) || path.parent()? != cache_dir()? {
        return None;
    }
    match resolve(path) {
        Ok(Some(library)) => Some(Ok(library)),
        Ok(None) => None,
        Err(error) => Some(Err(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_requires_exact_pid_filename() {
        for name in ["xcAKGp1.so", "xcAKGp47.so"] {
            assert!(is_cache_library_name(Path::new(name)));
        }
        for name in [
            "xcAKGp.so",
            "xcAKGp0.so",
            "xcAKGp47.so.bak",
            "xcAKGp-47.so",
            "other.so",
        ] {
            assert!(!is_cache_library_name(Path::new(name)));
        }
        assert!(replacement(b"xcAKGp47.so").is_none());
    }

    #[test]
    fn digest_check_rejects_mismatches_and_symlinks() {
        let dir =
            std::env::temp_dir().join(format!("pengudroid-taxi-digest-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("file");
        std::fs::write(&file, b"abc").unwrap();
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(check_digest(&file, 3, sum).is_ok());
        assert!(check_digest(&file, 2, sum).is_err());
        assert!(check_digest(&file, 3, CACHE_SHA).is_err());
        let link = dir.join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(check_digest(&link, 3, sum).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
