//! Unify Hybris/Bionic pthread keys with the host glibc key allocator.
//!
//! The LIBC exports satisfy Hybris' Bionic references and branch to explicitly
//! versioned host-glibc implementations. Counters are deliberately tiny and
//! allocation-free so gleshim can verify whether an internal-Hybris DSO really
//! resolves pthread calls through this bridge instead of assuming it does.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
std::arch::global_asm!(
    r#"
    .symver pengudroid_hybris_key_create, pthread_key_create@LIBC
    .symver pengudroid_hybris_key_delete, pthread_key_delete@LIBC
    .symver pengudroid_hybris_getspecific, pthread_getspecific@LIBC
    .symver pengudroid_hybris_setspecific, pthread_setspecific@LIBC
    .symver pengudroid_hybris_once, pthread_once@LIBC
    .symver __pengudroid_host_key_create, pthread_key_create@GLIBC_2.34
    .symver __pengudroid_host_key_delete, pthread_key_delete@GLIBC_2.34
    .symver __pengudroid_host_getspecific, pthread_getspecific@GLIBC_2.34
    .symver __pengudroid_host_setspecific, pthread_setspecific@GLIBC_2.34
    .symver __pengudroid_host_once, pthread_once@GLIBC_2.34
"#
);

#[cfg(target_arch = "arm")]
std::arch::global_asm!(
    r#"
    .symver pengudroid_hybris_key_create, pthread_key_create@LIBC
    .symver pengudroid_hybris_key_delete, pthread_key_delete@LIBC
    .symver pengudroid_hybris_getspecific, pthread_getspecific@LIBC
    .symver pengudroid_hybris_setspecific, pthread_setspecific@LIBC
    .symver pengudroid_hybris_once, pthread_once@LIBC
    .symver __pengudroid_host_key_create, pthread_key_create@GLIBC_2.4
    .symver __pengudroid_host_key_delete, pthread_key_delete@GLIBC_2.4
    .symver __pengudroid_host_getspecific, pthread_getspecific@GLIBC_2.4
    .symver __pengudroid_host_setspecific, pthread_setspecific@GLIBC_2.4
    .symver __pengudroid_host_once, pthread_once@GLIBC_2.4
"#
);

