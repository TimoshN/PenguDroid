//! ARM Bionic/glibc mutex compatibility and condition-variable glue.
//!
//! Bionic's LP64 pthread_mutex_t is 40 bytes, while glibc's AArch64 mutex is
//! 48 bytes. Direct pthread_mutex_init/lock calls therefore overwrite eight
//! bytes beyond the guest object. Host mutexes live in a side table. Condition
//! variables have the same 48-byte size and stay in place, but every wait must
//! translate its guest mutex argument to the corresponding host mutex.

use std::collections::BTreeMap;
use std::ffi::{c_int, c_void};
use std::sync::{LazyLock, Mutex, OnceLock};

use super::dlsym_next;

#[repr(C, align(8))]
struct HostMutex(
    libc::pthread_mutex_t,
    std::sync::atomic::AtomicU32,
    std::sync::atomic::AtomicU32,
);

const MUTEX_CUSTOM: u32 = 0;
const MUTEX_HOST: u32 = 1;
const MUTEX_COND_TRANSITION: u32 = 2;

fn bionic_normal_mutex_enabled() -> bool {
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("PENGUDROID_BIONIC_NORMAL_MUTEX").is_some());
    *ENABLED
}

#[cfg(target_pointer_width = "64")]
const BIONIC_ATTR_SIZE: usize = 56;
#[cfg(target_pointer_width = "32")]
const BIONIC_ATTR_SIZE: usize = 24;

/// Convert the Bionic attribute to glibc's larger AArch64 object without
/// reading or writing beyond the guest's 56-byte allocation.
unsafe fn host_attr(guest: *const c_void) -> Option<libc::pthread_attr_t> {
    if guest.is_null() {
        return None;
    }
    let mut host: libc::pthread_attr_t = std::mem::zeroed();
    #[cfg(target_pointer_width = "64")]
    {
        // Bionic and glibc have different attribute layouts. A raw 56-byte
        // copy made stack guards and addresses garbage on AArch64. Translate
        // each field instead; ARMv7 retains its existing independent branch.
        #[repr(C)]
        struct GuestAttr {
            flags: u32,
            stack_base: *mut c_void,
            stack_size: usize,
            guard_size: usize,
            sched_policy: c_int,
            sched_priority: c_int,
        }
        type AttrInit = unsafe extern "C" fn(*mut libc::pthread_attr_t) -> c_int;
        type SetState = unsafe extern "C" fn(*mut libc::pthread_attr_t, c_int) -> c_int;
        type SetSize = unsafe extern "C" fn(*mut libc::pthread_attr_t, usize) -> c_int;
        type SetParam =
            unsafe extern "C" fn(*mut libc::pthread_attr_t, *const libc::sched_param) -> c_int;
        type SetStack =
            unsafe extern "C" fn(*mut libc::pthread_attr_t, *mut c_void, usize) -> c_int;
        let init = dlsym_next::<AttrInit>(b"pthread_attr_init\0")?;
        let set_detach = dlsym_next::<SetState>(b"pthread_attr_setdetachstate\0")?;
        let set_guard = dlsym_next::<SetSize>(b"pthread_attr_setguardsize\0")?;
        let set_policy = dlsym_next::<SetState>(b"pthread_attr_setschedpolicy\0")?;
        let set_param = dlsym_next::<SetParam>(b"pthread_attr_setschedparam\0")?;
        let set_stack = dlsym_next::<SetStack>(b"pthread_attr_setstack\0")?;
        let set_stack_size = dlsym_next::<SetSize>(b"pthread_attr_setstacksize\0")?;
        if init(&mut host) != 0 {
            return None;
        }
        let guest = &*(guest as *const GuestAttr);
        let detached = if guest.flags & 1 != 0 {
            libc::PTHREAD_CREATE_DETACHED
        } else {
            libc::PTHREAD_CREATE_JOINABLE
        };
        if set_detach(&mut host, detached) != 0
            || set_guard(&mut host, guest.guard_size) != 0
            || set_policy(&mut host, guest.sched_policy) != 0
            || set_param(
                &mut host,
                &libc::sched_param {
                    sched_priority: guest.sched_priority,
                },
            ) != 0
        {
            return None;
        }
        if !guest.stack_base.is_null() && guest.stack_size != 0 {
            if set_stack(&mut host, guest.stack_base, guest.stack_size) != 0 {
                return None;
            }
        } else if guest.stack_size >= 16384 && set_stack_size(&mut host, guest.stack_size) != 0 {
            return None;
        }
    }
    #[cfg(target_pointer_width = "32")]
    {
        #[repr(C)]
        struct GuestAttr {
            flags: u32,
            stack_base: *mut c_void,
            stack_size: usize,
            guard_size: usize,
            sched_policy: c_int,
            sched_priority: c_int,
        }
        type AttrInit = unsafe extern "C" fn(*mut libc::pthread_attr_t) -> c_int;
        type SetState = unsafe extern "C" fn(*mut libc::pthread_attr_t, c_int) -> c_int;
        type SetSize = unsafe extern "C" fn(*mut libc::pthread_attr_t, usize) -> c_int;
        type SetParam =
            unsafe extern "C" fn(*mut libc::pthread_attr_t, *const libc::sched_param) -> c_int;
        type SetStack =
            unsafe extern "C" fn(*mut libc::pthread_attr_t, *mut c_void, usize) -> c_int;
        let init = dlsym_next::<AttrInit>(b"pthread_attr_init\0")?;
        let set_detach = dlsym_next::<SetState>(b"pthread_attr_setdetachstate\0")?;
        let set_guard = dlsym_next::<SetSize>(b"pthread_attr_setguardsize\0")?;
        let set_policy = dlsym_next::<SetState>(b"pthread_attr_setschedpolicy\0")?;
        let set_param = dlsym_next::<SetParam>(b"pthread_attr_setschedparam\0")?;
        let set_stack = dlsym_next::<SetStack>(b"pthread_attr_setstack\0")?;
        let set_stack_size = dlsym_next::<SetSize>(b"pthread_attr_setstacksize\0")?;
        if init(&mut host) != 0 {
            return None;
        }
        let guest = &*(guest as *const GuestAttr);
        let detached = if guest.flags & 1 != 0 {
            libc::PTHREAD_CREATE_DETACHED
        } else {
            libc::PTHREAD_CREATE_JOINABLE
        };
        if set_detach(&mut host, detached) != 0
            || set_guard(&mut host, guest.guard_size) != 0
            || set_policy(&mut host, guest.sched_policy) != 0
            || set_param(
                &mut host,
                &libc::sched_param {
                    sched_priority: guest.sched_priority,
                },
            ) != 0
        {
            return None;
        }
        if !guest.stack_base.is_null() && guest.stack_size != 0 {
            if set_stack(&mut host, guest.stack_base, guest.stack_size) != 0 {
                return None;
            }
        } else if guest.stack_size >= 16384 && set_stack_size(&mut host, guest.stack_size) != 0 {
            return None;
        }
    }
    Some(host)
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_attr_init(guest: *mut c_void) -> c_int {
    type Real = unsafe extern "C" fn(*mut libc::pthread_attr_t) -> c_int;
    let Some(real) = dlsym_next::<Real>(b"pthread_attr_init\0") else {
        return libc::ENOSYS;
    };
    if guest.is_null() {
        return libc::EINVAL;
    }
    let mut host: libc::pthread_attr_t = std::mem::zeroed();
    let result = real(&mut host);
    if result == 0 {
        #[cfg(target_pointer_width = "64")]
        {
            #[repr(C)]
            struct GuestAttr {
                flags: u32,
                stack_base: *mut c_void,
                stack_size: usize,
                guard_size: usize,
                sched_policy: c_int,
                sched_priority: c_int,
            }
            let out = &mut *(guest as *mut GuestAttr);
            std::ptr::write_bytes(out, 0, 1);
            out.stack_size = 1024 * 1024;
            out.guard_size = 4096;
        }
        #[cfg(target_pointer_width = "32")]
        {
            #[repr(C)]
            struct GuestAttr {
                flags: u32,
                stack_base: *mut c_void,
                stack_size: usize,
                guard_size: usize,
                sched_policy: c_int,
                sched_priority: c_int,
            }
            let out = &mut *(guest as *mut GuestAttr);
            std::ptr::write_bytes(out, 0, 1);
            // Bionic ILP32 defaults: 1 MiB minus the 16 KiB alternate signal
            // stack, one-page guard, SCHED_OTHER and joinable.
            out.stack_size = 1024 * 1024 - 16 * 1024;
            out.guard_size = 4096;
        }
    }
    result
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_attr_destroy(_guest: *mut c_void) -> c_int {
    // Bionic attributes contain no owned resources. glibc's destroy has no
    // dynamic cleanup to perform either, but its object must not be required.
    0
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_create(
    thread: *mut libc::pthread_t,
    attr: *const c_void,
    start: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    arg: *mut c_void,
) -> c_int {
    type Real = unsafe extern "C" fn(
        *mut libc::pthread_t,
        *const libc::pthread_attr_t,
        Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
        *mut c_void,
    ) -> c_int;
    let Some(real) = dlsym_next::<Real>(b"pthread_create\0") else {
        return libc::ENOSYS;
    };
    let host = host_attr(attr);
    real(
        thread,
        host.as_ref()
            .map_or(std::ptr::null(), |attr| attr as *const libc::pthread_attr_t),
        start,
        arg,
    )
}

static HOST_MUTEXES: LazyLock<Mutex<BTreeMap<usize, Box<HostMutex>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

#[cfg(target_arch = "aarch64")]
static ORIGINAL_INDICATOR_DESTRUCTOR: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(target_arch = "aarch64")]
unsafe extern "C" fn traced_indicator_destructor(value: *mut c_void) {
    eprintln!(
        "[tls-life] indicator destructor value={value:p} tid={}",
        unsafe { libc::gettid() }
    );
    let original = ORIGINAL_INDICATOR_DESTRUCTOR.load(std::sync::atomic::Ordering::Acquire);
    if original != 0 {
        let destructor: unsafe extern "C" fn(*mut c_void) =
            unsafe { std::mem::transmute(original) };
        unsafe { destructor(value) };
    }
}

/// Install only a diagnostic destructor wrapper while the caller still owns
/// g_destructors_lock. g_destructors starts 44 bytes after the mutex (40-byte
/// object plus 4-byte alignment); index 3 is another 24 bytes into the array.
#[cfg(target_arch = "aarch64")]
fn trace_indicator_destructor(guest: *mut c_void) {
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("PENGUDROID_TRACE_BORINGSSL_TLS").is_some());
    if !*ENABLED
        || TRACED_BORINGSSL_GUEST.load(std::sync::atomic::Ordering::Acquire) != guest as usize
    {
        return;
    }
    unsafe {
        let slot = (guest as usize + 68) as *mut usize;
        let original = std::ptr::read_volatile(slot);
        if original != 0 && original != traced_indicator_destructor as usize {
            ORIGINAL_INDICATOR_DESTRUCTOR.store(original, std::sync::atomic::Ordering::Release);
            std::ptr::write_volatile(slot, traced_indicator_destructor as usize);
            eprintln!("[tls-life] hooked indicator destructor original={original:#x}");
        }
    }
}

#[cfg(target_arch = "aarch64")]
static MAIN_TLS_ARRAY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(target_arch = "aarch64")]
static MAIN_TLS_INDICATOR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(target_arch = "aarch64")]
fn start_main_tls_watcher() {
    static START: OnceLock<()> = OnceLock::new();
    START.get_or_init(|| {
        std::thread::spawn(|| {
            let protect_at = std::time::Instant::now() + std::time::Duration::from_secs(1);
            let mut protected = false;
            loop {
            std::thread::sleep(std::time::Duration::from_millis(1));
            if !protected && std::time::Instant::now() >= protect_at {
                let shadow = MAIN_TLS_SHADOW.load(std::sync::atomic::Ordering::Acquire);
                if shadow != 0 {
                    unsafe { libc::mprotect(shadow as *mut c_void, 4096, libc::PROT_READ) };
                    protected = true;
                    eprintln!("[tls-life] MAIN shadow read-only at {shadow:#x}");
                }
            }
            let array = MAIN_TLS_ARRAY.load(std::sync::atomic::Ordering::Acquire);
            if array == 0 { continue; }
            let current = unsafe { std::ptr::read_volatile((array + 24) as *const usize) };
            let previous = MAIN_TLS_INDICATOR.load(std::sync::atomic::Ordering::Acquire);
            if current == previous { continue; }
            eprintln!(
                "[tls-life] MAIN indicator changed array={array:#x} old={previous:#x} new={current:#x}"
            );
            if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
                for line in maps.lines() {
                    let Some(range) = line.split_whitespace().next() else { continue; };
                    let Some((start, end)) = range.split_once('-') else { continue; };
                    let (Ok(start), Ok(end)) = (
                        usize::from_str_radix(start, 16),
                        usize::from_str_radix(end, 16),
                    ) else { continue; };
                    if (array >= start && array < end) || (current >= start && current < end) {
                        eprintln!("[tls-life] mapping {line}");
                    }
                }
            }
            MAIN_TLS_INDICATOR.store(current, std::sync::atomic::Ordering::Release);
            let self_tid = unsafe { libc::gettid() };
            if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
                for task in tasks.flatten() {
                    let Ok(tid) = task.file_name().to_string_lossy().parse::<libc::pid_t>() else {
                        continue;
                    };
                    if tid != self_tid {
                        let comm = std::fs::read_to_string(task.path().join("comm"))
                            .unwrap_or_else(|_| "<unknown>".into());
                        eprintln!("[tls-life] dump tid={tid} comm={}", comm.trim());
                        unsafe { super::__pengudroid_dump_native_thread(tid) };
                    }
                }
            }
        }
        });
    });
}

