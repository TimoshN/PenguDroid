//! Private pthread-specific data for Android DSOs in the ARM preload shim.
//!
//! Android's unversioned and LIBC imports bind here. GLIBC_* imports (including
//! the Hybris bridge) keep the real libc ABI. Guest values never occupy glibc
//! key slots. One host key schedules cleanup; it contains no guest pointer.

use super::dlsym_next;
use std::cell::Cell;
use std::ffi::{c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

// An unversioned export would also interpose GLIBC_* references in Rust,
// Qt and host codecs. Only the Bionic default version should resolve here.
#[cfg(not(test))]
std::arch::global_asm!(
    r#"
    .symver __pengudroid_bionic_pthread_key_create, pthread_key_create@@LIBC
    .symver __pengudroid_bionic_pthread_key_delete, pthread_key_delete@@LIBC
    .symver __pengudroid_bionic_pthread_getspecific, pthread_getspecific@@LIBC
    .symver __pengudroid_bionic_pthread_setspecific, pthread_setspecific@@LIBC
"#
);

type Key = libc::pthread_key_t;
type Destructor = unsafe extern "C" fn(*mut c_void);
const TAG: Key = 1 << 31; // Bionic's allocated-key bit
const COUNT: usize = 256;

struct Host {
    create: unsafe extern "C" fn(*mut Key, Option<Destructor>) -> c_int,
    delete: unsafe extern "C" fn(Key) -> c_int,
    get: unsafe extern "C" fn(Key) -> *mut c_void,
    set: unsafe extern "C" fn(Key, *const c_void) -> c_int,
}

fn host() -> Option<&'static Host> {
    static HOST: OnceLock<Option<Host>> = OnceLock::new();
    HOST.get_or_init(|| unsafe {
        Some(Host {
            create: dlsym_next(b"pthread_key_create\0")?,
            delete: dlsym_next(b"pthread_key_delete\0")?,
            get: dlsym_next(b"pthread_getspecific\0")?,
            set: dlsym_next(b"pthread_setspecific\0")?,
        })
    })
    .as_ref()
}

// Decide once, before the first key. Never change domains on live threads.
fn isolated() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("PENGUDROID_GUEST_TLS")
            .or_else(|| std::env::var_os("PENGUDROID_HYBRIS_BIONIC_PRELOAD"))
            .is_some_and(|value| value == "1")
    })
}

/// The graphics shim must not try to migrate an isolated key via glibc.
/// An older shim without this export continues to use the legacy path.
#[cfg_attr(not(test), no_mangle)]
pub extern "C" fn __pengudroid_guest_tls_isolated() -> c_int {
    isolated() as c_int
}

// Odd generations are live. Deletion invalidates every thread's old value
// without visiting those threads. Only creation/deletion and cleanup lock.
static GENERATIONS: [AtomicU32; COUNT] = [const { AtomicU32::new(0) }; COUNT];
static DESTRUCTORS: Mutex<[Option<Destructor>; COUNT]> = Mutex::new([None; COUNT]);

#[derive(Clone, Copy)]
struct Slot {
    generation: u32,
    value: *mut c_void,
}

const EMPTY: Slot = Slot {
    generation: 0,
    value: ptr::null_mut(),
};

thread_local! {
    // Const, no Drop: still accessible during pthread destructor iterations,
    // after Rust/C++ thread-local destructors have run.
    static VALUES: [Cell<Slot>; COUNT] = [const { Cell::new(EMPTY) }; COUNT];
    static ARMED: Cell<bool> = const { Cell::new(false) };
}

fn live(key: Key) -> Option<(usize, u32)> {
    let index = (key ^ TAG) as usize;
    let generation = GENERATIONS.get(index)?.load(Ordering::Acquire);
    (generation & 1 != 0).then_some((index, generation))
}

fn create_key(destructor: Option<Destructor>) -> Result<Key, c_int> {
    let mut callbacks = DESTRUCTORS.lock().unwrap_or_else(|e| e.into_inner());
    for (index, generation) in GENERATIONS.iter().enumerate() {
        let old = generation.load(Ordering::Relaxed);
        if old & 1 == 0 {
            callbacks[index] = destructor;
            generation.store(old + 1, Ordering::Release);
            return Ok(TAG | index as Key);
        }
    }
    Err(libc::EAGAIN)
}