extern "C" {
    #[link_name = "__pengudroid_host_key_create"]
    fn host_key_create(
        key: *mut u32,
        destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> c_int;
    #[link_name = "__pengudroid_host_key_delete"]
    fn host_key_delete(key: u32) -> c_int;
    #[link_name = "__pengudroid_host_getspecific"]
    fn host_getspecific(key: u32) -> *mut c_void;
    #[link_name = "__pengudroid_host_setspecific"]
    fn host_setspecific(key: u32, value: *mut c_void) -> c_int;
    #[link_name = "__pengudroid_host_once"]
    fn host_once(once: *mut c_int, routine: Option<unsafe extern "C" fn()>) -> c_int;
}

static KEY_CREATES: AtomicUsize = AtomicUsize::new(0);
static KEY_DELETES: AtomicUsize = AtomicUsize::new(0);
static GETSPECIFIC: AtomicUsize = AtomicUsize::new(0);
static SETSPECIFIC: AtomicUsize = AtomicUsize::new(0);
static ONCE: AtomicUsize = AtomicUsize::new(0);
static LAST_KEY: AtomicUsize = AtomicUsize::new(usize::MAX);
static PRELOAD_LOADS: AtomicUsize = AtomicUsize::new(0);

const SHARED_MAGIC: u64 = 0x5044_4859_5452_5054;
const SHARED_ABI: u32 = 1;

/// Process-local contract shared with the freestanding Bionic preload.
///
/// All pointers refer to host objects with process lifetime. In particular,
/// the function pointers deliberately name the explicitly versioned glibc
/// entries above, not the similarly named Bionic implementations surrounding
/// the preload. `struct_size` and `self` make an invalid environment pointer a
/// little less likely to be dereferenced as a different ABI revision.
#[repr(C)]
struct SharedState {
    magic: u64,
    abi_version: u32,
    struct_size: u32,
    self_address: usize,
    key_create: usize,
    key_delete: usize,
    getspecific: usize,
    setspecific: usize,
    once: usize,
    record_owner: usize,
    key_creates: *const AtomicUsize,
    key_deletes: *const AtomicUsize,
    getspecific_calls: *const AtomicUsize,
    setspecific_calls: *const AtomicUsize,
    once_calls: *const AtomicUsize,
    last_key: *const AtomicUsize,
    preload_loads: *const AtomicUsize,
}

static mut SHARED_STATE: SharedState = SharedState {
    magic: SHARED_MAGIC,
    abi_version: SHARED_ABI,
    struct_size: std::mem::size_of::<SharedState>() as u32,
    self_address: 0,
    key_create: 0,
    key_delete: 0,
    getspecific: 0,
    setspecific: 0,
    once: 0,
    record_owner: 0,
    key_creates: std::ptr::null_mut(),
    key_deletes: std::ptr::null_mut(),
    getspecific_calls: std::ptr::null_mut(),
    setspecific_calls: std::ptr::null_mut(),
    once_calls: std::ptr::null_mut(),
    last_key: std::ptr::null_mut(),
    preload_loads: std::ptr::null_mut(),
};

// Calls, rather than raw addresses of the `.symver` aliases, are used in the
// shared table. The tiny wrappers keep the same C ABI on every target and also
// work when the host DSO is linked by LLD for a host-side test.
unsafe extern "C" fn shared_key_create(
    key: *mut u32,
    destructor: Option<unsafe extern "C" fn(*mut c_void)>,
) -> c_int {
    host_key_create(key, destructor)
}
unsafe extern "C" fn shared_key_delete(key: u32) -> c_int {
    host_key_delete(key)
}
unsafe extern "C" fn shared_getspecific(key: u32) -> *mut c_void {
    host_getspecific(key)
}
unsafe extern "C" fn shared_setspecific(key: u32, value: *mut c_void) -> c_int {
    host_setspecific(key, value)
}
unsafe extern "C" fn shared_once(
    once: *mut c_int,
    routine: Option<unsafe extern "C" fn()>,
) -> c_int {
    host_once(once, routine)
}
unsafe extern "C" fn record_owner_trampoline(key: u32, caller: *mut c_void) {
    record_key_owner(key, caller);
}

/// Return the process-lifetime table consumed by `bionic_preload.c`.
#[no_mangle]
pub extern "C" fn __pengudroid_hybris_pthread_shared_state() -> *mut c_void {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| unsafe {
        let state = std::ptr::addr_of_mut!(SHARED_STATE);
        (*state).self_address = state as usize;
        (*state).key_create = shared_key_create as *const () as usize;
        (*state).key_delete = shared_key_delete as *const () as usize;
        (*state).getspecific = shared_getspecific as *const () as usize;
        (*state).setspecific = shared_setspecific as *const () as usize;
        (*state).once = shared_once as *const () as usize;
        (*state).record_owner = record_owner_trampoline as *const () as usize;
        (*state).key_creates = std::ptr::addr_of!(KEY_CREATES);
        (*state).key_deletes = std::ptr::addr_of!(KEY_DELETES);
        (*state).getspecific_calls = std::ptr::addr_of!(GETSPECIFIC);
        (*state).setspecific_calls = std::ptr::addr_of!(SETSPECIFIC);
        (*state).once_calls = std::ptr::addr_of!(ONCE);
        (*state).last_key = std::ptr::addr_of!(LAST_KEY);
        (*state).preload_loads = std::ptr::addr_of!(PRELOAD_LOADS);
    });
    std::ptr::addr_of_mut!(SHARED_STATE).cast()
}

/// Bind the shared table to the process' **base** glibc, supplied by gleshim.
/// A dlmopen'd copy of this DSO may otherwise resolve its GLIBC aliases to a
/// second glibc in the new namespace, which would still have a separate key
/// allocator from ART and its Android libraries.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_hybris_pthread_bind_host(
    key_create: usize,
    key_delete: usize,
    getspecific: usize,
    setspecific: usize,
    once: usize,
) -> c_int {
    if [key_create, key_delete, getspecific, setspecific, once].contains(&0) {
        return 22; // EINVAL
    }
    let state = __pengudroid_hybris_pthread_shared_state().cast::<SharedState>();
    (*state).key_create = key_create;
    (*state).key_delete = key_delete;
    (*state).getspecific = getspecific;
    (*state).setspecific = setspecific;
    (*state).once = once;
    0
}

/// Number of Bionic preload constructors that reached the shared host state.
/// This distinguishes "preloaded but no observed keys" from "not preloaded".
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_hybris_pthread_preload_loads() -> usize {
    PRELOAD_LOADS.load(Ordering::Relaxed)
}