#[cfg(target_arch = "aarch64")]
static MAIN_TLS_SHADOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(target_arch = "aarch64")]
fn shadow_main_tls_array(key: c_int, pointers: *mut usize) -> *mut usize {
    use std::sync::atomic::Ordering;
    let existing = MAIN_TLS_SHADOW.load(Ordering::Acquire);
    if existing != 0 {
        return existing as *mut usize;
    }
    type SetSpecific = unsafe extern "C" fn(c_int, *mut c_void) -> c_int;
    static NEXT: OnceLock<Option<SetSpecific>> = OnceLock::new();
    let Some(set) = *NEXT.get_or_init(|| unsafe { dlsym_next(b"pthread_setspecific\0") }) else {
        return pointers;
    };
    unsafe {
        let shadow = libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        ) as *mut usize;
        if shadow == libc::MAP_FAILED as *mut usize {
            return pointers;
        }
        std::ptr::copy_nonoverlapping(pointers, shadow, 5);
        if set(key, shadow as *mut c_void) != 0 {
            return pointers;
        }
        MAIN_TLS_SHADOW.store(shadow as usize, Ordering::Release);
        eprintln!("[tls-life] shadow main array old={pointers:p} new={shadow:p}");
        shadow
    }
}

#[cfg(target_arch = "aarch64")]
fn trace_indicator_value(guest: *mut c_void) {
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("PENGUDROID_TRACE_BORINGSSL_TLS").is_some());
    if !*ENABLED
        || TRACED_BORINGSSL_GUEST.load(std::sync::atomic::Ordering::Acquire) != guest as usize
    {
        return;
    }
    type GetSpecific = unsafe extern "C" fn(c_int) -> *mut c_void;
    static NEXT: OnceLock<Option<GetSpecific>> = OnceLock::new();
    let Some(get) = *NEXT.get_or_init(|| unsafe { dlsym_next(b"pthread_getspecific\0") }) else {
        return;
    };
    unsafe {
        let key = std::ptr::read_volatile((guest as usize - 4) as *const c_int);
        let mut pointers = get(key) as *mut usize;
        if !pointers.is_null() && libc::gettid() == 35 {
            pointers = shadow_main_tls_array(key, pointers);
        }
        if !pointers.is_null() {
            let indicator = std::ptr::read_volatile(pointers.add(3));
            if indicator != 0 {
                let tid = libc::gettid();
                if tid == 35 {
                    MAIN_TLS_ARRAY.store(pointers as usize, std::sync::atomic::Ordering::Release);
                    MAIN_TLS_INDICATOR.store(indicator, std::sync::atomic::Ordering::Release);
                    start_main_tls_watcher();
                }
                eprintln!(
                    "[tls-life] value tid={} array={pointers:p} indicator={indicator:#x}",
                    tid
                );
            }
        }
    }
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
fn host_futex_trylock(state: &std::sync::atomic::AtomicU32) -> c_int {
    use std::sync::atomic::Ordering;
    state
        .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
        .map(|_| 0)
        .unwrap_or(libc::EBUSY)
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
fn host_futex_lock(state: &std::sync::atomic::AtomicU32) -> c_int {
    use std::sync::atomic::Ordering;
    if state
        .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
    {
        return 0;
    }
    loop {
        if state.swap(2, Ordering::Acquire) == 0 {
            return 0;
        }
        unsafe {
            libc::syscall(
                libc::SYS_futex,
                state as *const std::sync::atomic::AtomicU32 as *const u32,
                libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG,
                2u32,
                std::ptr::null::<libc::timespec>(),
                std::ptr::null::<u32>(),
                0u32,
            );
        }
    }
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
fn host_futex_timedlock(
    state: &std::sync::atomic::AtomicU32,
    clock: libc::clockid_t,
    timeout: *const libc::timespec,
) -> c_int {
    use std::sync::atomic::Ordering;
    if timeout.is_null() {
        return host_futex_lock(state);
    }
    if state
        .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
    {
        return 0;
    }
    loop {
        if state.swap(2, Ordering::Acquire) == 0 {
            return 0;
        }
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
        let relative = libc::timespec {
            tv_sec: seconds,
            tv_nsec: nanos,
        };
        let result = unsafe {
            libc::syscall(
                libc::SYS_futex,
                state as *const std::sync::atomic::AtomicU32 as *const u32,
                libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG,
                2u32,
                &relative,
                std::ptr::null::<u32>(),
                0u32,
            )
        };
        if result == -1 && unsafe { *libc::__errno_location() } == libc::ETIMEDOUT {
            return libc::ETIMEDOUT;
        }
    }
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
fn host_futex_unlock(state: &std::sync::atomic::AtomicU32) -> c_int {
    use std::sync::atomic::Ordering;
    if state.swap(0, Ordering::Release) == 2 {
        unsafe {
            libc::syscall(
                libc::SYS_futex,
                state as *const std::sync::atomic::AtomicU32 as *const u32,
                libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG,
                1u32,
                std::ptr::null::<libc::timespec>(),
                std::ptr::null::<u32>(),
                0u32,
            );
        }
    }
    0
}

fn wait_for_cond_transition(mode: &std::sync::atomic::AtomicU32) {
    while mode.load(std::sync::atomic::Ordering::Acquire) == MUTEX_COND_TRANSITION {
        std::hint::spin_loop();
    }
}

unsafe fn lock_with_mode(
    real: unsafe extern "C" fn(*mut libc::pthread_mutex_t) -> c_int,
    host: *mut libc::pthread_mutex_t,
    state: &std::sync::atomic::AtomicU32,
    mode: &std::sync::atomic::AtomicU32,
) -> c_int {
    use std::sync::atomic::Ordering;
    if mode.load(Ordering::Acquire) == MUTEX_CUSTOM {
        let result = host_futex_lock(state);
        if result != 0 {
            return result;
        }
        if mode.load(Ordering::Acquire) == MUTEX_CUSTOM {
            return 0;
        }
        host_futex_unlock(state);
    }
    wait_for_cond_transition(mode);
    unsafe { real(host) }
}

unsafe fn trylock_with_mode(
    real: unsafe extern "C" fn(*mut libc::pthread_mutex_t) -> c_int,
    host: *mut libc::pthread_mutex_t,
    state: &std::sync::atomic::AtomicU32,
    mode: &std::sync::atomic::AtomicU32,
) -> c_int {
    use std::sync::atomic::Ordering;
    if mode.load(Ordering::Acquire) == MUTEX_CUSTOM {
        let result = host_futex_trylock(state);
        if result != 0 {
            return result;
        }
        if mode.load(Ordering::Acquire) == MUTEX_CUSTOM {
            return 0;
        }
        host_futex_unlock(state);
    }
    wait_for_cond_transition(mode);
    unsafe { real(host) }
}

unsafe fn prepare_cond_mutex_parts(
    host: *mut libc::pthread_mutex_t,
    state: &std::sync::atomic::AtomicU32,
    mode: &std::sync::atomic::AtomicU32,
) -> c_int {
    use std::sync::atomic::Ordering;
    type Real = unsafe extern "C" fn(*mut libc::pthread_mutex_t) -> c_int;
    if mode
        .compare_exchange(
            MUTEX_CUSTOM,
            MUTEX_COND_TRANSITION,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
    {
        let Some(real) = (unsafe { dlsym_next::<Real>(b"pthread_mutex_lock\0") }) else {
            mode.store(MUTEX_CUSTOM, Ordering::Release);
            return libc::ENOSYS;
        };
        let result = unsafe { real(host) };
        if result != 0 {
            mode.store(MUTEX_CUSTOM, Ordering::Release);
            return result;
        }
        host_futex_unlock(state);
        mode.store(MUTEX_HOST, Ordering::Release);
    }
    wait_for_cond_transition(mode);
    0
}

unsafe fn prepare_cond_mutex(mutex: *mut c_void) -> *mut libc::pthread_mutex_t {
    let (host, state, mode) = host_mutex_parts(mutex, true);
    if host.is_null() {
        return host;
    }
    let result = unsafe { prepare_cond_mutex_parts(host, &*state, &*mode) };
    if result == 0 {
        host
    } else {
        std::ptr::null_mut()
    }
}

#[cfg(target_arch = "aarch64")]
static TRACED_MUTEX_OWNERS: LazyLock<Mutex<BTreeMap<usize, libc::pid_t>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

#[cfg(target_arch = "aarch64")]
static TRACED_BORINGSSL_GUEST: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(target_arch = "aarch64")]
fn sync_instance() -> usize {
    &HOST_MUTEXES as *const _ as usize
}

#[cfg(target_arch = "aarch64")]
fn trace_boringssl_mapping(guest: *mut c_void, host: *mut libc::pthread_mutex_t) {
    use std::sync::atomic::Ordering;
    if (!trace_mutex_owners() && std::env::var_os("PENGUDROID_TRACE_BORINGSSL_TLS").is_none())
        || TRACED_BORINGSSL_GUEST.load(Ordering::Relaxed) != 0
        || guest.is_null()
    {
        return;
    }
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    if unsafe { libc::dladdr(guest, &mut info) } == 0 || info.dli_fname.is_null() {
        return;
    }
    let file = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_string_lossy();
    if (file == "libcrypto.so" || file.ends_with("/libcrypto.so"))
        && (guest as usize).wrapping_sub(info.dli_fbase as usize) == 0x1adadc
    {
        TRACED_BORINGSSL_GUEST.store(guest as usize, Ordering::Release);
        eprintln!(
            "[sync-owner] instance={:#x} map guest={guest:p} host={host:p}",
            sync_instance()
        );
    }
}

#[cfg(target_arch = "aarch64")]
fn trace_mutex_owners() -> bool {
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("PENGUDROID_TRACE_BT").is_some());
    *ENABLED
}

#[cfg(target_arch = "aarch64")]
fn traced_mutex_lock_acquired(guest: *mut c_void, result: c_int) {
    if result == 0 && trace_mutex_owners() {
        if TRACED_BORINGSSL_GUEST.load(std::sync::atomic::Ordering::Acquire) == guest as usize {
            eprintln!(
                "[sync-owner] instance={:#x} acquire guest={guest:p} tid={}",
                sync_instance(),
                unsafe { libc::gettid() }
            );
        }
        TRACED_MUTEX_OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(guest as usize, unsafe { libc::gettid() });
    }
}

#[cfg(target_arch = "aarch64")]
fn traced_mutex_unlocking(guest: *mut c_void) {
    if trace_mutex_owners() {
        if TRACED_BORINGSSL_GUEST.load(std::sync::atomic::Ordering::Acquire) == guest as usize {
            eprintln!(
                "[sync-owner] instance={:#x} release guest={guest:p} tid={}",
                sync_instance(),
                unsafe { libc::gettid() }
            );
        }
        TRACED_MUTEX_OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(guest as usize));
    }
}

#[cfg(target_arch = "aarch64")]
fn traced_mutex_lock_enter(guest: *mut c_void, host: *mut libc::pthread_mutex_t) {
    if trace_mutex_owners()
        && TRACED_BORINGSSL_GUEST.load(std::sync::atomic::Ordering::Acquire) == guest as usize
    {
        let state = unsafe { std::ptr::read_volatile(host as *const i32) };
        eprintln!(
            "[sync-owner] instance={:#x} lock-enter guest={guest:p} tid={} state={state}",
            sync_instance(),
            unsafe { libc::gettid() }
        );
    }
}

#[cfg(target_arch = "aarch64")]
fn traced_mutex_unlock_result(
    guest: *mut c_void,
    result: c_int,
    real: usize,
    host: *mut libc::pthread_mutex_t,
) {
    if trace_mutex_owners()
        && TRACED_BORINGSSL_GUEST.load(std::sync::atomic::Ordering::Acquire) == guest as usize
    {
        let state = unsafe { std::ptr::read_volatile(host as *const i32) };
        eprintln!(
            "[sync-owner] instance={:#x} unlock-return guest={guest:p} tid={} result={result} real={real:#x} post_state={state}",
            sync_instance(),
            unsafe { libc::gettid() }
        );
    }
}

fn lock() -> std::sync::MutexGuard<'static, BTreeMap<usize, Box<HostMutex>>> {
    HOST_MUTEXES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn invalid() -> c_int {
    unsafe { *libc::__errno_location() = libc::EINVAL };
    libc::EINVAL
}

/// Native-only diagnostics for HWUI's synchronous task queue. Java stack
/// traces stop at nSetLightGeometry; these probes show whether RenderThread is
/// stuck taking its queue mutex or sleeping on its condition variable.
fn trace_render_thread(operation: &str, object: *const c_void) {
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("PENGUDROID_TRACE_SYNC").is_some());
    let all = std::env::var_os("PENGUDROID_TRACE_SYNC_ALL").is_some();
    if !*ENABLED && !all {
        return;
    }
    let mut name = [0 as libc::c_char; 64];
    unsafe {
        if libc::pthread_getname_np(libc::pthread_self(), name.as_mut_ptr(), name.len()) != 0 {
            return;
        }
    }
    let name = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_string_lossy();
    if name.contains("Render") || all {
        eprintln!("[sync] {name} {operation} object={object:p}");
    }
}

