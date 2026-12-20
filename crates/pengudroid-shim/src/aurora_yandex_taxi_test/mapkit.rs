//! MapKit lazily reads Build.DEVICE on first tile processing. Its background
//! queue may synchronously request that read from a thread which is already
//! waiting for the queue in setMapStyle or onStop. Run the SDK's own cached
//! query before starting the pool. Do not patch the library or its locks.

use std::ffi::{c_void, CStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

const LIBRARY: &str = "libmaps-mobile.so";
const SHA: &str = "edcdeefe6863f769effbcbd4e1eddf5cafa360431c5bf497107dc0088f990804";
const SIZE: u64 = 47_616_088;
const POOL_ENTRY: usize = 0x1167ac0;
const DEVICE_QUERY: usize = 0x15734d4;
static EXPECTED: OnceLock<PathBuf> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);

pub(super) fn expect_library(dir: &Path) {
    let path = dir.join(LIBRARY);
    if super::check_digest(&path, SIZE, SHA).is_ok() {
        let _ = EXPECTED.set(path);
    }
}

fn matches(expected: &Path, loaded: &Path, base: usize, entry: usize) -> bool {
    base != 0 && entry.checked_sub(base) == Some(POOL_ENTRY) && loaded == expected
}

/// Only called on the thread creating a Bionic pthread. The installed APK
/// path, digest and pool entry must all match the known AArch64 build.
pub(crate) unsafe fn before_create(start: unsafe extern "C" fn(*mut c_void) -> *mut c_void) {
    if STARTED.load(Ordering::Acquire) || start as usize & 4095 != POOL_ENTRY & 4095 {
        return;
    }
    let Some(expected) = EXPECTED.get() else {
        return;
    };
    let mut info: libc::Dl_info = std::mem::zeroed();
    if libc::dladdr(start as *const c_void, &mut info) == 0 || info.dli_fname.is_null() {
        return;
    }
    let file = std::ffi::OsStr::from_bytes(CStr::from_ptr(info.dli_fname).to_bytes());
    let Ok(path) = Path::new(file).canonicalize() else {
        return;
    };
    let base = info.dli_fbase as usize;
    if !matches(expected, &path, base, start as usize) {
        return;
    }
    let vm = crate::created_java_vm();
    if vm.is_null() {
        return;
    }
    let table = *(vm as *const *const *mut c_void);
    let get_env: unsafe extern "C" fn(*mut c_void, *mut *mut c_void, i32) -> i32 =
        std::mem::transmute(*table.add(6));
    let mut env = std::ptr::null_mut();
    if get_env(vm, &mut env, 0x0001_0006) != 0 || env.is_null() {
        return;
    }
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    // SAFETY: the exact binary above has a no-argument device predicate
    // at this text RVA. Its internal static caches the real Android value.
    // Ignore the result; the SDK itself decides how to use it.
    let query: unsafe extern "C" fn() -> i32 = std::mem::transmute(base + DEVICE_QUERY);
    query();
    eprintln!("[pengudroid] MapKit device query warmed before worker startup");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_exact_pool_entry_and_verified_library() {
        let path = Path::new("/package/lib/libmaps-mobile.so");
        let base = 0x80000000;
        assert!(matches(path, path, base, base + POOL_ENTRY));
        assert!(!matches(path, path, base, base + POOL_ENTRY + 4));
        assert!(!matches(
            path,
            Path::new("/other/libmaps-mobile.so"),
            base,
            base + POOL_ENTRY
        ));
        assert!(!matches(path, path, base, POOL_ENTRY));
    }
}
