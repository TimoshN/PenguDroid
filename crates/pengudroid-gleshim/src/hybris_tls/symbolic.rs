//! Symbol-based separation of Android and Hybris `IPCThreadState` TLS.
//!
//! `gTLS` is private static data, so it cannot be obtained with `dlsym`.
//! The public `IPCThreadState::selfOrNull()` accessor does, however, load its
//! value immediately before calling `pthread_getspecific`. Decode that small
//! architecture-specific instruction sequence from the exported accessor and
//! verify the resulting key against the accessor's actual return value before
//! changing anything. No ELF/build-specific addresses are embedded here.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::clear_legacy_tls_key;
use crate::{cast_fn, sym_ptr};

const SELF: &str = "_ZN7android14IPCThreadState4selfEv";
const SELF_OR_NULL: &str = "_ZN7android14IPCThreadState10selfOrNullEv";
const FIRST_SEPARATE_KEY: u32 = 16;

type IpcSelf = unsafe extern "C" fn() -> *mut c_void;
type KeyCreate = unsafe extern "C" fn(*mut u32, Option<unsafe extern "C" fn(*mut c_void)>) -> c_int;
type GetSpecific = unsafe extern "C" fn(u32) -> *mut c_void;
type SetSpecific = unsafe extern "C" fn(u32, *mut c_void) -> c_int;

