//! Opt-in trace of Android system font I/O. Only font files and their
//! configuration are logged; APK, app data and network traffic are excluded.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::io::{self, Write};
use std::sync::OnceLock;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("PENGUDROID_TRACE_FONT_IO").as_deref() == Some("1".as_ref())
    })
}

fn is_font_path(path: &[u8]) -> bool {
    let roots: &[&[u8]] = &[b"system", b"system_ext", b"product", b"vendor", b"odm"];
    let mut parts = path.rsplit(|&b| b == b'/');
    let Some(name) = parts.next() else {
        return false;
    };
    match (parts.next(), parts.next()) {
        (Some(b"etc"), Some(root)) => {
            roots.contains(&root)
                && matches!(
                    name,
                    b"fonts.xml"
                        | b"font_fallback.xml"
                        | b"fonts_customization.xml"
                        | b"system_fonts.xml"
                        | b"fallback_fonts.xml"
                )
        }
        (Some(b"fonts"), Some(root)) => {
            (roots.contains(&root) || root == b"font")
                && [b".ttf", b".otf", b".ttc", b".otc"]
                    .iter()
                    .any(|ext| name.ends_with(*ext))
        }
        _ => false,
    }
}

unsafe fn font_path(path: *const c_char) -> bool {
    !path.is_null() && is_font_path(CStr::from_ptr(path).to_bytes())
}

unsafe fn with_saved_errno(f: impl FnOnce(c_int)) {
    let errno = libc::__errno_location();
    let saved = *errno;
    f(saved);
    *errno = saved;
}

fn log(args: std::fmt::Arguments<'_>) {
    // Android logging also writes to stderr. Format first so other threads'
    // messages cannot split fields across writes.
    let line = format!("[font-io] {args}\n");
    let _ = io::stderr().lock().write_all(line.as_bytes());
}

pub(crate) unsafe fn fopen(path: *const c_char, mapped: *const c_char, stream: *mut c_void) {
    if !enabled() || !(font_path(path) || font_path(mapped)) {
        return;
    }
    with_saved_errno(|errno| {
        let fd = if stream.is_null() {
            -1
        } else {
            libc::fileno(stream.cast())
        };
        let error = if stream.is_null() { errno } else { 0 };
        log(format_args!(
            "fopen path={:?} mapped={:?} stream={stream:p} fd={fd} errno={error}",
            CStr::from_ptr(path),
            CStr::from_ptr(mapped)
        ));
    });
}

#[no_mangle]
unsafe extern "C" fn __pengudroid_trace_font_open(
    path: *const c_char,
    mapped: *const c_char,
    fd: c_int,
) {
    if !enabled() || !(font_path(path) || font_path(mapped)) {
        return;
    }
    with_saved_errno(|errno| {
        let error = if fd < 0 { errno } else { 0 };
        log(format_args!(
            "open path={:?} mapped={:?} fd={fd} errno={error}",
            CStr::from_ptr(path),
            CStr::from_ptr(mapped)
        ));
    });
}

fn with_font_fd(fd: c_int, f: impl FnOnce(&std::ffi::OsStr, c_int)) {
    if fd < 0 || !enabled() {
        return;
    }
    unsafe {
        with_saved_errno(|errno| {
            if let Ok(path) = std::fs::read_link(format!("/proc/self/fd/{fd}")) {
                use std::os::unix::ffi::OsStrExt;
                if is_font_path(path.as_os_str().as_bytes()) {
                    f(path.as_os_str(), errno);
                }
            }
        });
    }
}

#[cfg(target_arch = "arm")]
pub(crate) fn fstat(fd: c_int, result: c_int, fields: Option<(u32, i64)>) {
    with_font_fd(fd, |path, errno| {
        log(format_args!(
            "fstat path={path:?} fd={fd} rc={result} errno={} guest_mode={:?} guest_size={:?}",
            if result == 0 { 0 } else { errno },
            fields.map(|(mode, _)| mode),
            fields.map(|(_, size)| size)
        ));
    });
}

#[no_mangle]
unsafe extern "C" fn __pengudroid_trace_font_mmap(
    caller: *const c_void,
    mapping: *const c_void,
    len: usize,
    prot: c_int,
    flags: c_int,
    fd: c_int,
    offset: i64,
) {
    with_font_fd(fd, |path, errno| {
        let error = if mapping == libc::MAP_FAILED {
            errno
        } else {
            0
        };
        let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
        let (library, pc) =
            if unsafe { libc::dladdr(caller, &mut info) } != 0 && !info.dli_fname.is_null() {
                let name = unsafe { CStr::from_ptr(info.dli_fname) }.to_bytes();
                (
                    name.rsplit(|&b| b == b'/').next().unwrap_or(name),
                    (caller as usize).wrapping_sub(info.dli_fbase as usize),
                )
            } else {
                (&b"?"[..], caller as usize)
            };
        // Sample the descriptor, not the mapping: a concurrent truncate or
        // an empty file must not cause a SIGBUS in the diagnostic itself.
        let mut bytes = [0u8; 4];
        let n = if offset >= 0 {
            unsafe { libc::pread64(fd, bytes.as_mut_ptr().cast(), bytes.len(), offset) }
        } else {
            -1
        };
        let header = &bytes[..n.max(0) as usize];
        log(format_args!("mmap path={path:?} fd={fd} off={offset} len={len} prot={prot:#x} flags={flags:#x} ret={mapping:p} errno={error} pread={n} header={header:02x?} caller={}+{pc:#x}",
            String::from_utf8_lossy(library)));
    });
}

#[cfg(test)]
mod tests {
    use super::is_font_path;

    #[test]
    fn trace_only_font_files_and_font_configs() {
        for path in [
            "/system/etc/fonts.xml",
            "/product/etc/fonts_customization.xml",
            "/system/fonts/Roboto-Regular.ttf",
            "/opt/app/pkg/data/runtime/android17-arm/system/fonts/NotoSerif-Regular.ttf",
            "/data/fonts/files/not-allowed.ttf",
        ] {
            assert_eq!(
                is_font_path(path.as_bytes()),
                !path.starts_with("/data/"),
                "{path}"
            );
        }
        for path in [
            "/system/etc/permissions.xml",
            "/data/ru.oneme.app/cache/avatar.jpg",
            "/system/fonts/README",
            "",
        ] {
            assert!(!is_font_path(path.as_bytes()), "{path}");
        }
    }
}
