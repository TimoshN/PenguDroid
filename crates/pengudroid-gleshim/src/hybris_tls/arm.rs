//! ARMv7 Android 17 / Aurora Hybris TLS layout.
//!
//! Offsets, allocation sizes and Thumb signatures were derived independently
//! from the ARM ELFs. None of the AArch64 backend's layout is reused.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};

use super::clear_legacy_tls_key;
use crate::{cast_fn, elf_base_in_maps, sym_ptr};

const HIDL: &str = "/usr/libexec/droid-hybris/system/lib/libhidlbase.so";

#[derive(Clone, Copy)]
struct HidlLayout {
    self_offset: usize,
    get_key_offset: usize,
    literal_offset: usize,
    literal_value: u32,
    allocation_offset: usize,
    allocation_value: u16,
    object_size: usize,
}

// Each entry is a different Aurora Hybris ELF. For both, get_key_offset
// denotes `ldr r0, [pc, #32]; add r0, pc; ldr r0, [r0]` and the literal
// resolves to gTLS. The allocation instruction is mov.w r0, #size.
const LAYOUTS: [HidlLayout; 2] = [
    // Aurora 5.2, build-id 1e1fe142b7bef4a7232f134b94f12888.
    HidlLayout {
        self_offset: 0x5f8c8,
        get_key_offset: 0x5f940,
        literal_offset: 0x5f964,
        literal_value: 0x0001_340e,
        allocation_offset: 0x5f94e,
        allocation_value: 0x7086,
        object_size: 268,
    },
    // Aurora 5.1.5.105, build-id 2dc509b9a4e68db41049351ffac67f05.
    HidlLayout {
        self_offset: 0x5c6d0,
        get_key_offset: 0x5c742,
        literal_offset: 0x5c764,
        literal_value: 0x0001_29f4,
        allocation_offset: 0x5c750,
        allocation_value: 0x7088,
        object_size: 272,
    },
];

impl HidlLayout {
    // Thumb ADD uses PC+4 at get_key_offset + 2, not the aligned PC of LDR.
    fn key_offset(self) -> usize {
        self.get_key_offset + 2 + 4 + self.literal_value as usize
    }

    fn has_mapped_code(self, maps: &str, base: usize) -> bool {
        // Check the entire function through the literal pool *before* probing
        // any instruction. A smaller Hybris build can end before self_offset.
        let Some(first) = base.checked_add(self.self_offset) else {
            return false;
        };
        let size = self.literal_offset + 4 - self.self_offset;
        super::has_mapping(maps, first, size, "r-x", Some(HIDL))
    }
}

fn clear_legacy_hybris_hidl_key(old: u32) {
    clear_legacy_tls_key(old);
}