/// One entry of "who owns which pthread key". Filled from
/// `pengudroid_hybris_key_create` with the return address resolved through
/// `dladdr`, so a TLS collision between two libcs can be attributed to the
/// library that allocated the key instead of being guessed from offsets.
pub const MAX_KEY_OWNERS: usize = 64;

#[repr(C)]
pub struct KeyOwner {
    /// The `pthread_key_t` value handed out by the host.
    pub key: u32,
    /// `_aligned` padding so the struct has the same layout on ARMv7/AArch64.
    pub _pad: u32,
    /// Library path (or `"?"`) that called `pthread_key_create`.
    pub library: [u8; 96],
    /// Symbol name inside that library, or `"?"`.
    pub symbol: [u8; 64],
    /// Return address inside the caller, for `addr2line` when stripped.
    pub caller: usize,
}

/// Only raw addresses are recorded on the allocation path. `dladdr` is called
/// later by the diagnostic snapshot: doing loader work from a DSO constructor
/// can recursively take the loader lock which brought us here.
#[derive(Clone, Copy)]
struct PendingOwner {
    key: u32,
    caller: usize,
}

static KEY_OWNERS: [std::sync::Mutex<Option<PendingOwner>>; MAX_KEY_OWNERS] =
    [const { std::sync::Mutex::new(None) }; MAX_KEY_OWNERS];

/// `dladdr` from the host glibc, declared by hand: this bridge is kept
/// dependency-free so that the object loaded into the Hybris namespace stays
/// minimal. Layouts are the glibc ABI (pointer-sized fields).
#[repr(C)]
struct DlInfo {
    fname: *const std::ffi::c_char,
    fbase: *mut c_void,
    sname: *const std::ffi::c_char,
    saddr: *mut c_void,
}

extern "C" {
    fn dladdr(addr: *mut c_void, info: *mut DlInfo) -> c_int;
}

unsafe fn record_key_owner(key: u32, caller: *mut c_void) {
    let slot = (key as usize) % MAX_KEY_OWNERS;
    // Diagnostics must never stall a loader constructor behind another
    // allocation. Losing an owner record is preferable to deadlocking TLS.
    if let Ok(mut guard) = KEY_OWNERS[slot].try_lock() {
        *guard = Some(PendingOwner {
            key,
            caller: caller as usize,
        });
    }
    // Keep an early diagnostic hint without resolving symbols under the loader
    // lock. The saved address can later be passed to addr2line if a vendor DSO
    // crashes before gleshim has a chance to request the full owner snapshot.
    if std::env::var_os("PENGUDROID_HYBRIS_TLS_BRIDGE").is_some() {
        eprintln!("[pthread-bridge] key={key} caller={caller:p}");
    }
}

/// Resolve an owner only after the runtime asks for diagnostics. No lock is
/// held while calling `dladdr`, since that call may itself take loader locks.
unsafe fn resolve_owner(pending: PendingOwner) -> KeyOwner {
    let caller = pending.caller as *mut c_void;
    let mut info: DlInfo = std::mem::zeroed();
    let found = !caller.is_null() && dladdr(caller, &mut info) != 0;
    let library = if found && !info.fname.is_null() {
        std::ffi::CStr::from_ptr(info.fname).to_bytes()
    } else {
        b"?"
    };
    let symbol = if found && !info.sname.is_null() {
        std::ffi::CStr::from_ptr(info.sname).to_bytes()
    } else {
        b"?"
    };
    let mut owner = KeyOwner {
        key: pending.key,
        _pad: 0,
        library: [0; 96],
        symbol: [0; 64],
        caller: pending.caller,
    };
    let n = library.len().min(owner.library.len() - 1);
    owner.library[..n].copy_from_slice(&library[..n]);
    let n = symbol.len().min(owner.symbol.len() - 1);
    owner.symbol[..n].copy_from_slice(&symbol[..n]);
    owner
}

/// Copy out the recorded owners (`gleshim` diagnostics). Returns how many
/// entries were written.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_hybris_pthread_key_owners(
    out: *mut KeyOwner,
    cap: usize,
) -> usize {
    if out.is_null() {
        return 0;
    }
    let mut written = 0;
    for slot in KEY_OWNERS.iter() {
        if written >= cap {
            break;
        }
        let pending = match slot.try_lock() {
            Ok(guard) => *guard,
            Err(_) => continue,
        };
        if let Some(pending) = pending {
            out.add(written).write(resolve_owner(pending));
            written += 1;
        }
    }
    written
}

