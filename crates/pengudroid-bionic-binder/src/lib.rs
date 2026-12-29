//! Reuse the hosted Binder driver inside the Bionic process. This library
//! contains no glibc ABI translation and never opens a device Binder driver.
#![cfg(target_os = "android")]

use std::ffi::CString;
use std::io;
use std::os::fd::RawFd;

#[path = "../../pengudroid-shim/src/audiofocus.rs"]
mod audiofocus;
#[path = "../../pengudroid-shim/src/binder.rs"]
mod binder;
#[path = "../../pengudroid-shim/src/clipboard.rs"]
mod clipboard;
#[path = "../../pengudroid-shim/src/host_surface.rs"]
mod host_surface;
#[path = "../../pengudroid-shim/src/mediasession.rs"]
mod mediasession;
#[path = "../../pengudroid-shim/src/virtual_input.rs"]
mod virtual_input;

#[path = "../../pengudroid-cli/src/compat.rs"]
mod compat;

/// Return the count on a sizing call, or copy into caller-owned storage.
///
/// # Safety
/// Non-null output must point to capacity writable int64_t elements.
#[no_mangle]
pub unsafe extern "C" fn pd_compat_changes(target: u32, output: *mut i64, capacity: usize) -> i32 {
    let Some(root) = std::env::var_os("ANDROID_ROOT") else {
        return -1;
    };
    let path = std::path::Path::new(&root).join("policy");
    let Ok(values) = compat::disabled_changes(&path, target) else {
        return -1;
    };
    if !output.is_null() {
        if capacity < values.len() {
            return -1;
        }
        std::ptr::copy_nonoverlapping(values.as_ptr(), output, values.len());
    }
    values.len() as i32
}

fn get_prop(key: &str) -> Option<String> {
    let name = CString::new(key).ok()?;
    let mut value = [0u8; 92];
    let len = unsafe { libc::__system_property_get(name.as_ptr(), value.as_mut_ptr().cast()) };
    (len > 0).then(|| String::from_utf8_lossy(&value[..len as usize]).into_owned())
}

fn create_ashmem(name: &str, size: usize) -> io::Result<RawFd> {
    let name = CString::new(name)?;
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::ftruncate(fd, size as libc::off_t) } != 0 {
        let e = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e);
    }
    Ok(fd)
}

mod android_native {
    pub fn surface_size() -> (i32, i32) {
        (0, 0) // no Surface has been attached
    }
}

// There is no host Codec2 service in the standalone process.
mod codec2 {
    pub fn available() -> bool {
        false
    }
    pub fn dispatch(_: u32, _: &[u8], _: &[u64]) -> Option<(Vec<u8>, Vec<u64>)> {
        None
    }
}

mod rootfs {
    pub unsafe fn next<T: Copy>(symbol: &'static [u8]) -> Option<T> {
        let ptr = libc::dlsym(libc::RTLD_NEXT, symbol.as_ptr().cast());
        (!ptr.is_null()).then(|| std::mem::transmute_copy(&ptr))
    }
}
