//! Defer a guest SIGPWR only while a shim pthread side table is locked.
//!
//! Some guest runtimes use SIGPWR for stop-the-world GC. If a target is
//! parked while holding a side-table lock, the collector cannot use *any*
//! guest mutex/condvar in that table, even on a different guest object.

use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

static GUEST_SIGPWR: AtomicBool = AtomicBool::new(false);
const SIGPWR_BIT: u64 = 1 << (libc::SIGPWR - 1);

pub(crate) fn prepare_guest_handler(signal: libc::c_int, action: &libc::sigaction) {
    if signal == libc::SIGPWR
        && action.sa_sigaction != libc::SIG_DFL
        && action.sa_sigaction != libc::SIG_IGN
        && !GUEST_SIGPWR.swap(true, Ordering::AcqRel)
    {
        // Arm before installing the guest handler. Leave it armed even if
        // the handler is later replaced: delivery could already be pending.
        const MESSAGE: &[u8] = b"[pthread-sync] deferring guest SIGPWR during side-table access\n";
        unsafe { libc::write(libc::STDERR_FILENO, MESSAGE.as_ptr().cast(), MESSAGE.len()) };
    }
}

/// The kernel ARM/AArch64 sigset is 64 bits, unlike glibc's sigset_t.
/// Don't resolve a libc symbol (or enter our Bionic sigmask wrapper) here.
fn kernel_sigmask(how: libc::c_int, mask: *const u64, old: *mut u64) -> bool {
    unsafe { libc::syscall(libc::SYS_rt_sigprocmask, how, mask, old, size_of::<u64>()) == 0 }
}

pub(super) struct DeferSuspendSignal(bool);

impl DeferSuspendSignal {
    pub(super) fn acquire() -> Self {
        if !GUEST_SIGPWR.load(Ordering::Acquire) {
            return Self(false);
        }
        let mut old = 0;
        let blocked = kernel_sigmask(libc::SIG_BLOCK, &SIGPWR_BIT, &mut old);
        Self(blocked && old & SIGPWR_BIT == 0)
    }
}

impl Drop for DeferSuspendSignal {
    fn drop(&mut self) {
        if self.0 {
            // Restore only the bit we changed. An already-blocked SIGPWR
            // (including in a nested section or handler) stays blocked.
            kernel_sigmask(libc::SIG_UNBLOCK, &SIGPWR_BIT, ptr::null_mut());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dlsym_next, sigaction, sigaction_from_glibc, BionicSigAction, RealSigaction};
    use std::sync::atomic::AtomicU32;

    static DELIVERED: AtomicU32 = AtomicU32::new(0);

    extern "C" fn on_signal(_: libc::c_int) {
        DELIVERED.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn guest_suspend_is_delivered_after_the_side_table_unlocks() {
        use crate::pthread_sync::{cond_lock, lock, wait_trace::TableStep};

        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = on_signal as *const () as usize;
        let guest_action = sigaction_from_glibc(&action);
        let mut old_action = std::mem::MaybeUninit::<BionicSigAction>::uninit();
        assert_eq!(
            unsafe { sigaction(libc::SIGPWR, &guest_action, old_action.as_mut_ptr()) },
            0
        );
        assert!(GUEST_SIGPWR.load(Ordering::Acquire));

        let mut old_mask = 0;
        assert!(kernel_sigmask(
            libc::SIG_UNBLOCK,
            &SIGPWR_BIT,
            &mut old_mask
        ));
        let other_bit = 1u64 << (libc::SIGUSR1 - 1);
        let send = || unsafe { libc::tgkill(libc::getpid(), libc::gettid(), libc::SIGPWR) };
        let mutexes = lock(TableStep::Lookup);
        let conds = cond_lock();
        assert_eq!(send(), 0);
        assert_eq!(DELIVERED.load(Ordering::Relaxed), 0);
        // Change an unrelated bit after entering, and leave the inner section.
        assert!(kernel_sigmask(libc::SIG_BLOCK, &other_bit, ptr::null_mut()));
        drop(conds);
        assert_eq!(DELIVERED.load(Ordering::Relaxed), 0);
        drop(mutexes);
        assert_eq!(DELIVERED.load(Ordering::Relaxed), 1);
        let mut mask = 0;
        assert!(kernel_sigmask(libc::SIG_BLOCK, ptr::null(), &mut mask));
        assert_eq!(mask & (SIGPWR_BIT | other_bit), other_bit);

        // An existing SIGPWR mask must survive taking either side-table lock.
        assert!(kernel_sigmask(
            libc::SIG_BLOCK,
            &SIGPWR_BIT,
            ptr::null_mut()
        ));
        drop(cond_lock());
        assert_eq!(send(), 0);
        assert_eq!(DELIVERED.load(Ordering::Relaxed), 1);
        assert!(kernel_sigmask(
            libc::SIG_UNBLOCK,
            &SIGPWR_BIT,
            ptr::null_mut()
        ));
        assert_eq!(DELIVERED.load(Ordering::Relaxed), 2);

        assert!(kernel_sigmask(
            libc::SIG_SETMASK,
            &old_mask,
            ptr::null_mut()
        ));
        let real = unsafe { dlsym_next::<RealSigaction>(b"sigaction\0") }.unwrap();
        let old_action = crate::sigaction_to_glibc(&unsafe { old_action.assume_init() });
        assert_eq!(
            unsafe { real(libc::SIGPWR, &old_action, ptr::null_mut()) },
            0
        );
    }
}
