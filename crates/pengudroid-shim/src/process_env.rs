//! Serialize public environment queries and updates in the guest process.
//!
//! Older glibc's getenv walks `environ` without a lock, while setenv/putenv
//! can realloc the pointer array. In a Qt Android guest, an update on the Qt
//! thread can free the array while Android HWUI is reading it on RenderThread.
//! Keep glibc's storage and return values; only add synchronization around
//! the public APIs. This cannot protect direct `environ` access or private
//! libc calls that bypass ELF interposition.

use libc::{c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::RwLock;

static ENV: RwLock<()> = RwLock::new(());

extern "C" {
    static mut environ: *mut *mut c_char;
}

/// A process-lifetime copy for the libc in the isolated host GL namespace.
/// Its getenv cannot participate in the base namespace's interposition. Do
/// not let it retain the base libc's reallocatable pointer array or putenv
/// strings owned by the guest. The caller publishes this before loading EGL.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_copy_environ() -> *mut *mut c_char {
    let _guard = ENV.read().unwrap_or_else(|e| e.into_inner());
    let mut entry = unsafe { environ };
    let mut copy = Vec::new();
    if !entry.is_null() {
        while !unsafe { *entry }.is_null() {
            let value = unsafe { std::ffi::CStr::from_ptr(*entry) };
            copy.push(value.to_owned().into_raw());
            entry = unsafe { entry.add(1) };
        }
    }
    copy.push(ptr::null_mut());
    Box::into_raw(copy.into_boxed_slice()).cast()
}

macro_rules! env_api {
    ($name:ident($($arg:ident: $ty:ty),*) -> $out:ty, $lock:ident, $failure:expr) => {
        #[no_mangle]
        pub unsafe extern "C" fn $name($($arg: $ty),*) -> $out {
            type Host = unsafe extern "C" fn($($ty),*) -> $out;
            static HOST: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
            let mut addr = HOST.load(Ordering::Relaxed);
            if addr.is_null() {
                // Do not hold a lock while resolving. A DSO constructor can
                // call us with the dynamic linker's lock already held.
                let Some(host) = (unsafe {
                    super::dlsym_next::<Host>(concat!(stringify!($name), "\0").as_bytes())
                }) else {
                    unsafe { *libc::__errno_location() = libc::ENOSYS };
                    return $failure;
                };
                addr = host as *mut c_void;
                HOST.store(addr, Ordering::Relaxed);
            }
            let host: Host = unsafe { std::mem::transmute(addr) };
            let _guard = ENV.$lock().unwrap_or_else(|e| e.into_inner());
            unsafe { host($($arg),*) }
        }
    };
}

env_api!(getenv(name: *const c_char) -> *mut c_char, read, std::ptr::null_mut());
env_api!(secure_getenv(name: *const c_char) -> *mut c_char, read, std::ptr::null_mut());
env_api!(setenv(name: *const c_char, value: *const c_char, overwrite: c_int) -> c_int, write, -1);
env_api!(putenv(entry: *mut c_char) -> c_int, write, -1);
env_api!(unsetenv(name: *const c_char) -> c_int, write, -1);
env_api!(clearenv() -> c_int, write, -1);