fn delete_key(key: Key) -> c_int {
    let mut callbacks = DESTRUCTORS.lock().unwrap_or_else(|e| e.into_inner());
    let Some((index, generation)) = live(key) else {
        return libc::EINVAL;
    };
    GENERATIONS[index].store(generation.wrapping_add(1), Ordering::Release);
    callbacks[index] = None;
    0
}

fn get_value(key: Key) -> *mut c_void {
    let Some((index, generation)) = live(key) else {
        return ptr::null_mut();
    };
    let slot = VALUES.with(|values| values[index].get());
    if slot.generation == generation {
        slot.value
    } else {
        ptr::null_mut()
    }
}

fn set_value(key: Key, value: *mut c_void) -> c_int {
    let Some((index, generation)) = live(key) else {
        return libc::EINVAL;
    };
    if !value.is_null() && !ARMED.get() {
        let Some(host) = host() else {
            return libc::ENOSYS;
        };
        static MARKER: OnceLock<Result<Key, c_int>> = OnceLock::new();
        let marker = match *MARKER.get_or_init(|| high_key(host, cleanup)) {
            Ok(key) => key,
            Err(error) => return error,
        };
        let status = unsafe { (host.set)(marker, ptr::dangling::<u8>().cast()) };
        if status != 0 {
            return status;
        }
        ARMED.set(true);
    }
    VALUES.with(|values| values[index].set(Slot { generation, value }));
    0
}

// Keep even the cleanup marker out of the known low Hybris key range. The
// temporary reservations are released on both success and failure.
fn high_key(host: &Host, destructor: Destructor) -> Result<Key, c_int> {
    let mut reserved = [0; 16];
    let mut count = 0;
    let result = loop {
        let mut key = 0;
        let rc = unsafe { (host.create)(&mut key, Some(destructor)) };
        if rc != 0 {
            break Err(rc);
        }
        if key >= 16 {
            break Ok(key);
        }
        reserved[count] = key;
        count += 1;
    };
    for key in reserved.into_iter().take(count) {
        unsafe {
            (host.delete)(key);
        }
    }
    result
}

unsafe extern "C" fn cleanup(_: *mut c_void) {
    // glibc cleared our marker. A callback that sets a value re-arms it for
    // the next POSIX destructor iteration. Never hold the lock across a call.
    ARMED.set(false);
    for index in 0..COUNT {
        let slot = VALUES.with(|values| values[index].get());
        if slot.value.is_null() {
            continue;
        }
        let callback = {
            let callbacks = DESTRUCTORS.lock().unwrap_or_else(|e| e.into_inner());
            if GENERATIONS[index].load(Ordering::Acquire) != slot.generation {
                continue;
            }
            callbacks[index]
        };
        if let Some(callback) = callback {
            VALUES.with(|values| values[index].set(EMPTY));
            unsafe {
                callback(slot.value);
            }
        }
    }
}

#[cfg_attr(not(test), no_mangle)]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_key_create(
    key: *mut Key,
    destructor: Option<Destructor>,
) -> c_int {
    if key.is_null() {
        return libc::EINVAL;
    }
    if isolated() {
        return match create_key(destructor) {
            Ok(id) => {
                *key = id;
                0
            }
            Err(error) => error,
        };
    }
    let Some(host) = host() else {
        return libc::ENOSYS;
    };
    #[cfg(target_arch = "aarch64")]
    return legacy_binder_key_create(host, key, destructor);
    #[cfg(not(target_arch = "aarch64"))]
    (host.create)(key, destructor)
}

#[cfg_attr(not(test), no_mangle)]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_key_delete(key: Key) -> c_int {
    if isolated() {
        return delete_key(key);
    }
    host().map_or(libc::ENOSYS, |h| (h.delete)(key))
}

fn tracing() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("PENGUDROID_TRACE_TLS").is_some())
}

#[cfg_attr(not(test), no_mangle)]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_getspecific(key: Key) -> *mut c_void {
    let result = if isolated() {
        get_value(key)
    } else {
        host().map_or(ptr::null_mut(), |h| (h.get)(key))
    };
    if tracing() {
        eprintln!("[tls] get key={key} tid={} -> {result:p}", libc::gettid());
    }
    result
}

#[cfg_attr(not(test), no_mangle)]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_setspecific(
    key: Key,
    value: *mut c_void,
) -> c_int {
    if tracing() {
        eprintln!("[tls] set key={key} tid={} value={value:p}", libc::gettid());
    }
    if isolated() {
        return set_value(key, value);
    }
    host().map_or(libc::ENOSYS, |h| (h.set)(key, value))
}

