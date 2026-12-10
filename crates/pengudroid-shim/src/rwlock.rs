//! Opt-in Bionic-style read/write locks in host storage.
//!
//! Bionic and glibc LP64 rwlocks both occupy 56 bytes, so guest storage is not
//! overrun by glibc. This side table instead provides an independent futex
//! implementation for A/B diagnosis of glibc wait/wake failures.

use std::collections::BTreeMap;
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};

use super::dlsym_next;

const WRITER: u32 = 1 << 31;
const PENDING_WRITER: u32 = 1 << 30;
const READERS: u32 = PENDING_WRITER - 1;

static HOST_RWLOCKS: LazyLock<Mutex<BTreeMap<usize, Box<AtomicU32>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn enabled() -> bool {
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("PENGUDROID_BIONIC_RWLOCK").is_some());
    *ENABLED
}

fn host_lock(guest: *mut c_void, create: bool) -> *mut AtomicU32 {
    if guest.is_null() {
        return std::ptr::null_mut();
    }
    let mut map = HOST_RWLOCKS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(lock) = map.get_mut(&(guest as usize)) {
        return lock.as_mut() as *mut AtomicU32;
    }
    if !create {
        return std::ptr::null_mut();
    }
    let lock = Box::new(AtomicU32::new(0));
    let pointer = lock.as_ref() as *const AtomicU32 as *mut AtomicU32;
    map.insert(guest as usize, lock);
    pointer
}

fn wait(
    state: &AtomicU32,
    expected: u32,
    clock: libc::clockid_t,
    timeout: *const libc::timespec,
) -> c_int {
    let relative;
    let timeout_pointer = if timeout.is_null() {
        std::ptr::null()
    } else {
        let absolute = unsafe { &*timeout };
        let mut now: libc::timespec = unsafe { std::mem::zeroed() };
        if unsafe { libc::clock_gettime(clock, &mut now) } != 0 {
            return unsafe { *libc::__errno_location() };
        }
        let mut seconds = absolute.tv_sec - now.tv_sec;
        let mut nanos = absolute.tv_nsec - now.tv_nsec;
        if nanos < 0 {
            seconds -= 1;
            nanos += 1_000_000_000;
        }
        if seconds < 0 || (seconds == 0 && nanos <= 0) {
            return libc::ETIMEDOUT;
        }
        relative = libc::timespec {
            tv_sec: seconds,
            tv_nsec: nanos,
        };
        &relative
    };
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            state as *const AtomicU32 as *const u32,
            libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG,
            expected,
            timeout_pointer,
            std::ptr::null::<u32>(),
            0u32,
        );
    }
    if !timeout.is_null() && unsafe { *libc::__errno_location() } == libc::ETIMEDOUT {
        libc::ETIMEDOUT
    } else {
        0
    }
}

fn wake_all(state: &AtomicU32) {
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            state as *const AtomicU32 as *const u32,
            libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG,
            c_int::MAX,
            std::ptr::null::<libc::timespec>(),
            std::ptr::null::<u32>(),
            0u32,
        );
    }
}

fn read_lock_impl(
    state: &AtomicU32,
    clock: libc::clockid_t,
    timeout: *const libc::timespec,
) -> c_int {
    loop {
        let current = state.load(Ordering::Acquire);
        if current & (WRITER | PENDING_WRITER) == 0 {
            if current & READERS == READERS {
                return libc::EAGAIN;
            }
            if state
                .compare_exchange(current, current + 1, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return 0;
            }
            continue;
        }
        let result = wait(state, current, clock, timeout);
        if result != 0 {
            return result;
        }
    }
}

fn write_lock_impl(
    state: &AtomicU32,
    clock: libc::clockid_t,
    timeout: *const libc::timespec,
) -> c_int {
    loop {
        let mut current = state.load(Ordering::Acquire);
        if current == 0 || current == PENDING_WRITER {
            if state
                .compare_exchange(current, WRITER, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return 0;
            }
            continue;
        }
        if current & PENDING_WRITER == 0 {
            match state.compare_exchange(
                current,
                current | PENDING_WRITER,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => current |= PENDING_WRITER,
                Err(_) => continue,
            }
        }
        let result = wait(state, current, clock, timeout);
        if result != 0 {
            return result;
        }
    }
}