#[repr(C)]
pub struct BridgeStats {
    pub key_creates: usize,
    pub key_deletes: usize,
    pub getspecific: usize,
    pub setspecific: usize,
    pub once: usize,
    pub last_key: usize,
}

/// Return an allocation-free snapshot for gleshim diagnostics. The layout is
/// native word-sized independently on AArch64 and ARMv7.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_hybris_pthread_stats(out: *mut BridgeStats) {
    if out.is_null() {
        return;
    }
    out.write(BridgeStats {
        key_creates: KEY_CREATES.load(Ordering::Relaxed),
        key_deletes: KEY_DELETES.load(Ordering::Relaxed),
        getspecific: GETSPECIFIC.load(Ordering::Relaxed),
        setspecific: SETSPECIFIC.load(Ordering::Relaxed),
        once: ONCE.load(Ordering::Relaxed),
        last_key: LAST_KEY.load(Ordering::Relaxed),
    });
}

/// Exercise the forwarded host allocator without calling any EGL/Hybris API.
///
/// A successful result proves that this DSO can create, set, read and delete a
/// host key. It deliberately does **not** prove that Hybris' internal linker
/// routes its own Bionic callers here; the runtime counters remain necessary
/// for that separate coverage check.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_hybris_pthread_self_test() -> c_int {
    let mut key = u32::MAX;
    let rc = pengudroid_hybris_key_create(&mut key, None);
    if rc != 0 {
        return rc;
    }
    let sentinel = std::ptr::addr_of_mut!(key).cast::<c_void>();
    let set_rc = pengudroid_hybris_setspecific(key, sentinel);
    let valid = set_rc == 0 && pengudroid_hybris_getspecific(key) == sentinel;
    let delete_rc = pengudroid_hybris_key_delete(key);
    if set_rc != 0 {
        set_rc
    } else if !valid {
        // Linux EIO; kept literal so this minimal DSO has no libc crate dependency.
        5
    } else {
        delete_rc
    }
}