/// Aurora ARMv7 Hybris HIDL. Supported layouts are selected by instructions
/// and literal values, never by device name alone.
pub fn rekey_hybris_hidl() {
    static UNKNOWN_LAYOUT: std::sync::Once = std::sync::Once::new();
    if UNKNOWN_LAYOUT.is_completed() {
        return;
    }
    static DONE: AtomicBool = AtomicBool::new(false);
    static LEGACY_KEY: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(2);
    if DONE.load(Ordering::Relaxed) {
        clear_legacy_hybris_hidl_key(LEGACY_KEY.load(Ordering::Relaxed));
        return;
    }
    unsafe {
        let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
            return;
        };
        let Some(base) = elf_base_in_maps(&maps, HIDL) else {
            if std::env::var_os("PENGUDROID_TRACE_GLESHIM").is_some() {
                eprintln!("[gleshim] ARM Hybris libhidlbase mapping is absent for TLS separation");
            }
            return;
        };
        let read16 = |offset| std::ptr::read_unaligned((base + offset) as *const u16);
        let layout = LAYOUTS.iter().copied().find(|layout| {
            layout.has_mapped_code(&maps, base)
                && read16(layout.self_offset) == 0xb5b0
                && read16(layout.get_key_offset) == 0x4808
                && read16(layout.get_key_offset + 2) == 0x4478
                && read16(layout.get_key_offset + 4) == 0x6800
                && read16(layout.allocation_offset) == 0xf44f
                && read16(layout.allocation_offset + 2) == layout.allocation_value
                && std::ptr::read_unaligned((base + layout.literal_offset) as *const u32)
                    == layout.literal_value
        });
        let Some(layout) = layout else {
            UNKNOWN_LAYOUT.call_once(|| {
                eprintln!(
                    "[gleshim] unknown ARM Hybris libhidlbase layout; skipping HIDL TLS rekey"
                );
            });
            return;
        };
        let Some(address) = base.checked_add(layout.key_offset()) else {
            return;
        };
        let key = address as *mut u32;
        if !super::is_writable_word(&maps, key) {
            return;
        }
        type KeyCreate =
            unsafe extern "C" fn(*mut u32, Option<unsafe extern "C" fn(*mut c_void)>) -> c_int;
        type SetSpecific = unsafe extern "C" fn(u32, *mut c_void) -> c_int;
        let handle = libc::dlopen(c"libc.so.6".as_ptr(), libc::RTLD_NOW);
        if handle.is_null() {
            return;
        }
        let (Some(create), Some(set)) = (
            sym_ptr(handle, "pthread_key_create").and_then(cast_fn),
            sym_ptr(handle, "pthread_setspecific").and_then(cast_fn),
        ) else {
            return;
        };
        let (create, set): (KeyCreate, SetSpecific) = (create, set);
        // Initialize gTLS before replacing it. Thumb function pointers carry
        // bit zero; the mapped base and instruction offset do not include it.
        type IpcSelf = unsafe extern "C" fn() -> *mut c_void;
        let self_fn: IpcSelf = std::mem::transmute(base + layout.self_offset + 1);
        let _ = self_fn();
        let old = *key;
        if old == u32::MAX {
            return;
        }
        if old >= 16 {
            DONE.store(true, Ordering::Relaxed);
            return;
        }
        let mut new = 0u32;
        while new < 16 {
            if create(&mut new, None) != 0 {
                return;
            }
        }
        // Do not migrate a 264-byte guest android::IPCThreadState as the
        // 268-byte hardware::IPCThreadState. Construct fresh HIDL state.
        let _ = set(old, std::ptr::null_mut());
        *key = new;
        LEGACY_KEY.store(old, Ordering::Relaxed);
        clear_legacy_hybris_hidl_key(old);
        DONE.store(true, Ordering::Relaxed);
        if std::env::var_os("PENGUDROID_TRACE_GLESHIM").is_some() {
            eprintln!(
                "[gleshim] separated ARM Hybris HIDL TLS key {old} -> {new} (state_size={})",
                layout.object_size
            );
        }
    }
}

#[cfg(target_arch = "arm")]
pub fn rekey_egl() {
    super::rekey_linux_binder();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shorter_hybris_skips_the_first_probe_but_allows_the_second() {
        let base = 0xb8d70000;
        let maps = format!(
            "b8d70000-b8d80000 r--p 00000000 08:01 123 {HIDL}\n\
             b8d80000-b8dce000 r-xp 00010000 08:01 123 {HIDL}\n\
             b8dce000-b8dd0000 r-xp 00000000 08:01 456 /other.so"
        );
        assert_eq!(elf_base_in_maps(&maps, HIDL), Some(base));
        assert!(!LAYOUTS[0].has_mapped_code(&maps, base));
        assert!(LAYOUTS[1].has_mapped_code(&maps, base));
    }

    #[test]
    fn requires_readable_executable_code_through_the_whole_literal() {
        let maps = format!("10000-6f968 r-xp 00000000 08:01 123 {HIDL}");
        assert!(LAYOUTS[0].has_mapped_code(&maps, 0x10000));
        for bad in ["--xp", "r--p", "rw-p"] {
            assert!(!LAYOUTS[0].has_mapped_code(&maps.replace("r-xp", bad), 0x10000));
        }
        assert!(!LAYOUTS[0].has_mapped_code(&maps.replace("6f968", "6f967"), 0x10000));
        assert!(!LAYOUTS[0].has_mapped_code(&maps, usize::MAX - 1));
    }

    #[test]
    fn thumb_literals_resolve_to_aligned_tls_words() {
        assert_eq!(LAYOUTS[0].key_offset(), 0x72d54);
        assert_eq!(LAYOUTS[1].key_offset(), 0x6f13c);
    }
}