/// `PENGUDROID_TRACE_COND`: every condition-variable operation with a
/// CLOCK_MONOTONIC time, the thread and the object, to line up a `postAndWait`
/// wait on the main thread with RenderThread's `unblockUiThread` signal.
fn trace_cond(operation: &str, object: *const c_void) {
    trace_cond_host(operation, object, std::ptr::null());
}

/// The same with the host condition variable's glibc words: `wseq`, `g1`,
/// `g_refs`, `g_size`, `wrefs`, `g_signals`, to see whether a signal saw the
/// waiter that is about to sleep.
fn trace_cond_host(operation: &str, object: *const c_void, host: *const libc::pthread_cond_t) {
    if std::env::var_os("PENGUDROID_TRACE_COND").is_none() {
        return;
    }
    let state = if host.is_null() {
        String::new()
    } else {
        let words = unsafe { std::slice::from_raw_parts(host as *const u32, 12) };
        format!(
            " host=wseq:{}:{} grefs:{},{} gsize:{},{} wrefs:{} gsig:{},{}",
            words[0], words[2], words[4], words[5], words[6], words[7], words[9], words[10], words[11]
        )
    };
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    let mut name = [0 as libc::c_char; 64];
    unsafe {
        if libc::pthread_getname_np(libc::pthread_self(), name.as_mut_ptr(), name.len()) != 0 {
            return;
        }
    }
    let name = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_string_lossy();
    eprintln!(
        "[sync] ts={} {name} tid={} {operation} object={object:p}{state}",
        ts.tv_sec as u128 * 1000 + ts.tv_nsec as u128 / 1_000_000,
        unsafe { libc::gettid() }
    );
}

