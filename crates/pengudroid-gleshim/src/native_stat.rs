//! Native graphics metadata must never bind to the guest Bionic stat ABI.
//! In the ART preload topology the global fstat writes 104 bytes on ARM32,
//! while libc::stat in this (glibc) crate occupies only 88 bytes.
use std::sync::OnceLock;

type Fstat = unsafe extern "C" fn(libc::c_int, *mut libc::stat) -> libc::c_int;

pub(crate) unsafe fn fstat(fd: libc::c_int, out: &mut libc::stat) -> bool {
    static NATIVE: OnceLock<Option<Fstat>> = OnceLock::new();
    let function = NATIVE.get_or_init(|| {
        // Explicit native-libc handle, NOT RTLD_DEFAULT or libc.so (the latter
        // is the Android compatibility alias in the guest library path).
        let handle = libc::dlopen(c"libc.so.6".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if handle.is_null() {
            return None;
        }
        let symbol = libc::dlsym(handle, c"fstat".as_ptr());
        if symbol.is_null() {
            return None;
        }
        // Native libc is a process-lifetime dependency. Retain the handle.
        Some(std::mem::transmute::<*mut libc::c_void, Fstat>(symbol))
    });
    function.is_some_and(|call| call(fd, out) == 0)
}

/// Private signed-diagnostic entry: exercises the exact graphics helper with
/// canaries under the real guest preload, without constructing an EGL context.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_check_native_fd_stat(fd: libc::c_int, expected: u64) -> i32 {
    #[repr(C)]
    struct Guarded {
        stat: libc::stat,
        canary: [u64; 4],
    }
    let mut guarded = Guarded {
        stat: std::mem::zeroed(),
        canary: [0x9dab31e748c2506f; 4],
    };
    if !fstat(fd, &mut guarded.stat) {
        return 1;
    }
    if guarded.canary != [0x9dab31e748c2506f; 4] {
        return 2;
    }
    if guarded.stat.st_size < 0 || guarded.stat.st_size as u64 != expected {
        return 3;
    }
    0
}

#[cfg(test)]
mod tests {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    #[test]
    fn native_fd_metadata_preserves_canaries_and_checks_size() {
        unsafe {
            let fd = libc::memfd_create(c"video-stat-test".as_ptr(), libc::MFD_CLOEXEC);
            assert!(fd >= 0);
            let fd = OwnedFd::from_raw_fd(fd);
            assert_eq!(libc::ftruncate(fd.as_raw_fd(), 320 * 135 * 4), 0);
            assert_eq!(
                super::__pengudroid_check_native_fd_stat(fd.as_raw_fd(), 320 * 135 * 4),
                0
            );
            assert_ne!(
                super::__pengudroid_check_native_fd_stat(fd.as_raw_fd(), 1),
                0
            );
            assert_ne!(super::__pengudroid_check_native_fd_stat(-1, 0), 0);
        }
    }
}