static DONE: AtomicBool = AtomicBool::new(false);
static LEGACY_KEY: AtomicU32 = AtomicU32::new(u32::MAX);
static REKEY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Move the guest Android Binder state away from the low key independently
/// allocated by Hybris' Bionic libc. The current thread keeps its existing
/// Android object; the old slot is cleared so Hybris constructs its own,
/// differently-sized hardware::IPCThreadState instead of reinterpreting it.
pub fn rekey() -> Result<(), String> {
    let clear_legacy = || {
        let key = LEGACY_KEY.load(Ordering::Relaxed);
        if key != u32::MAX {
            clear_legacy_tls_key(key);
        }
        Ok(())
    };
    if DONE.load(Ordering::Acquire) {
        return clear_legacy();
    }
    let _guard = REKEY_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if DONE.load(Ordering::Acquire) {
        return clear_legacy();
    }

    // dlsym resolves Android's public ABI, not a file offset. Calling self()
    // also initializes gHaveTLS on accessor variants that otherwise return
    // null before the first Binder call on this thread.
    let self_fn: IpcSelf = sym_ptr(libc::RTLD_DEFAULT, SELF)
        .and_then(cast_fn)
        .ok_or_else(|| format!("{SELF} is not exported"))?;
    let self_or_null: IpcSelf = sym_ptr(libc::RTLD_DEFAULT, SELF_OR_NULL)
        .and_then(cast_fn)
        .ok_or_else(|| format!("{SELF_OR_NULL} is not exported"))?;
    let state = unsafe { self_fn() };
    if state.is_null() || unsafe { self_or_null() } != state {
        return Err("Android IPCThreadState accessors returned inconsistent state".into());
    }

    let key = tls_key_address(self_or_null as *const c_void)
        .ok_or_else(|| "cannot decode gTLS from IPCThreadState::selfOrNull".to_string())?;
    if !is_writable_word(key) {
        return Err(format!(
            "decoded gTLS address {key:p} is not a writable word"
        ));
    }

    let libc_handle =
        unsafe { libc::dlopen(c"libc.so.6".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if libc_handle.is_null() {
        return Err("cannot open host libc.so.6".into());
    }
    let (Some(create), Some(get), Some(set)) = (
        sym_ptr(libc_handle, "pthread_key_create").and_then(cast_fn),
        sym_ptr(libc_handle, "pthread_getspecific").and_then(cast_fn),
        sym_ptr(libc_handle, "pthread_setspecific").and_then(cast_fn),
    ) else {
        return Err("host pthread key functions are unavailable".into());
    };
    let (create, get, set): (KeyCreate, GetSpecific, SetSpecific) = (create, get, set);

    unsafe {
        let old = key.read();
        if old == u32::MAX {
            return Err("Android Binder gTLS is uninitialized".into());
        }
        // The decisive validity check: the decoded static key must name the
        // exact object returned by the exported accessor on this thread.
        if get(old) != state {
            return Err(format!(
                "decoded Binder key {old} does not own accessor state {state:p}"
            ));
        }
        if old >= FIRST_SEPARATE_KEY {
            DONE.store(true, Ordering::Release);
            return Ok(());
        }

        let mut new = 0u32;
        while new < FIRST_SEPARATE_KEY {
            if create(&mut new, None) != 0 {
                return Err("host pthread_key_create failed".into());
            }
        }
        if set(new, state) != 0 {
            return Err("host pthread_setspecific failed for the new Binder key".into());
        }
        key.write(new);
        if self_or_null() != state {
            // Restore a usable accessor before reporting failure. The newly
            // allocated key is intentionally leaked, like the padding keys.
            key.write(old);
            let _ = set(new, std::ptr::null_mut());
            return Err("Android Binder accessor rejected the replacement key".into());
        }

        LEGACY_KEY.store(old, Ordering::Relaxed);
        DONE.store(true, Ordering::Release);
        clear_legacy_tls_key(old);
        if std::env::var_os("PENGUDROID_TRACE_GLESHIM").is_some() {
            eprintln!(
                "[gleshim] separated guest Binder TLS key {old} -> {new} by symbol (state={state:p})"
            );
        }
    }
    Ok(())
}

fn is_writable_word(address: *mut u32) -> bool {
    if address.is_null() || (address as usize) % std::mem::align_of::<u32>() != 0 {
        return false;
    }
    let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
        return false;
    };
    let address = address as usize;
    maps.lines().any(|line| {
        let mut fields = line.split_whitespace();
        let Some(range) = fields.next() else {
            return false;
        };
        let Some(permissions) = fields.next() else {
            return false;
        };
        if !permissions.starts_with("rw") {
            return false;
        }
        let Some((start, end)) = range.split_once('-') else {
            return false;
        };
        let (Ok(start), Ok(end)) = (
            usize::from_str_radix(start, 16),
            usize::from_str_radix(end, 16),
        ) else {
            return false;
        };
        start <= address && address.saturating_add(std::mem::size_of::<u32>()) <= end
    })
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
fn tls_key_address(_accessor: *const c_void) -> Option<*mut u32> {
    None
}

#[cfg(target_arch = "aarch64")]
fn tls_key_address(accessor: *const c_void) -> Option<*mut u32> {
    decode_aarch64(accessor as usize, |address| {
        Some(unsafe { std::ptr::read_unaligned(address as *const u32) })
    })
    .map(|address| address as *mut u32)
}

#[cfg(any(target_arch = "aarch64", test))]
fn decode_aarch64(pc: usize, read: impl Fn(usize) -> Option<u32>) -> Option<usize> {
    // Accessors can have an early `ret` for !gHaveTLS, so inspect the whole
    // short leaf function rather than stopping at that first return.
    for index in 0..16usize {
        let instruction_pc = pc.checked_add(index * 4)?;
        let instruction = read(instruction_pc)?;
        // ldr w0, [x8, #imm12 * 4]
        if instruction & 0xffc0_03e0 != 0xb940_0100 {
            continue;
        }
        let immediate = ((instruction >> 10) & 0xfff) as usize * 4;
        // Compilers emit either adrp x8;ldr or adrp;add x8,x8;ldr.
        // Accept both, resolving the address from the exported symbol's PC.
        for base_index in (0..index).rev().take(2) {
            let base_pc = pc + base_index * 4;
            let base = read(base_pc)?;
            let Some(mut address) = aarch64_adr_address(base_pc, base, 8) else {
                continue;
            };
            if base_index + 1 < index {
                let add = read(base_pc + 4)?;
                // add x8, x8, #imm12{, lsl #12}
                if add & 0x8000_0000 == 0 || add & 0x7f00_03ff != 0x1100_0108 {
                    continue;
                }
                let value = ((add >> 10) & 0xfff) as usize;
                address =
                    address.checked_add(value << if (add >> 22) & 1 != 0 { 12 } else { 0 })?;
            }
            return address.checked_add(immediate);
        }
    }
    None
}

#[cfg(any(target_arch = "aarch64", test))]
fn aarch64_adr_address(pc: usize, instruction: u32, register: u32) -> Option<usize> {
    let kind = instruction & 0x9f00_001f;
    if kind != (0x9000_0000 | register) && kind != (0x1000_0000 | register) {
        return None;
    }
    let immediate = ((instruction >> 3) & 0x001f_fffc) | ((instruction >> 29) & 3);
    let signed = ((immediate << 11) as i32) >> 11;
    let base = if instruction & 0x8000_0000 != 0 {
        pc & !0xfff
    } else {
        pc
    };
    let displacement = if instruction & 0x8000_0000 != 0 {
        (signed as i128) << 12
    } else {
        signed as i128
    };
    let address = base as i128 + displacement;
    (address >= 0 && address <= usize::MAX as i128).then_some(address as usize)
}

#[cfg(target_arch = "arm")]
fn tls_key_address(accessor: *const c_void) -> Option<*mut u32> {
    // dlsym marks a Thumb function with bit zero; instruction addresses do not
    // include it.
    decode_thumb(
        (accessor as usize) & !1,
        |address| Some(unsafe { std::ptr::read_unaligned(address as *const u16) }),
        |address| Some(unsafe { std::ptr::read_unaligned(address as *const u32) }),
    )
    .map(|address| address as *mut u32)
}

#[cfg(any(target_arch = "arm", test))]
fn decode_thumb(
    pc: usize,
    read16: impl Fn(usize) -> Option<u16>,
    read32: impl Fn(usize) -> Option<u32>,
) -> Option<usize> {
    // The accessor uses ldr r0,=offset; add r0,pc; ldr r0,[r0].
    for index in 0..24usize {
        let instruction_pc = pc.checked_add(index * 2)?;
        let load = read16(instruction_pc)?;
        if load & 0xf800 != 0x4800 {
            // ldr r0, [pc, #imm8 * 4]
            continue;
        }
        let add_pc = instruction_pc + 2;
        let add = read16(add_pc)?;
        let dereference = read16(add_pc + 2)?;
        if add != 0x4478 || dereference != 0x6800 {
            // add r0,pc; ldr r0,[r0]
            continue;
        }
        // LDR-literal aligns PC; ADD high-register uses the unaligned PC+4.
        let literal = ((instruction_pc + 4) & !3) + ((load & 0xff) as usize * 4);
        let displacement = read32(literal)? as i32;
        let target = (add_pc + 4) as i128 + displacement as i128;
        if target < 0 || target > usize::MAX as i128 {
            return None;
        }
        return Some(target as usize);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_guest(words: &[u32], pc: usize) -> Option<usize> {
        decode_aarch64(pc, |address| {
            let index = address.checked_sub(pc)? / 4;
            words.get(index).copied()
        })
    }

    #[test]
    fn decodes_android_17_guest_accessor() {
        // Android 17 libbinder: adrp x8; ldr w0,[x8,#664].
        let words = [
            0xd503_201f,
            0x1023_94c8,
            0x08df_fd08,
            0x7100_051f,
            0x5400_0081,
            0xf000_0228,
            0xb942_9900,
            0x1400_be1c,
            0xaa1f_03e0,
            0xd65f_03c0,
        ];
        assert_eq!(decode_guest(&words, 0xa1044), Some(0xe8298));
    }

    #[test]
    fn decodes_two_different_hybris_accessors() {
        // Dialog-S Hybris.
        let dialog = [
            0xa9bf_7bfd,
            0x9100_03fd,
            0xb000_00e8,
            0x9133_4108,
            0x08df_fd08,
            0x3700_0088,
            0xaa1f_03e0,
            0xa8c1_7bfd,
            0xd65f_03c0,
            0xb000_00e8,
            0xb94c_9d00,
            0x9400_3f85,
        ];
        assert_eq!(decode_guest(&dialog, 0x88ca0), Some(0xa5c9c));
        // TrustPhone T1 / MT6771 Hybris: different addresses, same public ABI.
        let trust = [
            0x9000_00e8,
            0x9137_0108,
            0x08df_fd08,
            0x3700_0068,
            0xaa1f_03e0,
            0xd65f_03c0,
            0x9000_00e8,
            0xb94d_8d00,
            0x1400_3e90,
        ];
        assert_eq!(decode_guest(&trust, 0x85de0), Some(0xa1d8c));
    }

    #[test]
    fn rejects_an_unrelated_aarch64_accessor() {
        assert_eq!(decode_guest(&[0xd65f_03c0; 16], 0x1000), None);
    }

    #[test]
    fn decodes_thumb_guest_accessor() {
        let words = [
            0x4806, 0x4478, 0xe8d0, 0x0f8f, 0x2801, 0xbf1c, 0x2000, 0x4770, 0x4803, 0x4478, 0x6800,
            0xf023, 0xb859, 0xbf00,
        ];
        let pc = 0x5b47c;
        let result = decode_thumb(
            pc,
            |address| words.get((address.checked_sub(pc)?) / 2).copied(),
            |address| (address == 0x5b49c).then_some(0x0002_fb1a),
        );
        assert_eq!(result, Some(0x8afac));
    }
}