fn make_host(guest_attr: *const c_void) -> Option<Box<HostMutex>> {
    type AttrInit = unsafe extern "C" fn(*mut libc::pthread_mutexattr_t) -> c_int;
    type AttrType = unsafe extern "C" fn(*mut libc::pthread_mutexattr_t, c_int) -> c_int;
    type AttrDestroy = unsafe extern "C" fn(*mut libc::pthread_mutexattr_t) -> c_int;
    type Init =
        unsafe extern "C" fn(*mut libc::pthread_mutex_t, *const libc::pthread_mutexattr_t) -> c_int;

    unsafe {
        let attr_init = dlsym_next::<AttrInit>(b"pthread_mutexattr_init\0")?;
        let attr_destroy = dlsym_next::<AttrDestroy>(b"pthread_mutexattr_destroy\0")?;
        let init = dlsym_next::<Init>(b"pthread_mutex_init\0")?;
        let mut host_attr: libc::pthread_mutexattr_t = std::mem::zeroed();
        if attr_init(&mut host_attr) != 0 {
            return None;
        }
        if !guest_attr.is_null() {
            // Bionic mutexattr_t is a long whose payload is the PTHREAD_MUTEX_*
            // kind. The numeric NORMAL/RECURSIVE/ERRORCHECK values match glibc.
            let kind = *(guest_attr as *const c_int);
            let set_type = dlsym_next::<AttrType>(b"pthread_mutexattr_settype\0")?;
            if set_type(&mut host_attr, kind) != 0 {
                attr_destroy(&mut host_attr);
                return None;
            }
        }
        let mut host = Box::<HostMutex>::new(std::mem::zeroed());
        let result = init(&mut host.0, &host_attr);
        attr_destroy(&mut host_attr);
        if result != 0 {
            *libc::__errno_location() = result;
            return None;
        }
        let kind = if guest_attr.is_null() {
            0
        } else {
            *(guest_attr as *const c_int)
        };
        host.2 = std::sync::atomic::AtomicU32::new(if kind == 0 && bionic_normal_mutex_enabled() {
            MUTEX_CUSTOM
        } else {
            MUTEX_HOST
        });
        Some(host)
    }
}

type HostMutexParts = (
    *mut libc::pthread_mutex_t,
    *mut std::sync::atomic::AtomicU32,
    *mut std::sync::atomic::AtomicU32,
);

/// Return the host mutex and its optional Bionic state/mode. `create`
/// supports Bionic static initializers, which never pass through init.
fn host_mutex_parts(guest: *mut c_void, create: bool) -> HostMutexParts {
    let null = (
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    );
    if guest.is_null() {
        return null;
    }
    let mut map = lock();
    if let Some(host) = map.get_mut(&(guest as usize)) {
        return (&mut host.0, &mut host.1, &mut host.2);
    }
    if !create {
        return null;
    }
    let kind = unsafe { (*(guest as *const i32) >> 14) & 3 };
    let Some(mut host) = make_host(&kind as *const c_int as *const c_void) else {
        return null;
    };
    let pointer = &mut host.0 as *mut libc::pthread_mutex_t;
    let state = &mut host.1 as *mut std::sync::atomic::AtomicU32;
    let mode = &mut host.2 as *mut std::sync::atomic::AtomicU32;
    map.insert(guest as usize, host);
    #[cfg(target_arch = "aarch64")]
    trace_boringssl_mapping(guest, pointer);
    (pointer, state, mode)
}