fn try_read_lock_impl(state: &AtomicU32) -> c_int {
    let current = state.load(Ordering::Acquire);
    if current & (WRITER | PENDING_WRITER) != 0 || current & READERS == READERS {
        return libc::EBUSY;
    }
    state
        .compare_exchange(current, current + 1, Ordering::Acquire, Ordering::Relaxed)
        .map(|_| 0)
        .unwrap_or(libc::EBUSY)
}

fn try_write_lock_impl(state: &AtomicU32) -> c_int {
    let current = state.load(Ordering::Acquire);
    if current != 0 && current != PENDING_WRITER {
        return libc::EBUSY;
    }
    state
        .compare_exchange(current, WRITER, Ordering::Acquire, Ordering::Relaxed)
        .map(|_| 0)
        .unwrap_or(libc::EBUSY)
}

fn unlock_impl(state: &AtomicU32) -> c_int {
    loop {
        let current = state.load(Ordering::Acquire);
        if current & WRITER != 0 {
            let new = current & PENDING_WRITER;
            if state
                .compare_exchange(current, new, Ordering::Release, Ordering::Relaxed)
                .is_ok()
            {
                wake_all(state);
                return 0;
            }
            continue;
        }
        if current & READERS == 0 {
            return libc::EINVAL;
        }
        let new = current - 1;
        let last_reader = new & READERS == 0;
        if state
            .compare_exchange(current, new, Ordering::Release, Ordering::Relaxed)
            .is_ok()
        {
            if last_reader {
                wake_all(state);
            }
            return 0;
        }
    }
}

macro_rules! real_rw_lock {
    ($name:ident, $symbol:literal) => {{
        type Real = unsafe extern "C" fn(*mut c_void) -> c_int;
        dlsym_next::<Real>($symbol)
    }};
}

macro_rules! real_rw_timed {
    ($symbol:literal) => {{
        type Real = unsafe extern "C" fn(*mut c_void, *const libc::timespec) -> c_int;
        dlsym_next::<Real>($symbol)
    }};
}

