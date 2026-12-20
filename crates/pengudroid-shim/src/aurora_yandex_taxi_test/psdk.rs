//! Narrow AArch64 compatibility for the bundled PSDK's unpacked Bionic `vfork`.
//!
//! PSDK 5.98.6 unpacks the Android 10 `vfork.S` prologue into an anonymous
//! executable page. Its third instruction loads Bionic TLS_SLOT_THREAD_ID from
//! TPIDR_EL0+8 and the fourth clears pthread_internal_t::cached_pid at +20.
//! On glibc, TPIDR_EL0+8 is the DTV pointer, not a Bionic pthread record. The
//! PenguDroid guest getpid path already uses glibc and has no cached PID, so
//! that one store has no guest-visible state to invalidate.

#[cfg(target_arch = "aarch64")]
use std::ffi::{c_int, c_void, CStr};
#[cfg(target_arch = "aarch64")]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const PSDK: &str = "libpsdk.so";
const PSDK_SHA: &str = "cea53726d77d08a5bd4961bb1e5ae9a08d2df2df6a8326f816ff83b255555b33";
const PSDK_SIZE: u64 = 5_477_656;

#[cfg(target_arch = "aarch64")]
static ENABLED: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static RECOVERIES: AtomicUsize = AtomicUsize::new(0);

// Exact unpacked Bionic vfork prologue observed at the faulting PC. The first
// instruction is an additional argument save in this PSDK unpacker; the next
// three match Android 10 arch-arm64/bionic/vfork.S.
const PROLOGUE: [u32; 4] = [0xaa0003e5, 0xd53bd040, 0xf9400400, 0xb900141f];
const CALLER_VFORK_CALL: u32 = 0xd63f0340; // blr x26
const CALLER_RETURN_OFFSET: u64 = 0x4caf30;

#[cfg(target_arch = "aarch64")]
pub(super) fn expect_library(dir: &std::path::Path) -> Result<(), &'static str> {
    let path = dir.join(PSDK);
    super::check_digest(&path, PSDK_SIZE, PSDK_SHA).map_err(|_| "unexpected libpsdk.so digest")?;
    ENABLED.store(true, Ordering::Release);
    Ok(())
}

fn matches(prologue: [u32; 4], caller: u32, fault: usize, thread: u64, return_offset: u64) -> bool {
    fault == 0x14
        && thread == 0
        && return_offset == CALLER_RETURN_OFFSET
        && prologue == PROLOGUE
        && caller == CALLER_VFORK_CALL
}

/// Emulate only the obsolete cached-PID invalidation and resume at the raw
/// clone setup. No host TCB word is read or written. Every other fault follows
/// ART's normal signal chain unchanged.
#[cfg(target_arch = "aarch64")]
pub(crate) unsafe fn recover_vfork(sig: c_int, info: *mut c_void, ctx: *mut c_void) -> bool {
    if sig != libc::SIGSEGV || !ENABLED.load(Ordering::Acquire) || info.is_null() || ctx.is_null() {
        return false;
    }
    let fault = &*(info as *const libc::siginfo_t);
    // Linux siginfo.h: SEGV_MAPERR, address not mapped to an object.
    if fault.si_code != 1 {
        return false;
    }
    let uc = &mut *(ctx as *mut libc::ucontext_t);
    let mc = &mut uc.uc_mcontext;
    let pc = mc.pc;
    if pc < 12 || pc != mc.regs[26].wrapping_add(12) {
        return false;
    }
    let prologue = [
        std::ptr::read_volatile((pc - 12) as *const u32),
        std::ptr::read_volatile((pc - 8) as *const u32),
        std::ptr::read_volatile((pc - 4) as *const u32),
        std::ptr::read_volatile(pc as *const u32),
    ];
    let mut symbol: libc::Dl_info = std::mem::zeroed();
    if libc::dladdr(mc.regs[30] as *const c_void, &mut symbol) == 0
        || symbol.dli_fbase.is_null()
        || symbol.dli_fname.is_null()
        || !CStr::from_ptr(symbol.dli_fname).to_bytes().ends_with(b"/libpsdk.so")
    {
        return false;
    }
    let return_offset = mc.regs[30].wrapping_sub(symbol.dli_fbase as u64);
    let caller = std::ptr::read_volatile((mc.regs[30] - 4) as *const u32);
    if !matches(
        prologue,
        caller,
        fault.si_addr() as usize,
        mc.regs[0],
        return_offset,
    ) {
        return false;
    }

    mc.pc = pc + 4;
    if RECOVERIES.fetch_add(1, Ordering::AcqRel) < 4 {
        const MESSAGE: &[u8] = b"[yandex-go] PSDK vfork: ignored Bionic cached_pid reset; guest getpid uses glibc\n";
        libc::write(2, MESSAGE.as_ptr().cast(), MESSAGE.len());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_requires_the_exact_vfork_and_psdk_caller() {
        assert!(matches(PROLOGUE, CALLER_VFORK_CALL, 0x14, 0, CALLER_RETURN_OFFSET));
        assert!(!matches([0; 4], CALLER_VFORK_CALL, 0x14, 0, CALLER_RETURN_OFFSET));
        assert!(!matches(PROLOGUE, 0, 0x14, 0, CALLER_RETURN_OFFSET));
        assert!(!matches(PROLOGUE, CALLER_VFORK_CALL, 0, 0, CALLER_RETURN_OFFSET));
        assert!(!matches(PROLOGUE, CALLER_VFORK_CALL, 0x14, 1, CALLER_RETURN_OFFSET));
        assert!(!matches(PROLOGUE, CALLER_VFORK_CALL, 0x14, 0, 0));
    }
}
