//! Linux/Hybris TLS separation, with independent architecture backends.
//!
//! The dispatch in this file contains no ELF offsets. Each backend validates
//! its own mapped instructions before changing a library's gTLS key.

#[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
use std::ffi::{c_int, c_void};

#[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
use super::{cast_fn, sym_ptr};

#[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
#[path = "hybris_tls/symbolic.rs"]
mod symbolic;

#[cfg(target_arch = "aarch64")]
#[path = "hybris_tls/aarch64.rs"]
mod imp;

#[cfg(any(target_arch = "arm", test))]
#[cfg_attr(not(target_arch = "arm"), allow(dead_code))]
#[path = "hybris_tls/arm.rs"]
mod arm;

#[cfg(target_arch = "arm")]
use arm as imp;

// Ask the actual preload, not just the environment: old packages may have an
// older shim. A private Android key must never be passed to host pthread APIs.
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
fn legacy_rekey_disabled() -> bool {
    static ISOLATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let isolated = *ISOLATED.get_or_init(|| {
        type Probe = unsafe extern "C" fn() -> c_int;
        let active = sym_ptr(libc::RTLD_DEFAULT, "__pengudroid_guest_tls_isolated")
            .and_then(cast_fn::<Probe>)
            .is_some_and(|probe| unsafe { probe() != 0 });
        if active {
            eprintln!("[gleshim] isolated guest pthread TLS; skipping Binder/HIDL/EGL rekey");
        }
        active
    });
    isolated || std::env::var_os("PENGUDROID_HYBRIS_DISABLE_REKEY").is_some()
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
pub fn rekey_linux_binder() {
    if legacy_rekey_disabled() {
        return;
    }
    if let Err(error) = symbolic::rekey() {
        eprintln!("[gleshim] symbolic guest Binder TLS separation failed: {error}");
    }
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
pub fn rekey_egl() {
    if legacy_rekey_disabled() {
        return;
    }
    imp::rekey_egl();
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
pub fn rekey_gralloc() {
    if legacy_rekey_disabled() {
        return;
    }
    if super::hybris_host() {
        imp::rekey_hybris_hidl();
    }
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
pub fn rekey_gralloc() {}

/// Require a single mapping covering the complete access, not just its start.
#[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
fn has_mapping(
    maps: &str,
    address: usize,
    size: usize,
    permissions: &str,
    path: Option<&str>,
) -> bool {
    let Some(limit) = address.checked_add(size) else {
        return false;
    };
    maps.lines().any(|line| {
        let mut fields = line.split_whitespace();
        let Some((start, end)) = fields.next().and_then(|range| range.split_once('-')) else {
            return false;
        };
        fields.next().is_some_and(|p| p.starts_with(permissions))
            && path.is_none_or(|name| fields.nth(3) == Some(name))
            && usize::from_str_radix(start, 16).is_ok_and(|addr| addr <= address)
            && usize::from_str_radix(end, 16).is_ok_and(|addr| addr >= limit)
    })
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
fn is_writable_word(maps: &str, address: *mut u32) -> bool {
    !address.is_null()
        && address.is_aligned()
        && has_mapping(
            maps,
            address as usize,
            std::mem::size_of::<u32>(),
            "rw",
            None,
        )
}

#[test]
fn tls_word_requires_an_aligned_writable_range() {
    let maps = "1000-2000 r--p 00000000 08:01 123 /lib.so\n2000-3000 rw-p 00000000 00:00 0";
    assert!(is_writable_word(maps, 0x2ffc as *mut u32));
    for address in [0x1000, 0x2002, 0x3000] {
        assert!(!is_writable_word(maps, address as *mut u32));
    }
}

/// Clear a legacy key through the host pthread implementation. Bionic and
/// glibc key values are not interchangeable, so architecture backends validate
/// their ELF and gTLS layouts before reaching here.
#[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
fn clear_legacy_tls_key(old: u32) {
    thread_local! { static CLEARED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    CLEARED.with(|cleared| {
        if cleared.get() {
            return;
        }
        type SetSpecific = unsafe extern "C" fn(u32, *mut c_void) -> c_int;
        let handle = unsafe { libc::dlopen(c"libc.so.6".as_ptr(), libc::RTLD_NOW) };
        if let Some(clear) = sym_ptr(handle, "pthread_setspecific").and_then(cast_fn) {
            let clear: SetSpecific = clear;
            let _ = unsafe { clear(old, std::ptr::null_mut()) };
        }
        cleared.set(true);
    });
}