fn host_mutex(guest: *mut c_void, create: bool) -> *mut libc::pthread_mutex_t {
    host_mutex_parts(guest, create).0
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_mutex_init(
    guest: *mut c_void,
    attr: *const c_void,
) -> c_int {
    if guest.is_null() {
        return invalid();
    }
    let Some(host) = make_host(attr) else {
        return unsafe { *libc::__errno_location() };
    };
    lock().insert(guest as usize, host);
    0
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_mutex_destroy(guest: *mut c_void) -> c_int {
    type Real = unsafe extern "C" fn(*mut libc::pthread_mutex_t) -> c_int;
    let Some(real) = (unsafe { dlsym_next::<Real>(b"pthread_mutex_destroy\0") }) else {
        return libc::ENOSYS;
    };
    let Some(host) = lock().remove(&(guest as usize)) else {
        return invalid();
    };
    let mut host = host;
    unsafe { real(&mut host.0) }
}

/// Development-only watchdog aid: return the glibc owner TID for BoringSSL's
/// static destructor mutex and print its raw host state. No guest bytes are
/// read or written. The symbol lookup uses the already-loaded library.
#[cfg(target_arch = "aarch64")]
pub(crate) fn dump_boringssl_destructors_mutex_owner() -> Option<libc::pid_t> {
    unsafe {
        let name = b"libcrypto.so\0";
        let handle = libc::dlopen(
            name.as_ptr() as *const libc::c_char,
            libc::RTLD_NOW | libc::RTLD_NOLOAD,
        );
        if handle.is_null() {
            return None;
        }
        let symbol = libc::dlsym(handle, b"RAND_bytes\0".as_ptr() as *const libc::c_char);
        if symbol.is_null() {
            return None;
        }
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(symbol, &mut info) == 0 || info.dli_fbase.is_null() {
            return None;
        }
        let guest = (info.dli_fbase as usize + 0x1adadc) as *mut c_void;
        for (name, offset) in [("lock", 0x1ab3d0usize), ("unlock", 0x1ab3d8usize)] {
            let target =
                std::ptr::read_volatile((info.dli_fbase as usize + offset) as *const usize);
            let mut target_info: libc::Dl_info = std::mem::zeroed();
            let resolved = if libc::dladdr(target as *const c_void, &mut target_info) != 0 {
                let file = if target_info.dli_fname.is_null() {
                    "<unknown>".into()
                } else {
                    std::ffi::CStr::from_ptr(target_info.dli_fname).to_string_lossy()
                };
                let symbol = if target_info.dli_sname.is_null() {
                    "<unknown>".into()
                } else {
                    std::ffi::CStr::from_ptr(target_info.dli_sname).to_string_lossy()
                };
                format!(
                    "{file} {symbol}+{:#x}",
                    target.wrapping_sub(target_info.dli_saddr as usize)
                )
            } else {
                "<unresolved>".into()
            };
            eprintln!("[sync] libcrypto {name} GOT={target:#x} -> {resolved}");
        }
        let host = host_mutex(guest, false);
        if host.is_null() {
            eprintln!("[sync] BoringSSL destructor mutex guest={guest:p} has no host mapping");
            return None;
        }
        let words = host as *const i32;
        let state = std::ptr::read_volatile(words);
        let count = std::ptr::read_volatile(words.add(1));
        let owner = std::ptr::read_volatile(words.add(2));
        let nusers = std::ptr::read_volatile(words.add(3));
        let kind = std::ptr::read_volatile(words.add(4));
        let spins = std::ptr::read_volatile(words.add(5));
        let tracked_owner = TRACED_MUTEX_OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&(guest as usize))
            .copied();
        let single_threaded = dlsym_next::<*mut u8>(b"__libc_single_threaded\0")
            .map(|flag| (flag, std::ptr::read_volatile(flag)));
        eprintln!(
            "[sync] instance={:#x} BoringSSL destructor mutex guest={guest:p} host={host:p} state={state} count={count} owner={owner} tracked_owner={tracked_owner:?} nusers={nusers} kind={kind} spins={spins} single_threaded={single_threaded:?}",
            sync_instance()
        );
        tracked_owner.or((owner > 0).then_some(owner))
    }
}

#[cfg(not(target_arch = "aarch64"))]
pub(crate) fn dump_boringssl_destructors_mutex_owner() -> Option<libc::pid_t> {
    None
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_mutex_lock(guest: *mut c_void) -> c_int {
    type Real = unsafe extern "C" fn(*mut libc::pthread_mutex_t) -> c_int;
    let Some(real) = (unsafe { dlsym_next::<Real>(b"pthread_mutex_lock\0") }) else {
        return libc::ENOSYS;
    };
    let (host, state, mode) = host_mutex_parts(guest, true);
    if host.is_null() {
        invalid()
    } else {
        trace_render_thread("mutex lock enter", guest);
        #[cfg(target_arch = "aarch64")]
        traced_mutex_lock_enter(guest, host);
        let result = unsafe { lock_with_mode(real, host, &*state, &*mode) };
        #[cfg(target_arch = "aarch64")]
        traced_mutex_lock_acquired(guest, result);
        trace_render_thread("mutex lock return", guest);
        result
    }
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_mutex_trylock(guest: *mut c_void) -> c_int {
    type Real = unsafe extern "C" fn(*mut libc::pthread_mutex_t) -> c_int;
    let Some(real) = (unsafe { dlsym_next::<Real>(b"pthread_mutex_trylock\0") }) else {
        return libc::ENOSYS;
    };
    let (host, state, mode) = host_mutex_parts(guest, true);
    if host.is_null() {
        invalid()
    } else {
        let result = unsafe { trylock_with_mode(real, host, &*state, &*mode) };
        #[cfg(target_arch = "aarch64")]
        traced_mutex_lock_acquired(guest, result);
        result
    }
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_mutex_unlock(guest: *mut c_void) -> c_int {
    type Real = unsafe extern "C" fn(*mut libc::pthread_mutex_t) -> c_int;
    let Some(real) = (unsafe { dlsym_next::<Real>(b"pthread_mutex_unlock\0") }) else {
        return libc::ENOSYS;
    };
    let (host, state, mode) = host_mutex_parts(guest, false);
    if host.is_null() {
        invalid()
    } else {
        trace_render_thread("mutex unlock", guest);
        #[cfg(target_arch = "aarch64")]
        trace_indicator_destructor(guest);
        #[cfg(target_arch = "aarch64")]
        traced_mutex_unlocking(guest);
        let result = if unsafe { &*mode }.load(std::sync::atomic::Ordering::Acquire) == MUTEX_CUSTOM
        {
            host_futex_unlock(unsafe { &*state })
        } else {
            unsafe { real(host) }
        };
        #[cfg(target_arch = "aarch64")]
        trace_indicator_value(guest);
        #[cfg(target_arch = "aarch64")]
        traced_mutex_unlock_result(guest, result, real as usize, host);
        result
    }
}

#[no_mangle]
pub unsafe extern "C" fn pthread_mutex_timedlock(
    guest: *mut c_void,
    timeout: *const libc::timespec,
) -> c_int {
    type Real = unsafe extern "C" fn(*mut libc::pthread_mutex_t, *const libc::timespec) -> c_int;
    let Some(real) = (unsafe { dlsym_next::<Real>(b"pthread_mutex_timedlock\0") }) else {
        return libc::ENOSYS;
    };
    let (host, state, mode) = host_mutex_parts(guest, true);
    if host.is_null() {
        invalid()
    } else {
        let state = unsafe { &*state };
        let mode = unsafe { &*mode };
        if mode.load(std::sync::atomic::Ordering::Acquire) == MUTEX_CUSTOM {
            let result = host_futex_timedlock(state, libc::CLOCK_REALTIME, timeout);
            if result != 0 {
                return result;
            }
            if mode.load(std::sync::atomic::Ordering::Acquire) == MUTEX_CUSTOM {
                return 0;
            }
            host_futex_unlock(state);
        }
        wait_for_cond_transition(mode);
        unsafe { real(host, timeout) }
    }
}

#[no_mangle]
pub unsafe extern "C" fn pthread_mutex_clocklock(
    guest: *mut c_void,
    clock: libc::clockid_t,
    timeout: *const libc::timespec,
) -> c_int {
    type Real = unsafe extern "C" fn(
        *mut libc::pthread_mutex_t,
        libc::clockid_t,
        *const libc::timespec,
    ) -> c_int;
    let Some(real) = (unsafe { dlsym_next::<Real>(b"pthread_mutex_clocklock\0") }) else {
        return libc::ENOSYS;
    };
    let (host, state, mode) = host_mutex_parts(guest, true);
    if host.is_null() {
        invalid()
    } else {
        let state = unsafe { &*state };
        let mode = unsafe { &*mode };
        if mode.load(std::sync::atomic::Ordering::Acquire) == MUTEX_CUSTOM {
            let result = host_futex_timedlock(state, clock, timeout);
            if result != 0 {
                return result;
            }
            if mode.load(std::sync::atomic::Ordering::Acquire) == MUTEX_CUSTOM {
                return 0;
            }
            host_futex_unlock(state);
        }
        wait_for_cond_transition(mode);
        unsafe { real(host, clock, timeout) }
    }
}

#[no_mangle]
pub unsafe extern "C" fn pthread_mutex_timedlock_monotonic_np(
    guest: *mut c_void,
    timeout: *const libc::timespec,
) -> c_int {
    unsafe { pthread_mutex_clocklock(guest, libc::CLOCK_MONOTONIC, timeout) }
}

#[repr(C, align(8))]
struct HostCond(libc::pthread_cond_t);

static HOST_CONDS: LazyLock<Mutex<BTreeMap<usize, Box<HostCond>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn cond_lock() -> std::sync::MutexGuard<'static, BTreeMap<usize, Box<HostCond>>> {
    HOST_CONDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

unsafe fn host_cond_symbol<T: Copy>(name: &[u8]) -> Option<T> {
    // Older x86-64 glibc's unversioned RTLD_NEXT lookup can select the
    // GLIBC_2.2.5 compatibility ABI, which does not support a custom clock.
    // Resolve the whole condvar family against one ABI.
    #[cfg(all(target_arch = "x86_64", target_env = "gnu"))]
    {
        let symbol = unsafe {
            libc::dlvsym(libc::RTLD_NEXT, name.as_ptr().cast(), c"GLIBC_2.3.2".as_ptr())
        };
        if !symbol.is_null() {
            return Some(unsafe { std::mem::transmute_copy(&symbol) });
        }
        return None;
    }
    #[cfg(not(all(target_arch = "x86_64", target_env = "gnu")))]
    unsafe {
        dlsym_next(name)
    }
}

fn host_cond(guest: *mut c_void, create: bool) -> *mut libc::pthread_cond_t {
    host_cond_with_clock(guest, create, libc::CLOCK_REALTIME)
}

fn host_cond_with_clock(
    guest: *mut c_void,
    create: bool,
    clock: libc::clockid_t,
) -> *mut libc::pthread_cond_t {
    if guest.is_null() {
        return std::ptr::null_mut();
    }
    let mut map = cond_lock();
    if let Some(host) = map.get_mut(&(guest as usize)) {
        return &mut host.0;
    }
    if !create {
        return std::ptr::null_mut();
    }
    type Init =
        unsafe extern "C" fn(*mut libc::pthread_cond_t, *const libc::pthread_condattr_t) -> c_int;
    let Some(init) = (unsafe { host_cond_symbol::<Init>(b"pthread_cond_init\0") }) else {
        return std::ptr::null_mut();
    };
    let mut host = Box::<HostCond>::new(unsafe { std::mem::zeroed() });
    let result = if clock == libc::CLOCK_REALTIME {
        unsafe { init(&mut host.0, std::ptr::null()) }
    } else {
        // Condvars are backed by a process-local map. Preserve the clock,
        // not an optional process-shared bit from the guest attr.
        unsafe {
            let mut attr: libc::pthread_condattr_t = std::mem::zeroed();
            if libc::pthread_condattr_init(&mut attr) != 0 {
                return std::ptr::null_mut();
            }
            let set = libc::pthread_condattr_setclock(&mut attr, clock);
            let result = if set == 0 { init(&mut host.0, &attr) } else { set };
            libc::pthread_condattr_destroy(&mut attr);
            result
        }
    };
    if result != 0 {
        return std::ptr::null_mut();
    }
    let pointer = &mut host.0 as *mut libc::pthread_cond_t;
    map.insert(guest as usize, host);
    pointer
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_cond_init(
    guest: *mut c_void,
    attr: *const c_void,
) -> c_int {
    if guest.is_null() {
        return invalid();
    }
    // The guest's condattr functions currently resolve to glibc, and
    // Bionic also encodes CLOCK_MONOTONIC in bit 1 of the low word.
    let mut clock = libc::CLOCK_REALTIME;
    if !attr.is_null() {
        let rc = unsafe { libc::pthread_condattr_getclock(attr.cast(), &mut clock) };
        if rc != 0 {
            return rc;
        }
    }
    if host_cond_with_clock(guest, true, clock).is_null() {
        invalid()
    } else {
        0
    }
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_cond_destroy(guest: *mut c_void) -> c_int {
    type Real = unsafe extern "C" fn(*mut libc::pthread_cond_t) -> c_int;
    let Some(real) = (unsafe { host_cond_symbol::<Real>(b"pthread_cond_destroy\0") }) else {
        return libc::ENOSYS;
    };
    let Some(host) = cond_lock().remove(&(guest as usize)) else {
        return invalid();
    };
    let mut host = host;
    unsafe { real(&mut host.0) }
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_cond_signal(guest: *mut c_void) -> c_int {
    type Real = unsafe extern "C" fn(*mut libc::pthread_cond_t) -> c_int;
    let Some(real) = (unsafe { host_cond_symbol::<Real>(b"pthread_cond_signal\0") }) else {
        return libc::ENOSYS;
    };
    let host = host_cond(guest, true);
    if host.is_null() {
        invalid()
    } else {
        trace_cond_host("cond signal", guest, host);
        unsafe { real(host) }
    }
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_cond_broadcast(guest: *mut c_void) -> c_int {
    type Real = unsafe extern "C" fn(*mut libc::pthread_cond_t) -> c_int;
    let Some(real) = (unsafe { host_cond_symbol::<Real>(b"pthread_cond_broadcast\0") }) else {
        return libc::ENOSYS;
    };
    let host = host_cond(guest, true);
    if host.is_null() {
        invalid()
    } else {
        trace_cond("cond broadcast", guest);
        unsafe { real(host) }
    }
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_cond_wait(
    cond: *mut c_void,
    mutex: *mut c_void,
) -> c_int {
    type Real = unsafe extern "C" fn(*mut c_void, *mut libc::pthread_mutex_t) -> c_int;
    let Some(real) = (unsafe { host_cond_symbol::<Real>(b"pthread_cond_wait\0") }) else {
        return libc::ENOSYS;
    };
    let host = unsafe { prepare_cond_mutex(mutex) };
    let host_cond = host_cond(cond, true);
    if host.is_null() || host_cond.is_null() {
        invalid()
    } else {
        trace_cond_host("cond wait enter", cond, host_cond);
        if std::env::var_os("PENGUDROID_TRACE_SYNC_ALL").is_some() {
            eprintln!("[sync] cond={cond:p} host_cond={host_cond:p} guest_mutex={mutex:p} host_mutex={host:p}");
        }
        let result = unsafe { real(host_cond as *mut c_void, host) };
        trace_cond_host(&format!("cond wait return {result}"), cond, host_cond);
        result
    }
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_cond_timedwait(
    cond: *mut c_void,
    mutex: *mut c_void,
    timeout: *const libc::timespec,
) -> c_int {
    type Real = unsafe extern "C" fn(
        *mut c_void,
        *mut libc::pthread_mutex_t,
        *const libc::timespec,
    ) -> c_int;
    let Some(real) = (unsafe { host_cond_symbol::<Real>(b"pthread_cond_timedwait\0") }) else {
        return libc::ENOSYS;
    };
    let host = unsafe { prepare_cond_mutex(mutex) };
    let host_cond = host_cond(cond, true);
    if host.is_null() || host_cond.is_null() {
        invalid()
    } else {
        trace_render_thread("cond timedwait enter", cond);
        let result = unsafe { real(host_cond as *mut c_void, host, timeout) };
        trace_render_thread("cond timedwait return", cond);
        result
    }
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_bionic_pthread_cond_clockwait(
    cond: *mut c_void,
    mutex: *mut c_void,
    clock: libc::clockid_t,
    timeout: *const libc::timespec,
) -> c_int {
    type Real = unsafe extern "C" fn(
        *mut c_void,
        *mut libc::pthread_mutex_t,
        libc::clockid_t,
        *const libc::timespec,
    ) -> c_int;
    let Some(real) = (unsafe { dlsym_next::<Real>(b"pthread_cond_clockwait\0") }) else {
        return libc::ENOSYS;
    };
    let host = unsafe { prepare_cond_mutex(mutex) };
    let host_cond = host_cond(cond, true);
    if host.is_null() || host_cond.is_null() {
        invalid()
    } else {
        trace_render_thread("cond clockwait enter", cond);
        let result = unsafe { real(host_cond as *mut c_void, host, clock, timeout) };
        trace_render_thread("cond clockwait return", cond);
        result
    }
}

#[no_mangle]
pub unsafe extern "C" fn pthread_cond_timedwait_monotonic_np(
    cond: *mut c_void,
    mutex: *mut c_void,
    timeout: *const libc::timespec,
) -> c_int {
    unsafe {
        __pengudroid_bionic_pthread_cond_clockwait(cond, mutex, libc::CLOCK_MONOTONIC, timeout)
    }
}

// Host Mesa/GLVND/LLVM are loaded into the same process, but their pthread
// objects have glibc layouts and must never enter the Bionic side tables.
// Android references are made unversioned by de-bionic, whereas host DSOs keep
// GLIBC symbol versions. Exporting direct GLIBC aliases gives the loader an
// exact, ABI-safe boundary without guessing an ABI from a pointer's contents.
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
macro_rules! host_mutex_one_arg {
    ($name:ident, $symbol:literal) => {
        #[no_mangle]
        unsafe extern "C" fn $name(mutex: *mut c_void) -> c_int {
            type Real = unsafe extern "C" fn(*mut libc::pthread_mutex_t) -> c_int;
            let Some(real) = dlsym_next::<Real>($symbol) else {
                return libc::ENOSYS;
            };
            real(mutex as *mut libc::pthread_mutex_t)
        }
    };
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
host_mutex_one_arg!(
    __pengudroid_host_pthread_mutex_lock,
    b"pthread_mutex_lock\0"
);
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
host_mutex_one_arg!(
    __pengudroid_host_pthread_mutex_unlock,
    b"pthread_mutex_unlock\0"
);
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
host_mutex_one_arg!(
    __pengudroid_host_pthread_mutex_trylock,
    b"pthread_mutex_trylock\0"
);
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
host_mutex_one_arg!(
    __pengudroid_host_pthread_mutex_destroy,
    b"pthread_mutex_destroy\0"
);

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
#[no_mangle]
unsafe extern "C" fn __pengudroid_host_pthread_mutex_init(
    mutex: *mut c_void,
    attr: *const c_void,
) -> c_int {
    type Real =
        unsafe extern "C" fn(*mut libc::pthread_mutex_t, *const libc::pthread_mutexattr_t) -> c_int;
    let Some(real) = dlsym_next::<Real>(b"pthread_mutex_init\0") else {
        return libc::ENOSYS;
    };
    real(
        mutex as *mut libc::pthread_mutex_t,
        attr as *const libc::pthread_mutexattr_t,
    )
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
macro_rules! host_cond_wait {
    ($name:ident, $symbol:literal, $(($arg:ident, $ty:ty)),*) => {
        #[no_mangle]
        unsafe extern "C" fn $name(
            cond: *mut c_void,
            mutex: *mut c_void,
            $($arg: $ty),*
        ) -> c_int {
            type Real = unsafe extern "C" fn(
                *mut libc::pthread_cond_t,
                *mut libc::pthread_mutex_t,
                $($ty),*
            ) -> c_int;
            let Some(real) = dlsym_next::<Real>($symbol) else {
                return libc::ENOSYS;
            };
            real(
                cond as *mut libc::pthread_cond_t,
                mutex as *mut libc::pthread_mutex_t,
                $($arg),*
            )
        }
    };
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
macro_rules! host_cond_one_arg {
    ($name:ident, $symbol:literal) => {
        #[no_mangle]
        unsafe extern "C" fn $name(cond: *mut c_void) -> c_int {
            type Real = unsafe extern "C" fn(*mut libc::pthread_cond_t) -> c_int;
            let Some(real) = dlsym_next::<Real>($symbol) else {
                return libc::ENOSYS;
            };
            real(cond as *mut libc::pthread_cond_t)
        }
    };
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
host_cond_one_arg!(
    __pengudroid_host_pthread_cond_signal,
    b"pthread_cond_signal\0"
);
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
host_cond_one_arg!(
    __pengudroid_host_pthread_cond_broadcast,
    b"pthread_cond_broadcast\0"
);
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
host_cond_one_arg!(
    __pengudroid_host_pthread_cond_destroy,
    b"pthread_cond_destroy\0"
);

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
#[no_mangle]
unsafe extern "C" fn __pengudroid_host_pthread_cond_init(
    cond: *mut c_void,
    attr: *const c_void,
) -> c_int {
    type Real = unsafe extern "C" fn(*mut libc::pthread_cond_t, *const c_void) -> c_int;
    let Some(real) = dlsym_next::<Real>(b"pthread_cond_init\0") else {
        return libc::ENOSYS;
    };
    real(cond as *mut libc::pthread_cond_t, attr)
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
host_cond_wait!(__pengudroid_host_pthread_cond_wait, b"pthread_cond_wait\0",);
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
host_cond_wait!(
    __pengudroid_host_pthread_cond_timedwait,
    b"pthread_cond_timedwait\0",
    (timeout, *const libc::timespec)
);
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
host_cond_wait!(
    __pengudroid_host_pthread_cond_clockwait,
    b"pthread_cond_clockwait\0",
    (clock, libc::clockid_t),
    (timeout, *const libc::timespec)
);

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
#[no_mangle]
unsafe extern "C" fn __pengudroid_host_pthread_attr_init(attr: *mut c_void) -> c_int {
    type Real = unsafe extern "C" fn(*mut libc::pthread_attr_t) -> c_int;
    let Some(real) = dlsym_next::<Real>(b"pthread_attr_init\0") else {
        return libc::ENOSYS;
    };
    real(attr as *mut libc::pthread_attr_t)
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
#[no_mangle]
unsafe extern "C" fn __pengudroid_host_pthread_attr_destroy(attr: *mut c_void) -> c_int {
    type Real = unsafe extern "C" fn(*mut libc::pthread_attr_t) -> c_int;
    let Some(real) = dlsym_next::<Real>(b"pthread_attr_destroy\0") else {
        return libc::ENOSYS;
    };
    real(attr as *mut libc::pthread_attr_t)
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
#[no_mangle]
unsafe extern "C" fn __pengudroid_host_pthread_create(
    thread: *mut libc::pthread_t,
    attr: *const c_void,
    start: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    arg: *mut c_void,
) -> c_int {
    type Real = unsafe extern "C" fn(
        *mut libc::pthread_t,
        *const libc::pthread_attr_t,
        Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
        *mut c_void,
    ) -> c_int;
    let Some(real) = dlsym_next::<Real>(b"pthread_create\0") else {
        return libc::ENOSYS;
    };
    real(thread, attr as *const libc::pthread_attr_t, start, arg)
}

#[cfg(target_arch = "aarch64")]
std::arch::global_asm!(
    r#"
    .symver __pengudroid_bionic_pthread_mutex_lock, pthread_mutex_lock@@LIBC
    .symver __pengudroid_bionic_pthread_mutex_unlock, pthread_mutex_unlock@@LIBC
    .symver __pengudroid_bionic_pthread_mutex_trylock, pthread_mutex_trylock@@LIBC
    .symver __pengudroid_bionic_pthread_mutex_destroy, pthread_mutex_destroy@@LIBC
    .symver __pengudroid_bionic_pthread_mutex_init, pthread_mutex_init@@LIBC
    .symver __pengudroid_bionic_pthread_cond_init, pthread_cond_init@@LIBC
    .symver __pengudroid_bionic_pthread_cond_destroy, pthread_cond_destroy@@LIBC
    .symver __pengudroid_bionic_pthread_cond_signal, pthread_cond_signal@@LIBC
    .symver __pengudroid_bionic_pthread_cond_broadcast, pthread_cond_broadcast@@LIBC
    .symver __pengudroid_bionic_pthread_cond_wait, pthread_cond_wait@@LIBC
    .symver __pengudroid_bionic_pthread_cond_timedwait, pthread_cond_timedwait@@LIBC
    .symver __pengudroid_bionic_pthread_cond_clockwait, pthread_cond_clockwait@@LIBC
    .symver __pengudroid_bionic_pthread_attr_init, pthread_attr_init@@LIBC
    .symver __pengudroid_bionic_pthread_attr_destroy, pthread_attr_destroy@@LIBC
    .symver __pengudroid_bionic_pthread_create, pthread_create@@LIBC

    .symver __pengudroid_host_pthread_mutex_lock, pthread_mutex_lock@GLIBC_2.17
    .symver __pengudroid_host_pthread_mutex_unlock, pthread_mutex_unlock@GLIBC_2.17
    .symver __pengudroid_host_pthread_mutex_trylock, pthread_mutex_trylock@GLIBC_2.17
    .symver __pengudroid_host_pthread_mutex_destroy, pthread_mutex_destroy@GLIBC_2.17
    .symver __pengudroid_host_pthread_mutex_init, pthread_mutex_init@GLIBC_2.17
    .symver __pengudroid_host_pthread_cond_init, pthread_cond_init@GLIBC_2.17
    .symver __pengudroid_host_pthread_cond_destroy, pthread_cond_destroy@GLIBC_2.17
    .symver __pengudroid_host_pthread_cond_signal, pthread_cond_signal@GLIBC_2.17
    .symver __pengudroid_host_pthread_cond_broadcast, pthread_cond_broadcast@GLIBC_2.17
    .symver __pengudroid_host_pthread_cond_wait, pthread_cond_wait@GLIBC_2.17
    .symver __pengudroid_host_pthread_cond_timedwait, pthread_cond_timedwait@GLIBC_2.17
    .symver __pengudroid_host_pthread_cond_clockwait, pthread_cond_clockwait@GLIBC_2.30
    .symver __pengudroid_host_pthread_cond_clockwait, pthread_cond_clockwait@GLIBC_2.34
    .symver __pengudroid_host_pthread_attr_init, pthread_attr_init@GLIBC_2.17
    .symver __pengudroid_host_pthread_attr_destroy, pthread_attr_destroy@GLIBC_2.17
    .symver __pengudroid_host_pthread_create, pthread_create@GLIBC_2.17
    .symver __pengudroid_host_pthread_create, pthread_create@GLIBC_2.34
"#
);

// ARM32 host libraries use GLIBC_2.4 as their baseline pthread symbol
// version. Android references remain unversioned after de-bionic and use the
// plain Rust exports below; host DSOs bind these explicit glibc aliases.
#[cfg(target_arch = "arm")]
std::arch::global_asm!(
    r#"
    .symver __pengudroid_host_pthread_mutex_lock, pthread_mutex_lock@GLIBC_2.4
    .symver __pengudroid_host_pthread_mutex_unlock, pthread_mutex_unlock@GLIBC_2.4
    .symver __pengudroid_host_pthread_mutex_trylock, pthread_mutex_trylock@GLIBC_2.4
    .symver __pengudroid_host_pthread_mutex_destroy, pthread_mutex_destroy@GLIBC_2.4
    .symver __pengudroid_host_pthread_mutex_init, pthread_mutex_init@GLIBC_2.4
    .symver __pengudroid_host_pthread_cond_init, pthread_cond_init@GLIBC_2.4
    .symver __pengudroid_host_pthread_cond_destroy, pthread_cond_destroy@GLIBC_2.4
    .symver __pengudroid_host_pthread_cond_signal, pthread_cond_signal@GLIBC_2.4
    .symver __pengudroid_host_pthread_cond_broadcast, pthread_cond_broadcast@GLIBC_2.4
    .symver __pengudroid_host_pthread_cond_wait, pthread_cond_wait@GLIBC_2.4
    .symver __pengudroid_host_pthread_cond_timedwait, pthread_cond_timedwait@GLIBC_2.4
    .symver __pengudroid_host_pthread_cond_clockwait, pthread_cond_clockwait@GLIBC_2.30
    .symver __pengudroid_host_pthread_cond_clockwait, pthread_cond_clockwait@GLIBC_2.34
    .symver __pengudroid_host_pthread_attr_init, pthread_attr_init@GLIBC_2.4
    .symver __pengudroid_host_pthread_attr_destroy, pthread_attr_destroy@GLIBC_2.4
    .symver __pengudroid_host_pthread_create, pthread_create@GLIBC_2.4
    .symver __pengudroid_host_pthread_create, pthread_create@GLIBC_2.34
"#
);

// Keep the original unversioned exports on x86_64, where Digitalis enters
// the shim through its bridge rather than through an AArch64 LIBC lookup.
// The test configuration also exposes plain Rust names to the unit tests.
macro_rules! bionic_one_arg_alias {
    ($name:ident, $implementation:ident) => {
        #[cfg(any(not(target_arch = "aarch64"), test))]
        #[cfg_attr(not(target_arch = "aarch64"), no_mangle)]
        pub unsafe extern "C" fn $name(pointer: *mut c_void) -> c_int {
            $implementation(pointer)
        }
    };
}
bionic_one_arg_alias!(pthread_attr_init, __pengudroid_bionic_pthread_attr_init);
bionic_one_arg_alias!(
    pthread_attr_destroy,
    __pengudroid_bionic_pthread_attr_destroy
);
bionic_one_arg_alias!(pthread_mutex_lock, __pengudroid_bionic_pthread_mutex_lock);
bionic_one_arg_alias!(
    pthread_mutex_trylock,
    __pengudroid_bionic_pthread_mutex_trylock
);
bionic_one_arg_alias!(
    pthread_mutex_unlock,
    __pengudroid_bionic_pthread_mutex_unlock
);
bionic_one_arg_alias!(
    pthread_mutex_destroy,
    __pengudroid_bionic_pthread_mutex_destroy
);

#[cfg(any(not(target_arch = "aarch64"), test))]
#[cfg_attr(not(target_arch = "aarch64"), no_mangle)]
pub unsafe extern "C" fn pthread_mutex_init(pointer: *mut c_void, attr: *const c_void) -> c_int {
    __pengudroid_bionic_pthread_mutex_init(pointer, attr)
}

#[cfg(any(not(target_arch = "aarch64"), test))]
#[cfg_attr(not(target_arch = "aarch64"), no_mangle)]
pub unsafe extern "C" fn pthread_cond_init(cond: *mut c_void, attr: *const c_void) -> c_int {
    __pengudroid_bionic_pthread_cond_init(cond, attr)
}

#[cfg(any(not(target_arch = "aarch64"), test))]
#[cfg_attr(not(target_arch = "aarch64"), no_mangle)]
pub unsafe extern "C" fn pthread_cond_destroy(cond: *mut c_void) -> c_int {
    __pengudroid_bionic_pthread_cond_destroy(cond)
}

#[cfg(any(not(target_arch = "aarch64"), test))]
#[cfg_attr(not(target_arch = "aarch64"), no_mangle)]
pub unsafe extern "C" fn pthread_cond_signal(cond: *mut c_void) -> c_int {
    __pengudroid_bionic_pthread_cond_signal(cond)
}

#[cfg(any(not(target_arch = "aarch64"), test))]
#[cfg_attr(not(target_arch = "aarch64"), no_mangle)]
pub unsafe extern "C" fn pthread_cond_broadcast(cond: *mut c_void) -> c_int {
    __pengudroid_bionic_pthread_cond_broadcast(cond)
}

#[cfg(any(not(target_arch = "aarch64"), test))]
#[cfg_attr(not(target_arch = "aarch64"), no_mangle)]
pub unsafe extern "C" fn pthread_cond_wait(cond: *mut c_void, mutex: *mut c_void) -> c_int {
    __pengudroid_bionic_pthread_cond_wait(cond, mutex)
}

#[cfg(any(not(target_arch = "aarch64"), test))]
#[cfg_attr(not(target_arch = "aarch64"), no_mangle)]
pub unsafe extern "C" fn pthread_cond_timedwait(
    cond: *mut c_void,
    mutex: *mut c_void,
    timeout: *const libc::timespec,
) -> c_int {
    __pengudroid_bionic_pthread_cond_timedwait(cond, mutex, timeout)
}

#[cfg(any(not(target_arch = "aarch64"), test))]
#[cfg_attr(not(target_arch = "aarch64"), no_mangle)]
pub unsafe extern "C" fn pthread_cond_clockwait(
    cond: *mut c_void,
    mutex: *mut c_void,
    clock: libc::clockid_t,
    timeout: *const libc::timespec,
) -> c_int {
    __pengudroid_bionic_pthread_cond_clockwait(cond, mutex, clock, timeout)
}

#[cfg(any(not(target_arch = "aarch64"), test))]
#[cfg_attr(not(target_arch = "aarch64"), no_mangle)]
pub unsafe extern "C" fn pthread_create(
    thread: *mut libc::pthread_t,
    attr: *const c_void,
    start: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    arg: *mut c_void,
) -> c_int {
    __pengudroid_bionic_pthread_create(thread, attr, start, arg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    struct BionicMutexWithCanary {
        bytes: [u8; 40],
        canary: [u8; 16],
    }

    #[test]
    fn bionic_attribute_does_not_overwrite_its_canary() {
        let mut bytes = [0xa5u8; 72];
        unsafe {
            assert_eq!(pthread_attr_init(bytes.as_mut_ptr() as *mut c_void), 0);
            assert_eq!(pthread_attr_destroy(bytes.as_mut_ptr() as *mut c_void), 0);
        }
        assert_eq!(&bytes[BIONIC_ATTR_SIZE..], &[0xa5u8; 16]);
    }

    #[test]
    fn recursive_static_initializer_keeps_its_type() {
        let mut guest = BionicMutexWithCanary {
            bytes: [0; 40],
            canary: [0x5a; 16],
        };
        guest.bytes[..4].copy_from_slice(&(1i32 << 14).to_ne_bytes());
        let pointer = guest.bytes.as_mut_ptr() as *mut c_void;
        unsafe {
            assert_eq!(pthread_mutex_lock(pointer), 0);
            assert_eq!(pthread_mutex_lock(pointer), 0);
            assert_eq!(pthread_mutex_unlock(pointer), 0);
            assert_eq!(pthread_mutex_unlock(pointer), 0);
            assert_eq!(pthread_mutex_destroy(pointer), 0);
        }
        assert_eq!(guest.canary, [0x5a; 16]);
    }

    #[test]
    fn bionic_mutex_does_not_overwrite_its_canary() {
        let mut guest = BionicMutexWithCanary {
            bytes: [0; 40],
            canary: [0x5a; 16],
        };
        let pointer = guest.bytes.as_mut_ptr() as *mut c_void;
        unsafe {
            assert_eq!(pthread_mutex_lock(pointer), 0); // static initializer
            assert_eq!(pthread_mutex_trylock(pointer), libc::EBUSY);
            assert_eq!(pthread_mutex_unlock(pointer), 0);
            assert_eq!(pthread_mutex_init(pointer, std::ptr::null()), 0);
            assert_eq!(pthread_mutex_lock(pointer), 0);
            assert_eq!(pthread_mutex_unlock(pointer), 0);
            assert_eq!(pthread_mutex_destroy(pointer), 0);
        }
        assert_eq!(guest.bytes, [0; 40]);
        assert_eq!(guest.canary, [0x5a; 16]);
    }

    #[test]
    fn custom_normal_mutex_and_cond_transition_exclude_threads() {
        use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
        let state = AtomicU32::new(0);
        let mode = AtomicU32::new(MUTEX_CUSTOM);
        let mut host: libc::pthread_mutex_t = unsafe { std::mem::zeroed() };
        let mut cond: libc::pthread_cond_t = unsafe { std::mem::zeroed() };
        unsafe {
            assert_eq!(libc::pthread_mutex_init(&mut host, std::ptr::null()), 0);
            assert_eq!(libc::pthread_cond_init(&mut cond, std::ptr::null()), 0);
        }
        assert_eq!(host_futex_lock(&state), 0);
        let host_ptr = &mut host as *mut libc::pthread_mutex_t as usize;
        let state_ptr = &state as *const AtomicU32 as usize;
        let mode_ptr = &mode as *const AtomicU32 as usize;
        let entered = AtomicUsize::new(0);
        let entered_ptr = &entered as *const AtomicUsize as usize;
        std::thread::scope(|scope| {
            scope.spawn(move || unsafe {
                let host = host_ptr as *mut libc::pthread_mutex_t;
                let state = &*(state_ptr as *const AtomicU32);
                let mode = &*(mode_ptr as *const AtomicU32);
                assert_eq!(
                    lock_with_mode(libc::pthread_mutex_lock, host, state, mode),
                    0
                );
                (*(entered_ptr as *const AtomicUsize)).store(1, Ordering::Release);
                assert_eq!(libc::pthread_mutex_unlock(host), 0);
            });
            unsafe {
                assert_eq!(prepare_cond_mutex_parts(&mut host, &state, &mode), 0);
                assert_eq!(mode.load(Ordering::Acquire), MUTEX_HOST);
                let mut timeout: libc::timespec = std::mem::zeroed();
                assert_eq!(libc::clock_gettime(libc::CLOCK_REALTIME, &mut timeout), 0);
                timeout.tv_nsec += 200_000_000;
                if timeout.tv_nsec >= 1_000_000_000 {
                    timeout.tv_sec += 1;
                    timeout.tv_nsec -= 1_000_000_000;
                }
                let wait_result = libc::pthread_cond_timedwait(&mut cond, &mut host, &timeout);
                assert!(wait_result == 0 || wait_result == libc::ETIMEDOUT);
                assert_eq!(libc::pthread_mutex_unlock(&mut host), 0);
            }
        });
        assert_eq!(entered.load(Ordering::Acquire), 1);
        assert_eq!(state.load(Ordering::Acquire), 0);
    }

    #[test]
    fn bionic_cond_timedwait_uses_the_initialized_clock() {
        for clock in [libc::CLOCK_MONOTONIC, libc::CLOCK_REALTIME] {
            let mut cond_storage = 0u64;
            let mut mutex_storage = 0u64;
            let cond = (&mut cond_storage as *mut u64).cast();
            let mutex = (&mut mutex_storage as *mut u64).cast();
            unsafe {
                let mut attr: libc::pthread_condattr_t = std::mem::zeroed();
                assert_eq!(libc::pthread_condattr_init(&mut attr), 0);
                assert_eq!(libc::pthread_condattr_setclock(&mut attr, clock), 0);
                assert_eq!(
                    __pengudroid_bionic_pthread_cond_init(cond, (&raw const attr).cast()),
                    0
                );
                assert_eq!(libc::pthread_condattr_destroy(&mut attr), 0);
                assert_eq!(pthread_mutex_lock(mutex), 0);
                let start = std::time::Instant::now();
                let mut deadline: libc::timespec = std::mem::zeroed();
                assert_eq!(libc::clock_gettime(clock, &mut deadline), 0);
                deadline.tv_nsec += 25_000_000;
                if deadline.tv_nsec >= 1_000_000_000 {
                    deadline.tv_nsec -= 1_000_000_000;
                    deadline.tv_sec += 1;
                }
                assert_eq!(
                    __pengudroid_bionic_pthread_cond_timedwait(cond, mutex, &deadline),
                    libc::ETIMEDOUT
                );
                assert!(start.elapsed() >= std::time::Duration::from_millis(20));
                assert_eq!(pthread_mutex_unlock(mutex), 0);
                assert_eq!(__pengudroid_bionic_pthread_cond_destroy(cond), 0);
                assert_eq!(pthread_mutex_destroy(mutex), 0);
            }
        }
    }

    #[test]
    fn bionic_cond_uses_an_aligned_host_object_without_guest_writes() {
        let mut storage = [0xa5u8; 64];
        let guest = unsafe { storage.as_mut_ptr().add(4) } as *mut c_void;
        assert_eq!((guest as usize) % 8, 4);
        unsafe {
            assert_eq!(pthread_cond_init(guest, std::ptr::null()), 0);
            let host = host_cond(guest, false);
            assert!(!host.is_null());
            assert_eq!((host as usize) % 8, 0);
            assert_eq!(pthread_cond_signal(guest), 0);
            assert_eq!(pthread_cond_broadcast(guest), 0);
            assert_eq!(pthread_cond_destroy(guest), 0);
        }
        assert_eq!(storage, [0xa5u8; 64]);
    }
}