#[no_mangle]
pub unsafe extern "C" fn pengudroid_hybris_key_create(
    key: *mut u32,
    destructor: Option<unsafe extern "C" fn(*mut c_void)>,
) -> c_int {
    // Capture the return address before any call clobbers `lr`.
    let caller = return_address();
    KEY_CREATES.fetch_add(1, Ordering::Relaxed);
    let function: unsafe extern "C" fn(
        *mut u32,
        Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> c_int = std::mem::transmute(
        (*__pengudroid_hybris_pthread_shared_state().cast::<SharedState>()).key_create,
    );
    let result = function(key, destructor);
    if result == 0 && !key.is_null() {
        LAST_KEY.store(key.read() as usize, Ordering::Relaxed);
        // The return address names the allocating library: this is what makes
        // a shared TLS slot between Bionic and Hybris attributable.
        record_key_owner(key.read(), caller);
    }
    result
}

#[no_mangle]
pub unsafe extern "C" fn pengudroid_hybris_key_delete(key: u32) -> c_int {
    KEY_DELETES.fetch_add(1, Ordering::Relaxed);
    let function: unsafe extern "C" fn(u32) -> c_int = std::mem::transmute(
        (*__pengudroid_hybris_pthread_shared_state().cast::<SharedState>()).key_delete,
    );
    function(key)
}

#[no_mangle]
pub unsafe extern "C" fn pengudroid_hybris_getspecific(key: u32) -> *mut c_void {
    GETSPECIFIC.fetch_add(1, Ordering::Relaxed);
    let function: unsafe extern "C" fn(u32) -> *mut c_void = std::mem::transmute(
        (*__pengudroid_hybris_pthread_shared_state().cast::<SharedState>()).getspecific,
    );
    function(key)
}

#[no_mangle]
pub unsafe extern "C" fn pengudroid_hybris_setspecific(key: u32, value: *mut c_void) -> c_int {
    SETSPECIFIC.fetch_add(1, Ordering::Relaxed);
    let function: unsafe extern "C" fn(u32, *mut c_void) -> c_int = std::mem::transmute(
        (*__pengudroid_hybris_pthread_shared_state().cast::<SharedState>()).setspecific,
    );
    function(key, value)
}

#[no_mangle]
pub unsafe extern "C" fn pengudroid_hybris_once(
    once: *mut c_int,
    routine: Option<unsafe extern "C" fn()>,
) -> c_int {
    ONCE.fetch_add(1, Ordering::Relaxed);
    let function: unsafe extern "C" fn(*mut c_int, Option<unsafe extern "C" fn()>) -> c_int =
        std::mem::transmute(
            (*__pengudroid_hybris_pthread_shared_state().cast::<SharedState>()).once,
        );
    function(once, routine)
}

/// The caller's return address (`lr`), for `dladdr`. Must be read in the
/// function whose caller is wanted: `lr` holds that return address only in
/// the callee's own frame, so this is `#[inline(always)]` and is used inside
/// `pengudroid_hybris_key_create`.
#[inline(always)]
fn return_address() -> *mut c_void {
    let lr: usize;
    #[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
    {
        lr = 0;
    }
    #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
    unsafe {
        #[cfg(target_arch = "aarch64")]
        std::arch::asm!("mov {}, x30", out(reg) lr, options(nomem, nostack, preserves_flags));
        #[cfg(target_arch = "arm")]
        std::arch::asm!("mov {}, lr", out(reg) lr, options(nomem, nostack, preserves_flags));
    }
    lr as *mut c_void
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, Mutex, MutexGuard};

    fn serial() -> MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|error| error.into_inner())
    }

    #[test]
    fn forwarded_self_test_roundtrips_a_host_key() {
        let _serial = serial();
        assert_eq!(unsafe { __pengudroid_hybris_pthread_self_test() }, 0);
    }

    #[test]
    fn keys_have_independent_values_on_concurrent_threads() {
        let _serial = serial();
        let mut key = u32::MAX;
        assert_eq!(unsafe { pengudroid_hybris_key_create(&mut key, None) }, 0);
        let workers = 8;
        let barrier = std::sync::Arc::new(Barrier::new(workers));
        let mut threads = Vec::new();
        for index in 0..workers {
            let barrier = barrier.clone();
            threads.push(std::thread::spawn(move || unsafe {
                assert!(pengudroid_hybris_getspecific(key).is_null());
                let value = Box::into_raw(Box::new(index + 1));
                assert_eq!(pengudroid_hybris_setspecific(key, value.cast()), 0);
                barrier.wait();
                assert_eq!(
                    *(pengudroid_hybris_getspecific(key).cast::<usize>()),
                    index + 1
                );
                assert_eq!(pengudroid_hybris_setspecific(key, std::ptr::null_mut()), 0);
                value as usize
            }));
        }
        for thread in threads {
            let value = thread.join().unwrap();
            unsafe { drop(Box::from_raw(value as *mut usize)) };
        }
        assert_eq!(unsafe { pengudroid_hybris_key_delete(key) }, 0);
    }

    static DESTRUCTOR_CALLS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn destroying_box(value: *mut c_void) {
        DESTRUCTOR_CALLS.fetch_add(1, Ordering::Relaxed);
        drop(Box::from_raw(value.cast::<usize>()));
    }

    #[test]
    fn host_runs_the_guest_abi_destructor_on_thread_exit() {
        let _serial = serial();
        DESTRUCTOR_CALLS.store(0, Ordering::Relaxed);
        let mut key = u32::MAX;
        assert_eq!(
            unsafe { pengudroid_hybris_key_create(&mut key, Some(destroying_box)) },
            0
        );
        std::thread::spawn(move || unsafe {
            let value = Box::into_raw(Box::new(42usize));
            assert_eq!(pengudroid_hybris_setspecific(key, value.cast()), 0);
        })
        .join()
        .unwrap();
        assert_eq!(DESTRUCTOR_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(unsafe { pengudroid_hybris_key_delete(key) }, 0);
    }

    static ONCE_COUNT: AtomicUsize = AtomicUsize::new(0);
    static mut ONCE_STATE: c_int = 0;

    extern "C" fn count_once() {
        ONCE_COUNT.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn pthread_once_is_forwarded_without_running_routine_twice() {
        let _serial = serial();
        ONCE_COUNT.store(0, Ordering::Relaxed);
        let workers = 8;
        let barrier = std::sync::Arc::new(Barrier::new(workers));
        let mut threads = Vec::new();
        for _ in 0..workers {
            let barrier = barrier.clone();
            threads.push(std::thread::spawn(move || unsafe {
                barrier.wait();
                assert_eq!(
                    pengudroid_hybris_once(std::ptr::addr_of_mut!(ONCE_STATE), Some(count_once)),
                    0
                );
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(ONCE_COUNT.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn owner_snapshot_resolves_the_saved_caller() {
        let _serial = serial();
        let key = u32::MAX - 17;
        let caller = resolve_owner as *const () as usize;
        unsafe { record_key_owner(key, caller as *mut c_void) };
        let mut owners: [KeyOwner; MAX_KEY_OWNERS] = std::array::from_fn(|_| KeyOwner {
            key: 0,
            _pad: 0,
            library: [0; 96],
            symbol: [0; 64],
            caller: 0,
        });
        let count =
            unsafe { __pengudroid_hybris_pthread_key_owners(owners.as_mut_ptr(), owners.len()) };
        let owner = owners[..count]
            .iter()
            .find(|owner| owner.key == key)
            .unwrap();
        assert_eq!(owner.caller, caller);
        assert_ne!(owner.library[0], 0);
    }

    #[test]
    fn freestanding_preload_uses_the_shared_host_state() {
        let _serial = serial();
        extern "C" {
            fn dlopen(path: *const std::ffi::c_char, flags: c_int) -> *mut c_void;
            fn dlvsym(
                handle: *mut c_void,
                symbol: *const std::ffi::c_char,
                version: *const std::ffi::c_char,
            ) -> *mut c_void;
            fn dlclose(handle: *mut c_void) -> c_int;
        }
        unsafe {
            let mut host = [0usize; 5];
            for (index, name) in [
                c"pthread_key_create",
                c"pthread_key_delete",
                c"pthread_getspecific",
                c"pthread_setspecific",
                c"pthread_once",
            ]
            .iter()
            .enumerate()
            {
                let address = dlvsym(std::ptr::null_mut(), name.as_ptr(), c"GLIBC_2.34".as_ptr());
                assert!(!address.is_null());
                host[index] = address as usize;
            }
            assert_eq!(
                __pengudroid_hybris_pthread_bind_host(host[0], host[1], host[2], host[3], host[4],),
                0
            );
            assert_eq!(__pengudroid_hybris_pthread_self_test(), 0);
            let state_path = std::env::temp_dir().join(format!(
                "pengudroid-hybris-pthread-{}.state",
                std::process::id()
            ));
            std::fs::write(
                &state_path,
                format!("{:p}", __pengudroid_hybris_pthread_shared_state()),
            )
            .unwrap();
            let path = std::ffi::CString::new(env!("PENGUDROID_BIONIC_PRELOAD_PATH")).unwrap();
            const RTLD_NOW: c_int = 2;
            const RTLD_LOCAL: c_int = 0;
            let handle = dlopen(path.as_ptr(), RTLD_NOW | RTLD_LOCAL);
            assert!(!handle.is_null(), "cannot load the freestanding preload");
            let loads = __pengudroid_hybris_pthread_preload_loads();
            assert!(loads >= 1);

            type Create =
                unsafe extern "C" fn(*mut u32, Option<unsafe extern "C" fn(*mut c_void)>) -> c_int;
            type Delete = unsafe extern "C" fn(u32) -> c_int;
            type Get = unsafe extern "C" fn(u32) -> *mut c_void;
            type Set = unsafe extern "C" fn(u32, *mut c_void) -> c_int;
            let create: Create = std::mem::transmute(dlvsym(
                handle,
                c"pthread_key_create".as_ptr(),
                c"LIBC".as_ptr(),
            ));
            let delete: Delete = std::mem::transmute(dlvsym(
                handle,
                c"pthread_key_delete".as_ptr(),
                c"LIBC".as_ptr(),
            ));
            let get: Get = std::mem::transmute(dlvsym(
                handle,
                c"pthread_getspecific".as_ptr(),
                c"LIBC".as_ptr(),
            ));
            let set: Set = std::mem::transmute(dlvsym(
                handle,
                c"pthread_setspecific".as_ptr(),
                c"LIBC".as_ptr(),
            ));
            let mut key = u32::MAX;
            assert_eq!(create(&mut key, None), 0);
            let sentinel = std::ptr::addr_of_mut!(key).cast::<c_void>();
            assert_eq!(set(key, sentinel), 0);
            assert_eq!(get(key), sentinel);
            assert_eq!(delete(key), 0);
            assert_eq!(dlclose(handle), 0);
            std::fs::remove_file(state_path).unwrap();
        }
    }
}