// Preserve the previous AArch64 video workaround only for legacy mode.
#[cfg(target_arch = "aarch64")]
unsafe fn legacy_binder_key_create(
    host: &Host,
    key: *mut Key,
    destructor: Option<Destructor>,
) -> c_int {
    if std::env::var_os("PENGUDROID_VIDEO_TEXTURES").is_none() {
        return (host.create)(key, destructor);
    }
    let Some(callback) = destructor else {
        return (host.create)(key, destructor);
    };
    let mut dl: libc::Dl_info = std::mem::zeroed();
    if libc::dladdr(callback as *const c_void, &mut dl) == 0
        || dl.dli_fname.is_null()
        || !std::ffi::CStr::from_ptr(dl.dli_fname)
            .to_bytes()
            .ends_with(b"/libbinder.so")
    {
        return (host.create)(key, destructor);
    }
    match high_key(host, callback) {
        Ok(candidate) => {
            *key = candidate;
            if std::env::var_os("PENGUDROID_TRACE_VIDEO").is_some() {
                eprintln!("[binder] allocated isolated guest Binder TLS key {candidate}");
            }
            0
        }
        Err(error) => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    // The reuse test needs deterministic allocation order across tests.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn public_api_round_trips_in_the_selected_domain() {
        let _guard = TEST_LOCK.lock().unwrap();
        let mut key = 0;
        let mut byte = 0u8;
        let value = ptr::from_mut(&mut byte).cast();
        unsafe {
            assert_eq!(__pengudroid_bionic_pthread_key_create(&mut key, None), 0);
            assert_eq!(key & TAG != 0, __pengudroid_guest_tls_isolated() != 0);
            assert!(__pengudroid_bionic_pthread_getspecific(key).is_null());
            assert_eq!(__pengudroid_bionic_pthread_setspecific(key, value), 0);
            assert_eq!(__pengudroid_bionic_pthread_getspecific(key), value);
            assert_eq!(__pengudroid_bionic_pthread_key_delete(key), 0);
        }
    }

    #[test]
    fn exhaustion_never_spills_into_host_keys() {
        let _guard = TEST_LOCK.lock().unwrap();
        let keys: Vec<_> = (0..COUNT).map(|_| create_key(None).unwrap()).collect();
        assert_eq!(create_key(None), Err(libc::EAGAIN));
        for key in keys {
            assert_eq!(delete_key(key), 0);
        }
    }

    #[test]
    fn guest_keys_are_private_and_reuse_invalidates_other_threads() {
        let _guard = TEST_LOCK.lock().unwrap();
        let key = create_key(None).unwrap();
        let host_key = key & !TAG;
        let data = ptr::dangling_mut::<u8>().cast();
        assert_eq!(set_value(host_key, data), libc::EINVAL);
        assert!(get_value(host_key).is_null());
        assert_eq!(delete_key(host_key), libc::EINVAL);
        assert_eq!(set_value(key, data), 0);
        let (ready, wait_ready) = mpsc::channel();
        let (resume, wait_resume) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                assert!(get_value(key).is_null());
                assert_eq!(set_value(key, ptr::dangling_mut::<u16>().cast()), 0);
                ready.send(()).unwrap();
                wait_resume.recv().unwrap();
                assert!(get_value(key).is_null());
            });
            wait_ready.recv().unwrap();
            assert_eq!(get_value(key), data);
            assert_eq!(delete_key(key), 0);
            assert_eq!(delete_key(key), libc::EINVAL);
            assert_eq!(set_value(key, data), libc::EINVAL);
            assert_eq!(create_key(None).unwrap(), key);
            assert!(get_value(key).is_null());
            resume.send(()).unwrap();
        });
        assert_eq!(delete_key(key), 0);
    }

    #[test]
    fn cleanup_can_rearm_and_delete_its_own_key() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        unsafe extern "C" fn destructor(value: *mut c_void) {
            let key = value as usize as Key;
            if !get_value(key).is_null() {
                return;
            }
            if CALLS.fetch_add(1, Ordering::Relaxed) == 0 {
                set_value(key, value);
            } else {
                delete_key(key);
            }
        }
        let _guard = TEST_LOCK.lock().unwrap();
        let key = create_key(Some(destructor)).unwrap();
        std::thread::spawn(move || {
            assert_eq!(set_value(key, key as usize as *mut c_void), 0);
        })
        .join()
        .unwrap();
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);
    }
}