macro_rules! real_rw_clock {
    ($symbol:literal) => {{
        type Real =
            unsafe extern "C" fn(*mut c_void, libc::clockid_t, *const libc::timespec) -> c_int;
        dlsym_next::<Real>($symbol)
    }};
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_rwlock_init(
    guest: *mut c_void,
    attr: *const c_void,
) -> c_int {
    if !enabled() {
        type Real = unsafe extern "C" fn(*mut c_void, *const c_void) -> c_int;
        let Some(real) = (unsafe { dlsym_next::<Real>(b"pthread_rwlock_init\0") }) else {
            return libc::ENOSYS;
        };
        return unsafe { real(guest, attr) };
    }
    if guest.is_null() || host_lock(guest, true).is_null() {
        libc::EINVAL
    } else {
        0
    }
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_rwlock_destroy(guest: *mut c_void) -> c_int {
    if !enabled() {
        let Some(real) = real_rw_lock!(
            __pengudroid_bionic_pthread_rwlock_destroy,
            b"pthread_rwlock_destroy\0"
        ) else {
            return libc::ENOSYS;
        };
        return unsafe { real(guest) };
    }
    HOST_RWLOCKS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&(guest as usize))
        .map(|_| 0)
        .unwrap_or(libc::EINVAL)
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_rwlock_rdlock(guest: *mut c_void) -> c_int {
    if !enabled() {
        let Some(real) = real_rw_lock!(
            __pengudroid_bionic_pthread_rwlock_rdlock,
            b"pthread_rwlock_rdlock\0"
        ) else {
            return libc::ENOSYS;
        };
        return unsafe { real(guest) };
    }
    let lock = host_lock(guest, true);
    if lock.is_null() {
        return libc::EINVAL;
    }
    read_lock_impl(unsafe { &*lock }, libc::CLOCK_REALTIME, std::ptr::null())
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_rwlock_wrlock(guest: *mut c_void) -> c_int {
    if !enabled() {
        let Some(real) = real_rw_lock!(
            __pengudroid_bionic_pthread_rwlock_wrlock,
            b"pthread_rwlock_wrlock\0"
        ) else {
            return libc::ENOSYS;
        };
        return unsafe { real(guest) };
    }
    let lock = host_lock(guest, true);
    if lock.is_null() {
        return libc::EINVAL;
    }
    write_lock_impl(unsafe { &*lock }, libc::CLOCK_REALTIME, std::ptr::null())
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_rwlock_tryrdlock(guest: *mut c_void) -> c_int {
    if !enabled() {
        let Some(real) = real_rw_lock!(
            __pengudroid_bionic_pthread_rwlock_tryrdlock,
            b"pthread_rwlock_tryrdlock\0"
        ) else {
            return libc::ENOSYS;
        };
        return unsafe { real(guest) };
    }
    let lock = host_lock(guest, true);
    if lock.is_null() {
        return libc::EINVAL;
    }
    try_read_lock_impl(unsafe { &*lock })
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_rwlock_trywrlock(guest: *mut c_void) -> c_int {
    if !enabled() {
        let Some(real) = real_rw_lock!(
            __pengudroid_bionic_pthread_rwlock_trywrlock,
            b"pthread_rwlock_trywrlock\0"
        ) else {
            return libc::ENOSYS;
        };
        return unsafe { real(guest) };
    }
    let lock = host_lock(guest, true);
    if lock.is_null() {
        return libc::EINVAL;
    }
    try_write_lock_impl(unsafe { &*lock })
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_rwlock_unlock(guest: *mut c_void) -> c_int {
    if !enabled() {
        let Some(real) = real_rw_lock!(
            __pengudroid_bionic_pthread_rwlock_unlock,
            b"pthread_rwlock_unlock\0"
        ) else {
            return libc::ENOSYS;
        };
        return unsafe { real(guest) };
    }
    let lock = host_lock(guest, false);
    if lock.is_null() {
        return libc::EINVAL;
    }
    unlock_impl(unsafe { &*lock })
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_rwlock_timedrdlock(
    guest: *mut c_void,
    timeout: *const libc::timespec,
) -> c_int {
    if !enabled() {
        let Some(real) = real_rw_timed!(b"pthread_rwlock_timedrdlock\0") else {
            return libc::ENOSYS;
        };
        return unsafe { real(guest, timeout) };
    }
    let lock = host_lock(guest, true);
    if lock.is_null() {
        return libc::EINVAL;
    }
    read_lock_impl(unsafe { &*lock }, libc::CLOCK_REALTIME, timeout)
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_rwlock_timedwrlock(
    guest: *mut c_void,
    timeout: *const libc::timespec,
) -> c_int {
    if !enabled() {
        let Some(real) = real_rw_timed!(b"pthread_rwlock_timedwrlock\0") else {
            return libc::ENOSYS;
        };
        return unsafe { real(guest, timeout) };
    }
    let lock = host_lock(guest, true);
    if lock.is_null() {
        return libc::EINVAL;
    }
    write_lock_impl(unsafe { &*lock }, libc::CLOCK_REALTIME, timeout)
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_rwlock_clockrdlock(
    guest: *mut c_void,
    clock: libc::clockid_t,
    timeout: *const libc::timespec,
) -> c_int {
    if !enabled() {
        let Some(real) = real_rw_clock!(b"pthread_rwlock_clockrdlock\0") else {
            return libc::ENOSYS;
        };
        return unsafe { real(guest, clock, timeout) };
    }
    let lock = host_lock(guest, true);
    if lock.is_null() {
        return libc::EINVAL;
    }
    read_lock_impl(unsafe { &*lock }, clock, timeout)
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_rwlock_clockwrlock(
    guest: *mut c_void,
    clock: libc::clockid_t,
    timeout: *const libc::timespec,
) -> c_int {
    if !enabled() {
        let Some(real) = real_rw_clock!(b"pthread_rwlock_clockwrlock\0") else {
            return libc::ENOSYS;
        };
        return unsafe { real(guest, clock, timeout) };
    }
    let lock = host_lock(guest, true);
    if lock.is_null() {
        return libc::EINVAL;
    }
    write_lock_impl(unsafe { &*lock }, clock, timeout)
}

#[no_mangle]
pub unsafe extern "C" fn pthread_rwlock_timedrdlock_monotonic_np(
    guest: *mut c_void,
    timeout: *const libc::timespec,
) -> c_int {
    unsafe { __pengudroid_bionic_pthread_rwlock_clockrdlock(guest, libc::CLOCK_MONOTONIC, timeout) }
}

#[no_mangle]
pub unsafe extern "C" fn pthread_rwlock_timedwrlock_monotonic_np(
    guest: *mut c_void,
    timeout: *const libc::timespec,
) -> c_int {
    unsafe { __pengudroid_bionic_pthread_rwlock_clockwrlock(guest, libc::CLOCK_MONOTONIC, timeout) }
}

#[cfg(target_arch = "aarch64")]
std::arch::global_asm!(
    r#"
    .symver __pengudroid_bionic_pthread_rwlock_init, pthread_rwlock_init@@LIBC
    .symver __pengudroid_bionic_pthread_rwlock_destroy, pthread_rwlock_destroy@@LIBC
    .symver __pengudroid_bionic_pthread_rwlock_rdlock, pthread_rwlock_rdlock@@LIBC
    .symver __pengudroid_bionic_pthread_rwlock_wrlock, pthread_rwlock_wrlock@@LIBC
    .symver __pengudroid_bionic_pthread_rwlock_tryrdlock, pthread_rwlock_tryrdlock@@LIBC
    .symver __pengudroid_bionic_pthread_rwlock_trywrlock, pthread_rwlock_trywrlock@@LIBC
    .symver __pengudroid_bionic_pthread_rwlock_unlock, pthread_rwlock_unlock@@LIBC
    .symver __pengudroid_bionic_pthread_rwlock_timedrdlock, pthread_rwlock_timedrdlock@@LIBC
    .symver __pengudroid_bionic_pthread_rwlock_timedwrlock, pthread_rwlock_timedwrlock@@LIBC
    .symver __pengudroid_bionic_pthread_rwlock_clockrdlock, pthread_rwlock_clockrdlock@@LIBC
    .symver __pengudroid_bionic_pthread_rwlock_clockwrlock, pthread_rwlock_clockwrlock@@LIBC
"#
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writers_exclude_each_other_and_trylock_reports_busy() {
        let state = AtomicU32::new(0);
        let state_ptr = &state as *const AtomicU32 as usize;
        let mut counter = 0usize;
        let counter_ptr = &mut counter as *mut usize as usize;
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(move || {
                    let state = unsafe { &*(state_ptr as *const AtomicU32) };
                    for _ in 0..5000 {
                        assert_eq!(
                            write_lock_impl(state, libc::CLOCK_REALTIME, std::ptr::null()),
                            0
                        );
                        assert_eq!(try_write_lock_impl(state), libc::EBUSY);
                        unsafe {
                            *(counter_ptr as *mut usize) += 1;
                        }
                        assert_eq!(unlock_impl(state), 0);
                    }
                });
            }
        });
        assert_eq!(counter, 20000);
        assert_eq!(state.load(Ordering::Acquire), 0);
        assert_eq!(
            read_lock_impl(&state, libc::CLOCK_REALTIME, std::ptr::null()),
            0
        );
        assert_eq!(try_write_lock_impl(&state), libc::EBUSY);
        assert_eq!(unlock_impl(&state), 0);
    }
}
