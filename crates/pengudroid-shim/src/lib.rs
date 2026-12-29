// `rust-lld` warns when a version script reassigns an already-global symbol to a
// version node; the reassignment is intentional and succeeds, so silence it.
// (The lint name only exists on some toolchains, hence the allow-by-name below.)
#![allow(unknown_lints)]
#![allow(linker_messages)]

//! `pengudroid-shim` — an `LD_PRELOAD` Bionic→glibc translation shim.
//!
//! PenguDroid runs Android guest processes as ordinary host processes (no
//! container, no VM). Those guests are built against Android's **Bionic**
//! libc, so at load time we preload this shared object into the guest process.
//! Because `LD_PRELOAD`ed objects are searched *before* the C library a guest
//! links against, the `#[no_mangle]` symbols exported here interpose over the
//! matching Bionic entry points.
//!
//! This crate re-implements the subset of Bionic entry points the runtime
//! needs on top of plain glibc/Linux syscalls:
//!
//! * `<android/log.h>` logging (`__android_log_print`, `__android_log_write`,
//!   `__android_log_vprint`, `__android_log_assert`). The variadic entry points
//!   are thin C shims (see `src/vlog.rs`) whose format strings are expanded by
//!   the host `vsnprintf`, so `"x=%d"` logs `x=42`, not `x=%d`.
//! * `<cutils/ashmem.h>` shared memory — Bionic's `/dev/ashmem` is emulated
//!   with [`libc::memfd_create`] plus file seals (see [`create_ashmem`]).
//! * `<android/api-level.h>` / `<android/set_abort_message.h>` version and
//!   identity queries.
//! * `<sys/system_properties.h>` — a small in-process property store seeded
//!   with Android 17 (API 37) x86_64 defaults and validated image identity.
//!
//! Besides the `extern "C"` surface, a small **safe** Rust API
//! ([`format_log_line`], [`log_to_stderr`], [`create_ashmem`], [`get_prop`],
//! [`set_prop`], …) is exposed so the translation logic can be unit-tested
//! without involving the dynamic linker.
//!
//! ## Known limitations
//!
//! * `%p`, `%ls` and friends are handed to the host `vsnprintf`, which is
//!   POSIX-compatible; Android-specific format corner cases are not emulated.
//! * ashmem pin seals are irreversible (see [`ashmem_unpin_region`]).
//! * The property store is process-local and accepts non-platform `ro.*` writes
//!   (Android itself normally freezes all of them after boot). Platform version
//!   and CPU ABI properties cannot be changed through generic overrides.

#![allow(clippy::missing_safety_doc)]

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

use libc::{c_char, c_int, c_void};

#[repr(C)]
struct BionicCleanup {
    prev: *mut BionicCleanup,
    routine: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
}

/// Bionic's cleanup ABI is not exported by glibc. The proxy uses the explicit
/// push/pop entry points around guest calls; preserve the frame and execute it
/// on pop when requested.
#[no_mangle]
pub unsafe extern "C" fn __pthread_cleanup_push(
    cleanup: *mut BionicCleanup,
    routine: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
) {
    if !cleanup.is_null() {
        (*cleanup).prev = std::ptr::null_mut();
        (*cleanup).routine = routine;
        (*cleanup).arg = arg;
    }
}

#[no_mangle]
pub unsafe extern "C" fn __pthread_cleanup_pop(cleanup: *mut BionicCleanup, execute: c_int) {
    if execute != 0 {
        if let Some(routine) = cleanup.as_ref().and_then(|frame| frame.routine) {
            routine(
                cleanup
                    .as_ref()
                    .map_or(std::ptr::null_mut(), |frame| frame.arg),
            );
        }
    }
}
use pengudroid_proto::abi::{
    validate_platform_property_override, ANDROID_API_LEVEL, ANDROID_RELEASE, HOST_CPU_ABI,
    HOST_CPU_ABI32, HOST_CPU_ABI64, HOST_RUNTIME_ARCH,
};

mod aaudio;
mod audio_clock_trace;
mod audio_pump;
mod ahardwarebuffer;
#[cfg(all(feature = "aurora-yandex-taxi-test", any(target_arch = "aarch64", test)))]
mod aurora_yandex_taxi_test;

pub(crate) use pengudroid_audio::AudioSink as Sink;
mod android_native;
mod audiofocus;
mod audiotrack;
mod avc_hw;
mod binder;
#[cfg(all(not(test), target_os = "linux", target_env = "gnu"))]
mod bionic_locale;
mod blast;
// Unit tests link the shim as an rlib, not as the guest's preload DSO.
#[cfg(all(not(test), target_os = "linux", target_env = "gnu"))]
mod process_env;
#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    target_arch = "x86_64",
    target_pointer_width = "64"
))]
mod bridge_exec;
#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    target_arch = "x86_64",
    target_pointer_width = "64"
))]
mod bridge_tls;
mod clipboard;
mod codec2;
#[cfg(any(target_arch = "arm", test))]
mod codec2_arm32;
#[cfg(target_arch = "arm")]
mod video_handoff;
mod font_io_trace;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod funopen;
#[cfg(all(target_os = "linux", target_env = "gnu", any(test, target_arch = "arm", target_arch = "aarch64")))]
mod accounts;
#[cfg(all(any(target_arch = "aarch64", target_arch = "arm"), target_env = "gnu", not(test)))]
mod guest_libc;
mod gralloc_buffer;
mod host_surface;
mod mediasession;
#[cfg(all(feature = "memdl", any(target_arch = "aarch64", target_arch = "arm", test)))]
mod memdl;
mod netdb;
mod pathshim;
#[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
mod pthread_sync;
#[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
mod pthread_tls;
mod cpu_topology;
mod opensl;
mod rootfs;
#[cfg(any(target_arch = "aarch64", test))]
mod rwlock;
mod semaphore;
#[cfg(target_arch = "arm")]
mod stat_arm;
mod virtual_input;
#[cfg(target_arch = "arm")]
include!(concat!(env!("OUT_DIR"), "/math_arm.rs"));
mod syscall_paths;
mod vlog;
mod zip;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Bionic's `PROP_VALUE_MAX`, *including* the NUL terminator. `__system_property_get`
/// therefore copies at most `PROP_VALUE_MAX - 1` payload bytes.
pub const PROP_VALUE_MAX: usize = 92;

/// Bionic's `PROP_NAME_MAX`, again including the NUL.
pub const PROP_NAME_MAX: usize = 32;

/// `<android/log.h>` priorities, matching Bionic's numeric values.
pub const ANDROID_LOG_UNKNOWN: c_int = 0;
pub const ANDROID_LOG_DEFAULT: c_int = 1;
pub const ANDROID_LOG_VERBOSE: c_int = 2;
pub const ANDROID_LOG_DEBUG: c_int = 3;
pub const ANDROID_LOG_INFO: c_int = 4;
pub const ANDROID_LOG_WARN: c_int = 5;
pub const ANDROID_LOG_ERROR: c_int = 6;
pub const ANDROID_LOG_FATAL: c_int = 7;
pub const ANDROID_LOG_SILENT: c_int = 8;

/// Human-readable name for a Bionic log priority.
fn prio_name(prio: i32) -> &'static str {
    match prio {
        ANDROID_LOG_DEFAULT => "DEFAULT",
        ANDROID_LOG_VERBOSE => "VERBOSE",
        ANDROID_LOG_DEBUG => "DEBUG",
        ANDROID_LOG_INFO => "INFO",
        ANDROID_LOG_WARN => "WARN",
        ANDROID_LOG_ERROR => "ERROR",
        ANDROID_LOG_FATAL => "FATAL",
        ANDROID_LOG_SILENT => "SILENT",
        _ => "UNKNOWN",
    }
}

// ---------------------------------------------------------------------------
// Logging (<android/log.h>)
// ---------------------------------------------------------------------------

fn log_priority_enabled(prio: i32, debug_enabled: bool) -> bool {
    prio > ANDROID_LOG_DEBUG || debug_enabled
}

fn log_tag_priority_enabled(prio: i32, tag: &str, debug_enabled: bool) -> bool {
    // The Troika SDK logs full card sectors under this tag at INFO. Do not
    // forward those records, even with verbose guest logging enabled.
    tag != "MfcReadWriterImpl"
        && log_priority_enabled(prio, debug_enabled)
        && (debug_enabled || prio >= ANDROID_LOG_ERROR || tag != "VelocityTracker")
}

fn debug_log_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("PENGUDROID_LOG_DEBUG").is_some())
}

/// Render a single log line in the shim's canonical format:
/// `[pengudroid:log] <PRIO> <tag>: <text>`.
pub fn format_log_line(prio: i32, tag: &str, text: &str) -> String {
    format!("[pengudroid:log] {} {}: {}", prio_name(prio), tag, text)
}

/// Format `(prio, tag, text)` and write it, NUL-free, to **stderr** (fd 2).
///
/// Returns the number of bytes written (including the trailing newline) on
/// success, or `-1` on error. This mirrors the "bytes written / negative on
/// error" contract callers expect from the Bionic log functions.
pub fn log_to_stderr(prio: i32, tag: &str, text: &str) -> isize {
    if !log_tag_priority_enabled(prio, tag, debug_log_enabled()) {
        return 0;
    }
    // One choke point for every log entry (Bionic has half a dozen of them), so
    // `PENGUDROID_TRACE_BT` works no matter which one the caller picked. The
    // `bt` tag is this hook's own output and must not recurse.
    if tag != "bt" {
        unsafe { maybe_backtrace(text) };
    }
    if text.starts_with("SuspendThreadByPeer timed out:") {
        dump_thread_after_suspend_timeout(text);
    }
    maybe_dump_hwui_threads(text);
    let mut line = format_log_line(prio, tag, text).into_bytes();
    line.push(b'\n');

    // Loop because `write(2)` is permitted to perform a short write.
    let mut written = 0usize;
    while written < line.len() {
        let n = unsafe {
            libc::write(
                2,
                line[written..].as_ptr() as *const c_void,
                line.len() - written,
            )
        };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            // A non-blocking stderr may legitimately report EAGAIN.
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return -1;
        }
        if n == 0 {
            break;
        }
        written += n as usize;
    }
    written as isize
}

fn dump_current_native_backtrace(reason: &str) {
    eprintln!(
        "[pengudroid] native requester backtrace ({reason}) tid={}",
        unsafe { libc::gettid() }
    );
    unsafe {
        let mut frames = [std::ptr::null_mut::<c_void>(); 48];
        let count = backtrace(frames.as_mut_ptr(), frames.len() as c_int).max(0) as usize;
        for (index, &frame) in frames[..count].iter().enumerate() {
            let mut info: libc::Dl_info = std::mem::zeroed();
            let mut line = format!("[pengudroid] requester #{index} {frame:p}");
            if libc::dladdr(frame, &mut info) != 0 {
                if !info.dli_fbase.is_null() {
                    line.push_str(&format!(
                        " +{:#x}",
                        frame as usize - info.dli_fbase as usize
                    ));
                }
                if !info.dli_sname.is_null() {
                    line.push(' ');
                    line.push_str(&CStr::from_ptr(info.dli_sname).to_string_lossy());
                }
                if !info.dli_fname.is_null() {
                    line.push_str(" (");
                    line.push_str(&CStr::from_ptr(info.dli_fname).to_string_lossy());
                    line.push(')');
                }
            }
            eprintln!("{line}");
        }
    }
}

fn dump_hwui_threads(reason: &str) {
    let pid = unsafe { libc::getpid() };
    let mut dumped_render = false;
    let mut dumped_video = false;
    if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
        for task in tasks.flatten() {
            let Ok(tid) = task.file_name().to_string_lossy().parse::<libc::pid_t>() else {
                continue;
            };
            let Ok(comm) = std::fs::read_to_string(task.path().join("comm")) else {
                continue;
            };
            let comm = comm.trim();
            let selected = comm == "RenderThread" || comm.starts_with("OneVideoRenderT");
            if !selected {
                continue;
            }
            eprintln!("[pengudroid] HWUI probe ({reason}) requests {comm} tid={tid}");
            unsafe {
                __pengudroid_dump_native_thread(tid);
            }
            dumped_render |= comm == "RenderThread";
            dumped_video |= comm.starts_with("OneVideoRenderT");
        }
    }
    eprintln!(
        "[pengudroid] HWUI probe ({reason}) requests main tid={pid}; render={dumped_render} video={dumped_video}"
    );
    unsafe {
        __pengudroid_dump_native_thread(pid);
    }
    // tgkill only queues a signal. Let the targets run their non-fatal handlers
    // before ART continues into its fatal timeout path.
    std::thread::sleep(std::time::Duration::from_millis(250));
}

fn maybe_dump_hwui_threads(text: &str) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static DUMPED: AtomicBool = AtomicBool::new(false);
    if std::env::var_os("PENGUDROID_TRACE_HWUI_HANG").is_none() {
        return;
    }
    let Some(rest) = text.strip_prefix("Skipped ") else {
        return;
    };
    let Some(frames) = rest
        .split_whitespace()
        .next()
        .and_then(|value| value.parse::<u64>().ok())
    else {
        return;
    };
    if frames < 120 || DUMPED.swap(true, Ordering::AcqRel) {
        return;
    }
    dump_hwui_threads(&format!("Choreographer skipped {frames} frames"));
}

fn dump_thread_after_suspend_timeout(text: &str) {
    dump_current_native_backtrace("ART suspend timeout");
    dump_hwui_threads("ART suspend timeout");
    let Some(rest) = text.strip_prefix("SuspendThreadByPeer timed out:") else {
        return;
    };
    let name = rest
        .trim_start()
        .split(": state&flags:")
        .next()
        .unwrap_or_default()
        .trim();
    if name.is_empty() {
        return;
    }
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return;
    };
    for task in tasks.flatten() {
        let Ok(tid) = task.file_name().to_string_lossy().parse::<libc::pid_t>() else {
            continue;
        };
        let Ok(comm) = std::fs::read_to_string(task.path().join("comm")) else {
            continue;
        };
        let comm = comm.trim();
        let matches = comm == name || (comm.len() >= 6 && name.contains(comm));
        if !matches {
            continue;
        }
        let rc = unsafe { __pengudroid_dump_native_thread(tid) };
        eprintln!("[pengudroid] requested live stack for {name} tid={tid}, rc={rc}");
        // tgkill queues the signal; give the culprit a brief opportunity to run
        // its non-fatal dump handler before ART proceeds with the watchdog abort.
        std::thread::sleep(std::time::Duration::from_millis(100));
        #[cfg(target_arch = "aarch64")]
        if let Some(owner) = pthread_sync::dump_boringssl_destructors_mutex_owner() {
            let comm = std::fs::read_to_string(format!("/proc/self/task/{owner}/comm"))
                .unwrap_or_else(|_| "<exited>".into());
            eprintln!(
                "[pengudroid] BoringSSL mutex owner tid={owner} comm={}",
                comm.trim()
            );
            if owner != tid {
                let owner_rc = unsafe { __pengudroid_dump_native_thread(owner) };
                eprintln!("[pengudroid] requested owner stack tid={owner}, rc={owner_rc}");
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        } else if std::env::var_os("PENGUDROID_TRACE_ALL_NATIVE").is_some() {
            eprintln!("[pengudroid] no tracked mutex owner; dumping all native threads");
            let current = unsafe { libc::gettid() };
            if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
                for task in tasks.flatten() {
                    let Ok(other) = task.file_name().to_string_lossy().parse::<libc::pid_t>()
                    else {
                        continue;
                    };
                    if other != current && other != tid {
                        unsafe { __pengudroid_dump_native_thread(other) };
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(750));
        }
        return;
    }
}

/// Borrow a `*const c_char` as an owned `String`, treating `NULL` as empty and
/// invalid UTF-8 lossily.
unsafe fn cstr_lossy(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

// `__android_log_print(prio, tag, fmt, ...)` is defined in C (`src/vlog.rs`)
// because Rust cannot define a C-variadic function on stable. The C side
// formats with `vsnprintf` and calls `__pengudroid_log_rendered` with the
// finished line, so the format string is genuinely expanded. Its return value is
// the number of bytes formatted, or a negative value on error (null or malformed
// `fmt`), matching Bionic's contract. `__android_log_assert` is the matching
// `noreturn` assertion logger.
#[cfg(has_variadic_log)]
extern "C" {
    pub fn __android_log_print(prio: c_int, tag: *const c_char, fmt: *const c_char, ...) -> c_int;

    /// `__android_log_assert(cond, tag, fmt, ...)` — Bionic's `noreturn`
    /// assertion logger, also defined in C.
    pub fn __android_log_assert(
        cond: *const c_char,
        tag: *const c_char,
        fmt: *const c_char,
        ...
    ) -> !;
}

/// Emit a fully rendered variadic log line. Called only from the C shim.
#[cfg(has_variadic_log)]
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_log_rendered(
    prio: c_int,
    tag: *const c_char,
    rendered: *const c_char,
) {
    let line = cstr_lossy(rendered);
    log_to_stderr(prio, &cstr_lossy(tag), &line);
}

/// `backtrace(3)` from the host C library.
extern "C" {
    fn backtrace(buffer: *mut *mut c_void, size: c_int) -> c_int;
}

/// Dump one live thread for an explicit, development-only HWUI deadlock probe.
/// SIGSTKFLT is unused by ART and by glibc; unlike Thread.getAllStackTraces this
/// does not suspend the VM, and unlike the fatal handler the target continues.
const THREAD_DUMP_SIGNAL: c_int = libc::SIGSTKFLT;

extern "C" fn pengudroid_thread_dump_handler(_sig: c_int, _info: *mut c_void, ctx: *mut c_void) {
    let pc = unsafe { fault_rip(ctx) };
    let sp = unsafe { fault_rsp(ctx) };
    let mut out = [0u8; 8192];
    let mut n = 0usize;
    append(
        &mut out,
        &mut n,
        &format!(
            "[pengudroid] live thread tid={} pc={pc:#x} sp={sp:#x}\n",
            unsafe { libc::gettid() }
        ),
    );
    unsafe {
        let mut frames = [std::ptr::null_mut::<c_void>(); 48];
        let count = backtrace(frames.as_mut_ptr(), frames.len() as c_int).max(0) as usize;
        for (index, &frame) in frames[..count].iter().enumerate() {
            let mut info: libc::Dl_info = std::mem::zeroed();
            let mut line = format!("[pengudroid]   #{index} {frame:p}");
            if libc::dladdr(frame, &mut info) != 0 {
                if !info.dli_fbase.is_null() {
                    line.push_str(&format!(
                        " +{:#x}",
                        frame as usize - info.dli_fbase as usize
                    ));
                }
                if !info.dli_sname.is_null() {
                    line.push(' ');
                    line.push_str(&CStr::from_ptr(info.dli_sname).to_string_lossy());
                }
                if !info.dli_fname.is_null() {
                    line.push_str(" (");
                    line.push_str(&CStr::from_ptr(info.dli_fname).to_string_lossy());
                    line.push(')');
                }
            }
            line.push('\n');
            append(&mut out, &mut n, &line);
        }
        append(&mut out, &mut n, "[pengudroid] live frame-pointer chain:\n");
        append_frame_chain(&mut out, &mut n, fault_rbp(ctx), sp);
        libc::write(2, out.as_ptr() as *const c_void, n);
    }
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_dump_native_thread(tid: libc::pid_t) -> c_int {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| unsafe {
        let Some(real_sigaction) = dlsym_next::<RealSigaction>(b"sigaction\0") else {
            return;
        };
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = pengudroid_thread_dump_handler as usize;
        sa.sa_flags = libc::SA_SIGINFO;
        libc::sigemptyset(&mut sa.sa_mask);
        real_sigaction(THREAD_DUMP_SIGNAL, &sa, std::ptr::null_mut());
    });
    if tid <= 0 {
        return libc::EINVAL;
    }
    libc::tgkill(libc::getpid(), tid, THREAD_DUMP_SIGNAL)
}

/// One native sample of a thread: where its program counter and the return
/// addresses of its frame-pointer chain were when a signal interrupted it.
#[repr(C)]
pub struct ThreadSample {
    pub tid: libc::pid_t,
    pub pc: u64,
    pub sp: u64,
    /// Return addresses from the innermost frame outwards; `0` ends the list.
    pub frames: [u64; 24],
}

impl ThreadSample {
    const EMPTY: ThreadSample = ThreadSample {
        tid: 0,
        pc: 0,
        sp: 0,
        frames: [0; 24],
    };
}

static mut SAMPLE_SLOT: ThreadSample = ThreadSample::EMPTY;
static SAMPLE_SEQUENCE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static SAMPLE_LINK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Interrupt one thread, keep its registers and chain, let it continue.
///
/// Unlike [`pengudroid_thread_dump_handler`] this does no unwinding, no
/// `dladdr` and no I/O inside the handler: the watchdog sends it hundreds of
/// times per stall, from whatever code the thread is in, including the GPU
/// driver with its locks held.
extern "C" fn pengudroid_thread_sample_handler(_sig: c_int, _info: *mut c_void, ctx: *mut c_void) {
    let sample = sample_from_context(ctx, unsafe { libc::gettid() });
    // Odd sequence: a write is in progress.
    SAMPLE_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    #[cfg(target_arch = "aarch64")]
    if !ctx.is_null() {
        let lr = unsafe { (*(ctx as *const libc::ucontext_t)).uc_mcontext.regs[30] };
        SAMPLE_LINK.store(lr, std::sync::atomic::Ordering::Relaxed);
    }
    unsafe {
        SAMPLE_SLOT = sample;
    }
    SAMPLE_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

fn sample_from_context(ctx: *mut c_void, tid: libc::pid_t) -> ThreadSample {
    let pc = unsafe { fault_rip(ctx) };
    let sp = unsafe { fault_rsp(ctx) };
    let mut rbp = unsafe { fault_rbp(ctx) };
    let mut sample = ThreadSample {
        tid,
        pc,
        sp,
        frames: [0; 24],
    };
    // A thread stack is at most a few MiB; a frame record is 16 bytes of
    // {caller fp, return address} above the stack pointer, and the chain only
    // ever moves towards the stack top.
    let limit = sp.saturating_add(16 << 20);
    let mut floor = sp;
    let mut depth = 0;
    while depth < sample.frames.len() && rbp & 7 == 0 && rbp >= floor && rbp.saturating_add(16) <= limit
    {
        let slot = rbp as *const u64;
        // SAFETY: `rbp` is aligned and inside `[floor, limit)`; the volatile
        // reads cannot be elided or reordered.
        let (next, ret) = unsafe { (std::ptr::read_volatile(slot), std::ptr::read_volatile(slot.add(1))) };
        if ret < 0x10000 {
            break;
        }
        sample.frames[depth] = ret;
        depth += 1;
        if next <= rbp {
            break;
        }
        floor = rbp;
        rbp = next;
    }
    sample
}

/// SIGRTMAX: neither ART, Bionic, libhybris nor this shim use it.
fn thread_sample_signal() -> c_int {
    libc::SIGRTMAX()
}

/// Sample `tid` of this process into `out`: sends the sample signal and waits
/// up to `timeout_us` for the handler to run. Returns 0, `-ESRCH` when the
/// thread is gone, `-EINVAL` when the handler could not be installed or
/// `-ETIMEDOUT` when the thread did not take the signal in time (it may have
/// it blocked). `out` stays untouched on failure.
///
/// # Safety
/// `out` must point to writable memory for one [`ThreadSample`].
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_sample_thread(
    tid: libc::pid_t,
    out: *mut ThreadSample,
    timeout_us: u32,
) -> c_int {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    static INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    INSTALL.call_once(|| unsafe {
        let Some(real_sigaction) = dlsym_next::<RealSigaction>(b"sigaction\0") else {
            return;
        };
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = pengudroid_thread_sample_handler as usize;
        // SA_RESTART: a sampled thread blocked in poll/futex/ioctl resumes it.
        sa.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
        libc::sigemptyset(&mut sa.sa_mask);
        INSTALLED.store(
            real_sigaction(thread_sample_signal(), &sa, std::ptr::null_mut()) == 0,
            std::sync::atomic::Ordering::SeqCst,
        );
    });
    if tid <= 0 || out.is_null() {
        return libc::EINVAL;
    }
    if !INSTALLED.load(std::sync::atomic::Ordering::SeqCst) {
        return libc::EINVAL;
    }
    let before = SAMPLE_SEQUENCE.load(std::sync::atomic::Ordering::SeqCst);
    if libc::tgkill(libc::getpid(), tid, thread_sample_signal()) != 0 {
        return -libc::ESRCH;
    }
    let started = std::time::Instant::now();
    loop {
        let now = SAMPLE_SEQUENCE.load(std::sync::atomic::Ordering::SeqCst);
        if now != before && now % 2 == 0 {
            std::ptr::copy_nonoverlapping(&raw const SAMPLE_SLOT, out, 1);
            return 0;
        }
        if started.elapsed().as_micros() >= timeout_us.max(100) as u128 {
            return -libc::ETIMEDOUT;
        }
        // SAFETY: a short, plain nanosleep.
        unsafe {
            libc::nanosleep(
                &libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 20_000,
                },
                std::ptr::null_mut(),
            );
        }
    }
}

/// Signals the last-resort handler takes over.
const CRASH_SIGNALS: [c_int; 5] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGABRT,
];

/// A handler that was installed before ours.
#[derive(Clone, Copy)]
struct SavedHandler {
    action: usize,
    flags: c_int,
}

const NO_HANDLER: SavedHandler = SavedHandler {
    action: 0,
    flags: 0,
};

/// Previously installed handlers, indexed like [`CRASH_SIGNALS`].
///
/// Written once from [`__pengudroid_install_crash_handler`] before any fault can
/// be taken, then only read from the handler. A `static mut` keeps the handler
/// lock-free (a mutex in a signal handler can deadlock).
static mut SAVED_HANDLERS: [SavedHandler; CRASH_SIGNALS.len()] = [NO_HANDLER; CRASH_SIGNALS.len()];

/// `PENGUDROID_CRASH_BT_FRAMES=1`: the fault handler skips the libc unwinder,
/// which itself faults on frames without unwind information (JIT and AOT code
/// end the process with a nested fault before anything is printed), and
/// instead dumps the registers, the mappings of PC and LR, and the
/// frame-pointer chain. Written once from the installer before any fault.
static SKIP_UNWINDER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Install a last-resort fault handler that prints a native backtrace.
///
/// The previous handler is *chained to*, not replaced. ART installs handlers
/// that must keep working: with userfaultfd GC enabled every missing page of a
/// compacting collection arrives as a real `SIGBUS` that ART's own handler
/// resolves by copying the page, and swallowing that signal turns a resolved
/// fault into a fatal one. Whatever the earlier handler leaves unresolved falls
/// through to the dump below.
#[no_mangle]
pub extern "C" fn __pengudroid_install_crash_handler() {
    SKIP_UNWINDER.store(
        std::env::var_os("PENGUDROID_CRASH_BT_FRAMES").is_some(),
        std::sync::atomic::Ordering::SeqCst,
    );
    if std::env::var_os("PENGUDROID_TRACE_EARLY_NATIVE").is_some() {
        // Early loader probe: ART has not replaced unexpected-signal handlers
        // yet. A non-positive TID installs the handler without sending a signal.
        unsafe {
            __pengudroid_dump_native_thread(0);
        }
    }
    // `sigaction`/`sigaltstack` are *interposed* by this shim (Bionic layout in,
    // glibc layout out), so naming them directly binds to our own translation
    // and a glibc `struct sigaction` would be reinterpreted as Bionic — the
    // handler then silently never installs. Go through `RTLD_NEXT`.
    unsafe {
        let Some(real_sigaction) = dlsym_next::<RealSigaction>(b"sigaction\0") else {
            return;
        };
        type RealSigaltstack =
            unsafe extern "C" fn(*const libc::stack_t, *mut libc::stack_t) -> c_int;
        let Some(real_sigaltstack) = dlsym_next::<RealSigaltstack>(b"sigaltstack\0") else {
            return;
        };
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = pengudroid_fault_handler as usize;
        sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        libc::sigemptyset(&mut sa.sa_mask);
        // An altstack is per-thread; install it here (the main thread) and once
        // per spawned thread by the host if needed.
        let mut stack = vec![0u8; 256 * 1024];
        let ss = libc::stack_t {
            ss_sp: stack.as_mut_ptr() as *mut c_void,
            ss_flags: 0,
            ss_size: stack.len(),
        };
        real_sigaltstack(&ss, std::ptr::null_mut());
        std::mem::forget(stack);
        for (i, &sig) in CRASH_SIGNALS.iter().enumerate() {
            // Below ART's trampoline the kernel-level handler is not ours, and
            // what runs before ours is kept in the trampoline's fallback.
            if !special_trampoline_active(sig) {
                let mut old: libc::sigaction = std::mem::zeroed();
                if real_sigaction(sig, std::ptr::null(), &mut old) == 0 {
                    let prior = SavedHandler {
                        action: old.sa_sigaction,
                        flags: old.sa_flags,
                    };
                    // Ignore `SIG_DFL`/`SIG_IGN` and a re-install over ourselves.
                    SAVED_HANDLERS[i] =
                        if prior.action > 1 && prior.action != pengudroid_fault_handler as usize {
                            prior
                        } else {
                            NO_HANDLER
                        };
                }
            }
            install_user_handler(real_sigaction, sig, &sa, std::ptr::null_mut());
        }
        if std::env::var_os("PENGUDROID_DEBUG_FAULTS").is_some() {
            let mut now: libc::sigaction = std::mem::zeroed();
            let ours = pengudroid_fault_handler as usize;
            for (i, &sig) in CRASH_SIGNALS.iter().enumerate() {
                let installed = if special_trampoline_active(sig) {
                    SPECIAL[special_index(sig).unwrap()].fallback.load(std::sync::atomic::Ordering::Acquire)
                        == ours
                } else {
                    real_sigaction(sig, std::ptr::null(), &mut now) == 0
                        && now.sa_sigaction == ours
                };
                eprintln!(
                    "[pengudroid] fault hook sig={sig} installed={installed} now={:#x} ours={ours:#x} art-first={}",
                    now.sa_sigaction,
                    special_trampoline_active(sig)
                );
            }
        }
    }
}

/// ART's handler for a fault in generated code, as registered through
/// `AddSpecialSignalHandlerFn`: it returns whether it resolved the fault (an
/// implicit null check becomes an exception, an implicit suspend check calls
/// `art_quick_implicit_suspend`), in which case the interrupted thread resumes
/// at the entry point the handler installed in the signal context.
type SpecialHandler = unsafe extern "C" fn(c_int, *mut c_void, *mut c_void) -> bool;

/// The signals ART registers handlers for: `SIGSEGV` always, `SIGBUS` for the
/// userfaultfd collector.
const SPECIAL_SIGNALS: [c_int; 2] = [libc::SIGSEGV, libc::SIGBUS];
const MAX_SPECIAL_HANDLERS: usize = 4;

/// One signal's chain. Everything the signal handler reads is atomic and is
/// published before any fault can arrive; the mutex only serialises
/// registration and is never taken from the handler.
struct SpecialTable {
    /// ART's handlers in registration order, as raw function pointers (0 =
    /// free slot), so that the handler can read them lock-free.
    handlers: [std::sync::atomic::AtomicUsize; MAX_SPECIAL_HANDLERS],
    /// What runs when they all decline: the handler that was installed before
    /// ART's (normally [`pengudroid_fault_handler`]), raw pointer and flags.
    fallback: std::sync::atomic::AtomicUsize,
    fallback_flags: std::sync::atomic::AtomicI32,
    /// Whether the kernel-level handler is currently the trampoline.
    trampoline: std::sync::atomic::AtomicBool,
    registration: std::sync::Mutex<()>,
}

impl SpecialTable {
    const fn new() -> Self {
        Self {
            handlers: [const { std::sync::atomic::AtomicUsize::new(0) }; MAX_SPECIAL_HANDLERS],
            fallback: std::sync::atomic::AtomicUsize::new(0),
            fallback_flags: std::sync::atomic::AtomicI32::new(0),
            trampoline: std::sync::atomic::AtomicBool::new(false),
            registration: std::sync::Mutex::new(()),
        }
    }
}

static SPECIAL: [SpecialTable; SPECIAL_SIGNALS.len()] =
    [SpecialTable::new(), SpecialTable::new()];

fn special_index(sig: c_int) -> Option<usize> {
    SPECIAL_SIGNALS.iter().position(|&s| s == sig)
}

fn special_trampoline_active(sig: c_int) -> bool {
    special_index(sig).is_some_and(|index| {
        SPECIAL[index]
            .trampoline
            .load(std::sync::atomic::Ordering::Acquire)
    })
}

/// Run ART's handlers first; a fault they leave unresolved goes to the handler
/// that was installed before them.
unsafe extern "C" fn special_trampoline(sig: c_int, info: *mut c_void, ctx: *mut c_void) {
    #[cfg(all(target_arch = "aarch64", feature = "aurora-yandex-taxi-test"))]
    if unsafe { aurora_yandex_taxi_test::psdk::recover_vfork(sig, info, ctx) } {
        return;
    }
    if let Some(index) = special_index(sig) {
        let table = &SPECIAL[index];
        for slot in table.handlers.iter() {
            let raw = slot.load(std::sync::atomic::Ordering::Acquire);
            if raw == 0 {
                continue;
            }
            let handler: SpecialHandler = std::mem::transmute::<usize, SpecialHandler>(raw);
            if handler(sig, info, ctx) {
                return;
            }
        }
        let fallback = table.fallback.load(std::sync::atomic::Ordering::Acquire);
        if fallback > 1 {
            let flags = table.fallback_flags.load(std::sync::atomic::Ordering::Acquire);
            if flags & libc::SA_SIGINFO != 0 {
                let f: unsafe extern "C" fn(c_int, *mut c_void, *mut c_void) =
                    std::mem::transmute::<usize, unsafe extern "C" fn(c_int, *mut c_void, *mut c_void)>(
                        fallback,
                    );
                f(sig, info, ctx);
            } else {
                let f: unsafe extern "C" fn(c_int) =
                    std::mem::transmute::<usize, unsafe extern "C" fn(c_int)>(fallback);
                f(sig);
            }
            return;
        }
        // Nobody's handler: restore the default disposition, so that the
        // faulting instruction terminates the process when it re-executes.
        let mut default: libc::sigaction = std::mem::zeroed();
        libc::sigemptyset(&mut default.sa_mask);
        libc::sigaction(sig, &default, std::ptr::null_mut());
    }
}

/// Install a handler for `sig` *below* ART's special handlers. While the
/// trampoline is the kernel-level handler, `sa` only replaces what runs after
/// ART's handlers decline, and the previous such handler is reported back, as
/// libsigchain does for the application's own `sigaction` calls. Otherwise it
/// is a plain `sigaction`.
unsafe fn install_user_handler(
    real_sigaction: RealSigaction,
    sig: c_int,
    sa: *const libc::sigaction,
    old: *mut libc::sigaction,
) -> c_int {
    if let Some(index) = special_index(sig) {
        let table = &SPECIAL[index];
        if table.trampoline.load(std::sync::atomic::Ordering::Acquire) {
            let _guard = table
                .registration
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let requested = if sa.is_null() {
                0
            } else {
                (*sa).sa_sigaction
            };
            let requested_flags = if sa.is_null() {
                0
            } else {
                (*sa).sa_flags
            };
            let previous_action = table
                .fallback
                .swap(requested, std::sync::atomic::Ordering::SeqCst);
            let previous_flags = table
                .fallback_flags
                .swap(requested_flags, std::sync::atomic::Ordering::SeqCst);
            if !old.is_null() {
                (*old) = std::mem::zeroed();
                (*old).sa_sigaction = previous_action;
                (*old).sa_flags = previous_flags;
                libc::sigemptyset(&mut (*old).sa_mask);
            }
            return 0;
        }
    }
    real_sigaction(sig, sa, old)
}

/// `AddSpecialSignalHandlerFn(signal, action)` — Android's `libsigchain`.
///
/// ART installs its handlers for faults in generated code through this chain:
/// implicit null checks, implicit suspend checks (`ldr x21, [x21]` in arm64
/// code) and stack overflow checks only work when `art_sigsegv_handler` runs
/// on `SIGSEGV`. Bionic's libsigchain does so with Bionic TLS and its own
/// alternate stack, which corrupts a glibc thread; the shim installs a plain
/// trampoline instead, which runs ART's handlers and then the handler that
/// was there before (normally [`pengudroid_fault_handler`]).
///
/// The stub used to report success without installing anything, which left
/// ahead-of-time compiled code — always built with implicit checks — crashing
/// on its first suspend check.
#[no_mangle]
pub unsafe extern "C" fn AddSpecialSignalHandlerFn(signal: c_int, action: *const c_void) -> bool {
    let Some(index) = special_index(signal) else {
        return false;
    };
    if action.is_null() {
        return false;
    }
    // `SigchainAction` begins with the Bionic `struct sigaction`, whose first
    // member is the handler.
    let handler = unsafe { *(action as *const usize) };
    if handler < 2 {
        return false;
    }
    let Some(real_sigaction) = dlsym_next::<RealSigaction>(b"sigaction\0") else {
        return false;
    };
    let table = &SPECIAL[index];
    let _guard = table
        .registration
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut free = None;
    for (slot_index, slot) in table.handlers.iter().enumerate() {
        let current = slot.load(std::sync::atomic::Ordering::SeqCst);
        if current == handler {
            return true;
        }
        if current == 0 && free.is_none() {
            free = Some(slot_index);
        }
    }
    let Some(free) = free else {
        return false;
    };
    if !table.trampoline.load(std::sync::atomic::Ordering::SeqCst) {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = special_trampoline as usize;
        sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        libc::sigfillset(&mut sa.sa_mask);
        // The mask ART asks for: everything but the synchronous faults.
        for allowed in [libc::SIGABRT, libc::SIGBUS, libc::SIGFPE, libc::SIGILL, libc::SIGSEGV] {
            libc::sigdelset(&mut sa.sa_mask, allowed);
        }
        let mut old: libc::sigaction = std::mem::zeroed();
        if real_sigaction(signal, &sa, &mut old) != 0 {
            return false;
        }
        let prior = old.sa_sigaction;
        if prior > 1 && prior != special_trampoline as usize {
            table
                .fallback
                .store(prior, std::sync::atomic::Ordering::Release);
            table
                .fallback_flags
                .store(old.sa_flags, std::sync::atomic::Ordering::Release);
        }
        table
            .trampoline
            .store(true, std::sync::atomic::Ordering::Release);
        if std::env::var_os("PENGUDROID_DEBUG_FAULTS").is_some() {
            eprintln!(
                "[pengudroid] ART special handler {handler:#x} first on sig={signal}; previous {prior:#x} kept as fallback"
            );
        }
    }
    table.handlers[free].store(handler, std::sync::atomic::Ordering::Release);
    true
}

/// `RemoveSpecialSignalHandlerFn(signal, action)` — see
/// [`AddSpecialSignalHandlerFn`]. Removing the last handler gives the signal
/// back to the handler ART found installed.
#[no_mangle]
pub unsafe extern "C" fn RemoveSpecialSignalHandlerFn(
    signal: c_int,
    action: *const c_void,
) -> bool {
    let Some(index) = special_index(signal) else {
        return false;
    };
    let handler = if action.is_null() {
        0
    } else {
        unsafe { *(action as *const usize) }
    };
    let Some(real_sigaction) = dlsym_next::<RealSigaction>(b"sigaction\0") else {
        return false;
    };
    let table = &SPECIAL[index];
    let _guard = table
        .registration
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut removed = false;
    for slot in table.handlers.iter() {
        if slot.load(std::sync::atomic::Ordering::SeqCst) == handler {
            slot.store(0, std::sync::atomic::Ordering::Release);
            removed = true;
        }
    }
    if removed
        && table.handlers.iter().all(|s| s.load(std::sync::atomic::Ordering::SeqCst) == 0)
        && table.trampoline.swap(false, std::sync::atomic::Ordering::SeqCst)
    {
        let fallback = table.fallback.load(std::sync::atomic::Ordering::SeqCst);
        let mut restored: libc::sigaction = std::mem::zeroed();
        libc::sigemptyset(&mut restored.sa_mask);
        if fallback > 1 {
            restored.sa_sigaction = fallback;
            restored.sa_flags = table
                .fallback_flags
                .load(std::sync::atomic::Ordering::SeqCst);
        }
        real_sigaction(signal, &restored, std::ptr::null_mut());
    }
    removed
}

/// Give the handler that was installed before ours a chance to resolve `sig`.
///
/// Returns `true` when it did — ART's userfaultfd `SIGBUS` handler returns after
/// populating the faulting page, and the faulting instruction then re-executes.
///
/// # Safety
/// Must be called from a signal handler with the signal's own `siginfo_t` and
/// `ucontext_t`.
unsafe fn chain_to_saved_handler(sig: c_int, info: *mut c_void, ctx: *mut c_void) -> bool {
    let Some(index) = CRASH_SIGNALS.iter().position(|&s| s == sig) else {
        return false;
    };
    let saved = SAVED_HANDLERS[index];
    if saved.action == NO_HANDLER.action {
        return false;
    }
    if saved.flags & libc::SA_SIGINFO != 0 {
        let f: unsafe extern "C" fn(c_int, *mut c_void, *mut c_void) = std::mem::transmute::<
            usize,
            unsafe extern "C" fn(c_int, *mut c_void, *mut c_void),
        >(saved.action);
        f(sig, info, ctx);
    } else {
        let f: unsafe extern "C" fn(c_int) =
            std::mem::transmute::<usize, unsafe extern "C" fn(c_int)>(saved.action);
        f(sig);
    }
    true
}

#[cfg(target_arch = "aarch64")]
static NTERP_VIRTUAL_PC: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_arch = "aarch64")]
static NTERP_NPE_ENTRY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(target_arch = "aarch64")]
unsafe fn is_nterp_virtual_null(pc: u64) -> bool {
    if NTERP_VIRTUAL_PC.load(std::sync::atomic::Ordering::Acquire) == 0 {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(pc as *const c_void, &mut info) != 0
            && !info.dli_fbase.is_null()
            && !info.dli_fname.is_null()
            && std::ffi::CStr::from_ptr(info.dli_fname)
                .to_bytes()
                .ends_with(b"/libart.so")
            && pc == info.dli_fbase as u64 + 0x719ba4
        {
            let base = info.dli_fbase as usize;
            NTERP_NPE_ENTRY.store(
                (base + 0x298510) as u64,
                std::sync::atomic::Ordering::Release,
            );
            NTERP_VIRTUAL_PC.store(
                (base + 0x719ba4) as u64,
                std::sync::atomic::Ordering::Release,
            );
        }
    }
    pc == NTERP_VIRTUAL_PC.load(std::sync::atomic::Ordering::Acquire)
}

#[cfg(target_arch = "aarch64")]
unsafe fn recover_nterp_null(ctx: *mut c_void, fault_address: u64) -> bool {
    let pc = fault_rip(ctx);
    let base = pc.wrapping_sub(0x719ba4);
    let sp = fault_rsp(ctx) as *mut usize;
    let method = if sp.is_null() { 0 } else { std::ptr::read(sp) };
    type ValidMethod = unsafe extern "C" fn(usize) -> bool;
    type ValidReturn = unsafe extern "C" fn(*mut usize, u64) -> bool;
    let valid_method: ValidMethod = std::mem::transmute(base + 0x67787c);
    let valid_return: ValidReturn = std::mem::transmute(base + 0x306210);
    let trace = std::env::var_os("PENGUDROID_TRACE_NTERP").is_some();
    if trace {
        eprintln!("[nterp-null] pc={pc:#x} sp={sp:p} method={method:#x}");
    }
    let method_ok = valid_method(method);
    let return_ok = valid_return(sp, pc + 4);
    if trace {
        eprintln!("[nterp-null] valid_method={method_ok} valid_return={return_ok}");
    }
    if !method_ok || !return_ok {
        return false;
    }
    // Exact NullPointerHandler::Action recovery from ART's arm64 handler.
    let uc = ctx as *mut libc::ucontext_t;
    (*uc).uc_mcontext.sp -= std::mem::size_of::<u64>() as u64;
    std::ptr::write((*uc).uc_mcontext.sp as *mut u64, pc + 4);
    (*uc).uc_mcontext.regs[30] = fault_address;
    (*uc).uc_mcontext.pc = NTERP_NPE_ENTRY.load(std::sync::atomic::Ordering::Acquire);
    if trace {
        eprintln!("[nterp-null] recovered through ART NPE entrypoint");
    }
    true
}

#[cfg(target_arch = "arm")]
static NTERP_ARM_BASE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Recognize the implicit receiver null check in the Android 17 ARM32 nterp.
/// There are multiple code copies in the packaged libart, so an offset allowlist
/// misses the active one. Match the complete local instruction sequence instead:
/// resolve the receiver, load its vtable/null object, then fetch the method.
/// Helper/trampoline opcodes are checked as well because their offsets are from
/// BuildId 998eefb714df4a5a062f2f108e02a65b.
#[cfg(target_arch = "arm")]
unsafe fn is_nterp_virtual_null(pc: u64) -> bool {
    let mut info: libc::Dl_info = std::mem::zeroed();
    if pc < 4
        || libc::dladdr(pc as *const c_void, &mut info) == 0
        || info.dli_fbase.is_null()
        || info.dli_fname.is_null()
        || !std::ffi::CStr::from_ptr(info.dli_fname)
            .to_bytes()
            .ends_with(b"/libart.so")
    {
        return false;
    }
    let pc = pc as usize;
    let null_check = std::ptr::read_unaligned((pc - 4) as *const u32) == 0x1021f855
        && std::ptr::read_unaligned(pc as *const u16) == 0x680a
        && std::ptr::read_unaligned((pc + 2) as *const u32) == 0x0274f102
        && std::ptr::read_unaligned((pc + 6) as *const u32) == 0x0020f852;
    if !null_check {
        return false;
    }
    let base = info.dli_fbase as usize;
    let valid_method_entry = (base + 0x307d90) as *const u32;
    let npe_entry = (base + 0xd4c60) as *const u32;
    if std::ptr::read_unaligned(valid_method_entry) != 0x41f0e92d
        || std::ptr::read_unaligned(npe_entry) != 0x1fffe92d
    {
        return false;
    }
    NTERP_ARM_BASE.store(base, std::sync::atomic::Ordering::Release);
    true
}

#[cfg(target_arch = "arm")]
unsafe fn recover_nterp_null(ctx: *mut c_void, fault_address: u64) -> bool {
    // ART's implicit null checks are restricted to the zero page. Be stricter
    // here: all verified nterp invoke_virtual failures use address zero.
    if ctx.is_null() || fault_address != 0 {
        return false;
    }
    let base = NTERP_ARM_BASE.load(std::sync::atomic::Ordering::Acquire);
    if base == 0 {
        return false;
    }
    let uc = ctx as *mut libc::ucontext_t;
    let mc = &mut (*uc).uc_mcontext;
    let sp = mc.arm_sp as *mut u32;
    if sp.is_null() || (sp as usize) % std::mem::size_of::<u32>() != 0 {
        return false;
    }
    type ValidMethod = unsafe extern "C" fn(usize) -> bool;
    // mini-debuginfo symbols contain the even Thumb function address; BLX
    // requires bit zero to select Thumb mode.
    let valid_method: ValidMethod = std::mem::transmute(base + 0x307d90 + 1);
    let method = std::ptr::read(sp) as usize;
    if !valid_method(method) {
        return false;
    }
    if std::env::var_os("PENGUDROID_TRACE_NTERP").is_some() {
        eprintln!(
            "[nterp-null] ARM32 pc={:#x} sp={sp:p} method={method:#x}",
            mc.arm_pc
        );
    }

    // NullPointerHandler::Action on ARM: the faulting ldr r2,[r1] is a
    // 16-bit Thumb instruction. Push its return PC with the Thumb bit, pass
    // the null address in LR and enter ART's own exception trampoline.
    let return_pc = (mc.arm_pc + 2) | 1;
    mc.arm_sp -= std::mem::size_of::<u32>() as u32;
    std::ptr::write(mc.arm_sp as *mut u32, return_pc);
    mc.arm_lr = fault_address as u32;
    mc.arm_pc = (base + 0xd4c60 + 1) as u32;
    mc.arm_cpsr |= 1 << 5;
    if std::env::var_os("PENGUDROID_TRACE_NTERP").is_some() {
        eprintln!("[nterp-null] ARM32 recovered through ART NPE entrypoint");
    }
    true
}

extern "C" fn pengudroid_fault_handler(sig: c_int, info: *mut c_void, ctx: *mut c_void) {
    #[cfg(all(target_arch = "aarch64", feature = "aurora-yandex-taxi-test"))]
    if unsafe { aurora_yandex_taxi_test::psdk::recover_vfork(sig, info, ctx) } {
        return;
    }
    #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
    if sig == libc::SIGSEGV && unsafe { is_nterp_virtual_null(fault_rip(ctx)) } {
        let address = if info.is_null() {
            0
        } else {
            unsafe { (*(info as *const libc::siginfo_t)).si_addr() as u64 }
        };
        if unsafe { recover_nterp_null(ctx, address) } {
            return;
        }
    }
    // Let whoever had the signal first resolve it. ART's userfaultfd `SIGBUS`
    // handler returns after copying the missing page in, and the faulting
    // instruction simply re-executes; dumping and exiting here would turn a
    // normal compacting collection into a crash.
    // Diagnostic escape for a fault which ART's own handler otherwise turns
    // into an unhelpful nested `HandleUnexpectedSignal reenter` message.
    // Normal operation keeps the existing chain-first behaviour, including
    // ART's resolvable userfaultfd SIGBUS faults.
    let dump_before_art = std::env::var_os("PENGUDROID_DUMP_BEFORE_ART").is_some();
    if !dump_before_art && unsafe { chain_to_saved_handler(sig, info, ctx) } {
        return;
    }
    // Write first, allocate later: if the fault happened inside the allocator or
    // on an exhausted stack, anything fancier may never run.
    const ENTER: &[u8] = b"\n[pengudroid] fault handler entered\n";
    unsafe { libc::write(2, ENTER.as_ptr() as *const c_void, ENTER.len()) };
    let rip = unsafe { fault_rip(ctx) };
    let rsp = unsafe { fault_rsp(ctx) };
    let (addr, code) = if info.is_null() {
        (0, 0)
    } else {
        let info = unsafe { &*(info as *const libc::siginfo_t) };
        (unsafe { info.si_addr() } as usize, info.si_code)
    };
    let mut out = [0u8; 8192];
    let mut n = 0usize;
    append(
        &mut out,
        &mut n,
        &format!("[pengudroid] fatal signal {sig} code={code} rip={rip:#x} rsp={rsp:#x} addr={addr:#x}\n"),
    );
    // Preserve the register dump even if the unwinder itself faults on the
    // corrupted guest stack; previously everything was written only after it.
    unsafe { libc::write(2, out.as_ptr() as *const c_void, n) };
    n = 0;
    unsafe {
        append_fault_details(&mut out, &mut n, ctx, rip);
        libc::write(2, out.as_ptr() as *const c_void, n);
    }
    n = 0;
    if SKIP_UNWINDER.load(std::sync::atomic::Ordering::Relaxed) {
        append(
            &mut out,
            &mut n,
            "[pengudroid] unwinder skipped (PENGUDROID_CRASH_BT_FRAMES)\n",
        );
    } else {
        append(&mut out, &mut n, "[pengudroid] unwinding with libc backtrace()\n");
        unsafe {
            libc::write(2, out.as_ptr() as *const c_void, n);
        }
        n = 0;
        unsafe {
            let mut frames = [std::ptr::null_mut::<c_void>(); 48];
            let count = backtrace(frames.as_mut_ptr(), frames.len() as c_int).max(0) as usize;
            for (i, &frame) in frames[..count].iter().enumerate() {
                if frame.is_null() {
                    continue;
                }
                let mut info: libc::Dl_info = std::mem::zeroed();
                let mut line = format!("[pengudroid]   #{i} {frame:p}");
                if libc::dladdr(frame, &mut info) != 0 {
                    if !info.dli_fbase.is_null() {
                        line.push_str(&format!(
                            " +{:#x}",
                            frame as usize - info.dli_fbase as usize
                        ));
                    }
                    if !info.dli_sname.is_null() {
                        line.push(' ');
                        line.push_str(&std::ffi::CStr::from_ptr(info.dli_sname).to_string_lossy());
                    }
                    if !info.dli_fname.is_null() {
                        line.push_str(" (");
                        line.push_str(&std::ffi::CStr::from_ptr(info.dli_fname).to_string_lossy());
                        line.push(')');
                    }
                }
                line.push('\n');
                append(&mut out, &mut n, &line);
                if n >= out.len() {
                    break;
                }
            }
            append(&mut out, &mut n, "[pengudroid] end of backtrace\n");
        }
    }
    append(
        &mut out,
        &mut n,
        "[pengudroid] frame-pointer chain (interrupted thread):\n",
    );
    unsafe {
        append_frame_chain(&mut out, &mut n, fault_rbp(ctx), rsp);
        append(&mut out, &mut n, "[pengudroid] end of frame chain\n");
        libc::write(2, out.as_ptr() as *const c_void, n);
        libc::_exit(128 + sig);
    }
}

/// Read the interrupted program counter out of a `SA_SIGINFO` signal frame.
///
/// # Safety
/// `ctx` must be the `ucontext_t*` from the signal frame.
#[cfg(target_arch = "x86_64")]
unsafe fn fault_rip(ctx: *mut c_void) -> u64 {
    if ctx.is_null() {
        return 0;
    }
    let uc = ctx as *const libc::ucontext_t;
    (*uc).uc_mcontext.gregs[libc::REG_RIP as usize] as u64
}

/// # Safety
/// `ctx` must be the `ucontext_t*` from the signal frame.
#[cfg(target_arch = "aarch64")]
unsafe fn fault_rip(ctx: *mut c_void) -> u64 {
    if ctx.is_null() {
        return 0;
    }
    let uc = ctx as *const libc::ucontext_t;
    (*uc).uc_mcontext.pc
}

/// # Safety
/// `ctx` must be the `ucontext_t*` from the signal frame.
#[cfg(target_arch = "arm")]
unsafe fn fault_rip(ctx: *mut c_void) -> u64 {
    if ctx.is_null() {
        return 0;
    }
    (*(ctx as *const libc::ucontext_t)).uc_mcontext.arm_pc as u64
}

/// Read the interrupted stack pointer out of the signal frame.
///
/// # Safety
/// `ctx` must be the `ucontext_t*` from the signal frame.
#[cfg(target_arch = "x86_64")]
unsafe fn fault_rsp(ctx: *mut c_void) -> u64 {
    if ctx.is_null() {
        return 0;
    }
    let uc = ctx as *const libc::ucontext_t;
    (*uc).uc_mcontext.gregs[libc::REG_RSP as usize] as u64
}

/// # Safety
/// `ctx` must be the `ucontext_t*` from the signal frame.
#[cfg(target_arch = "aarch64")]
unsafe fn fault_rsp(ctx: *mut c_void) -> u64 {
    if ctx.is_null() {
        return 0;
    }
    let uc = ctx as *const libc::ucontext_t;
    (*uc).uc_mcontext.sp
}

/// # Safety
/// `ctx` must be the `ucontext_t*` from the signal frame.
#[cfg(target_arch = "arm")]
unsafe fn fault_rsp(ctx: *mut c_void) -> u64 {
    if ctx.is_null() {
        return 0;
    }
    (*(ctx as *const libc::ucontext_t)).uc_mcontext.arm_sp as u64
}

/// Read the interrupted frame pointer (`rbp`/`x29`).
///
/// # Safety
/// `ctx` must be the `ucontext_t*` from the signal frame.
#[cfg(target_arch = "x86_64")]
unsafe fn fault_rbp(ctx: *mut c_void) -> u64 {
    if ctx.is_null() {
        return 0;
    }
    let uc = ctx as *const libc::ucontext_t;
    (*uc).uc_mcontext.gregs[libc::REG_RBP as usize] as u64
}

/// # Safety
/// `ctx` must be the `ucontext_t*` from the signal frame.
#[cfg(target_arch = "aarch64")]
unsafe fn fault_rbp(ctx: *mut c_void) -> u64 {
    if ctx.is_null() {
        return 0;
    }
    let uc = ctx as *const libc::ucontext_t;
    (*uc).uc_mcontext.regs[29]
}

/// # Safety
/// `ctx` must be the `ucontext_t*` from the signal frame.
#[cfg(target_arch = "arm")]
unsafe fn fault_rbp(ctx: *mut c_void) -> u64 {
    if ctx.is_null() {
        return 0;
    }
    (*(ctx as *const libc::ucontext_t)).uc_mcontext.arm_fp as u64
}

/// Walk the saved frame-pointer chain of the *faulting* thread.
///
/// `backtrace()` unwinds the handler's own stack, so it stops at the frame that
/// took the signal whenever the interrupted code has no unwind info (a JIT, or
/// a C++ runtime built without `.eh_frame` coverage at that point). The frame
/// pointers are still there, so reading them from `rbp` recovers the callers --
/// which is what answers "who asked the bridge to enter guest code".
///
/// # Safety
/// Every read is bounds-checked against plausible stack layout: `rbp` must be
/// pointer-aligned, above the faulting `rsp`, and the chain must move upwards.
unsafe fn append_frame_chain(out: &mut [u8], n: &mut usize, mut rbp: u64, mut rsp: u64) {
    let alignment = (std::mem::size_of::<usize>() - 1) as u64;
    for depth in 0..32u32 {
        if rbp < 0x10000 || rbp & alignment != 0 || rbp <= rsp {
            return;
        }
        let slot = rbp as *const usize;
        let next = unsafe { std::ptr::read_volatile(slot) } as u64;
        let ret = unsafe { std::ptr::read_volatile(slot.add(1)) } as u64;
        if ret < 0x10000 {
            return;
        }
        // No `dladdr` here: it takes the dynamic loader's lock, which the
        // interrupted thread may hold. The mapping says libart, JIT cache or
        // odex just as well.
        unsafe { append_mapping(out, n, &format!("fp#{depth}"), ret) };
        rbp = next;
        rsp += std::mem::size_of::<usize>() as u64 * 2;
    }
}

fn append(out: &mut [u8], n: &mut usize, text: &str) {
    let bytes = text.as_bytes();
    let take = bytes.len().min(out.len() - *n);
    out[*n..*n + take].copy_from_slice(&bytes[..take]);
    *n += take;
}

/// Registers of the interrupted thread and the mappings its PC and return
/// address lie in: enough to place a fault in libart, a JIT cache or an odex
/// without an unwinder.
///
/// # Safety
/// `ctx` must be the `ucontext_t*` from the signal frame or null.
#[allow(unused_variables)]
unsafe fn append_fault_details(out: &mut [u8], n: &mut usize, ctx: *mut c_void, rip: u64) {
    let mut link_register = 0u64;
    #[cfg(target_arch = "aarch64")]
    if !ctx.is_null() {
        let regs = &(*(ctx as *const libc::ucontext_t)).uc_mcontext.regs;
        link_register = regs[30];
        let group = |label: usize, values: &[u64; 6]| {
            format!(
                "[pengudroid]   x{label}={} x{}={} x{}={} x{}={} x{}={} x{}={}\n",
                values[0],
                label + 1,
                values[1],
                label + 2,
                values[2],
                label + 3,
                values[3],
                label + 4,
                values[4],
                label + 5,
                values[5],
            )
        };
        for text in [
            group(0, &[regs[0], regs[1], regs[2], regs[3], regs[4], regs[5]]),
            group(19, &[regs[19], regs[20], regs[21], regs[22], regs[23], regs[24]]),
            group(25, &[regs[25], regs[26], regs[27], regs[28], regs[29], regs[30]]),
        ] {
            append(out, n, &text);
        }
    }
    append_mapping(out, n, "pc", rip);
    if link_register != 0 {
        append_mapping(out, n, "lr", link_register);
    }
}

/// Append the `/proc/self/maps` line containing `address`.
///
/// # Safety
/// Only `open`/`read`/`close` and stack buffers: usable from the handler.
unsafe fn append_mapping(out: &mut [u8], n: &mut usize, what: &str, address: u64) {
    let path = b"/proc/self/maps\0";
    let fd = libc::open(path.as_ptr() as *const c_char, libc::O_RDONLY | libc::O_CLOEXEC);
    if fd < 0 {
        return;
    }
    let mut chunk = [0u8; 4096];
    let mut line = [0u8; 1024];
    let mut line_len = 0usize;
    let mut found = false;
    loop {
        let got = libc::read(fd, chunk.as_mut_ptr() as *mut c_void, chunk.len());
        if got <= 0 {
            break;
        }
        for &byte in &chunk[..got as usize] {
            if byte != b'\n' {
                if line_len < line.len() {
                    line[line_len] = byte;
                    line_len += 1;
                }
                continue;
            }
            let text = &line[..line_len];
            line_len = 0;
            let Some(dash) = text.iter().position(|&b| b == b'-') else { continue };
            let hex = |slice: &[u8]| -> Option<u64> {
                let mut value = 0u64;
                for &b in slice {
                    let digit = match b {
                        b'0'..=b'9' => b - b'0',
                        b'a'..=b'f' => b - b'a' + 10,
                        _ => return None,
                    };
                    value = value.checked_mul(16)?.checked_add(digit as u64)?;
                }
                Some(value)
            };
            let end_dash = text[dash + 1..]
                .iter()
                .position(|&b| b == b' ')
                .map_or(text.len(), |at| dash + 1 + at);
            let (Some(start), Some(end)) = (hex(&text[..dash]), hex(&text[dash + 1..end_dash])) else {
                continue;
            };
            if start <= address && address < end {
                append(out, n, &format!("[pengudroid]   {what} {address:#x} in "));
                let take = text.len().min(out.len().saturating_sub(*n));
                out[*n..*n + take].copy_from_slice(&text[..take]);
                *n += take;
                append(out, n, "\n");
                found = true;
                break;
            }
        }
        if found {
            break;
        }
    }
    libc::close(fd);
    if !found {
        append(out, n, &format!("[pengudroid]   {what} {address:#x} has no mapping\n"));
    }
}

/// Print a symbolized backtrace for log lines containing `PENGUDROID_TRACE_BT`.
///
/// gdb cannot follow the libraries this process `dlopen`s (the shim loads them
/// itself, so `ld.so`'s debug hook never fires and gdb never sees a solib
/// event), which makes "who logged this line" impossible to answer from the
/// debugger. A `dladdr` backtrace from inside the log sink answers it instead:
/// each frame prints `library +offset`, which maps straight back onto the
/// disassembly.
unsafe fn maybe_backtrace(line: &str) {
    static NEEDLE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    static SEEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let needle = NEEDLE.get_or_init(|| std::env::var("PENGUDROID_TRACE_BT").ok());
    let Some(needle) = needle.as_deref() else {
        return;
    };
    if needle.is_empty() || !line.contains(needle) {
        return;
    }
    // A handful is enough to find the call path; a hot line would flood.
    if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 8 {
        return;
    }
    let mut frames = [std::ptr::null_mut::<c_void>(); 40];
    let n = backtrace(frames.as_mut_ptr(), frames.len() as c_int);
    for (i, &frame) in frames[..n.max(0) as usize].iter().enumerate() {
        if frame.is_null() {
            continue;
        }
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(frame, &mut info) == 0 || info.dli_fbase.is_null() {
            let _ = log_to_stderr(ANDROID_LOG_DEBUG, "bt", &format!("  #{i} {frame:p}"));
            continue;
        }
        let lib = if info.dli_fname.is_null() {
            "?".to_string()
        } else {
            cstr_lossy(info.dli_fname)
        };
        let offset = frame as usize - info.dli_fbase as usize;
        let name = if info.dli_sname.is_null() {
            String::new()
        } else {
            format!(" {}", cstr_lossy(info.dli_sname))
        };
        let _ = log_to_stderr(
            ANDROID_LOG_DEBUG,
            "bt",
            &format!("  #{i} {lib}+{offset:#x}{name}"),
        );
    }
    let _ = log_to_stderr(ANDROID_LOG_DEBUG, "bt", "  --");
}

/// The `noreturn` tail of a rendered `__android_log_assert`. Called only from
/// the C shim.
#[cfg(has_variadic_log)]
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_assert_message(
    cond: *const c_char,
    tag: *const c_char,
    rendered: *const c_char,
) -> ! {
    let tag = cstr_lossy(tag);
    let cond = cstr_lossy(cond);
    let _ = log_to_stderr(ANDROID_LOG_FATAL, &tag, &cstr_lossy(rendered));
    if !cond.is_empty() {
        let _ = log_to_stderr(
            ANDROID_LOG_FATAL,
            &tag,
            &format!("assertion failed: {cond}"),
        );
    }
    libc::abort()
}

/// Heap allocation for the C shim's long-message path, so the shim never has to
/// bind to a particular host libc's `malloc` symbol. The block is deliberately
/// process-lifetime (one allocation per oversized log line): log volume is
/// small and leaking avoids a size-tracking table on the hot path.
#[cfg(has_variadic_log)]
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_alloc(bytes: usize) -> *mut c_char {
    let layout = match std::alloc::Layout::from_size_align(bytes, 1) {
        Ok(l) => l,
        Err(_) => return std::ptr::null_mut(),
    };
    std::alloc::alloc(layout) as *mut c_char
}

/// No-op counterpart of [`__pengudroid_alloc`] (the block is not reclaimed).
#[cfg(has_variadic_log)]
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_free(_ptr: *mut c_char) {}

/// `__android_log_write(prio, tag, text)` — no formatting involved.
///
/// Returns the number of bytes written, or a negative value on error.
#[no_mangle]
pub unsafe extern "C" fn __android_log_write(
    prio: c_int,
    tag: *const c_char,
    text: *const c_char,
) -> c_int {
    if text.is_null() {
        return -1;
    }
    let tag = cstr_lossy(tag);
    let text = cstr_lossy(text);
    log_to_stderr(prio, &tag, &text) as c_int
}

/// The C shim implements the actual `va_list` ABI. If built without a C
/// compiler, keep the old fallback: log the format string without reading ap.
#[cfg(not(has_variadic_log))]
#[no_mangle]
pub unsafe extern "C" fn __android_log_vprint(
    prio: c_int,
    tag: *const c_char,
    fmt: *const c_char,
    _ap: *mut c_void,
) -> c_int {
    if fmt.is_null() {
        return -1;
    }
    log_to_stderr(prio, &cstr_lossy(tag), &cstr_lossy(fmt)) as c_int
}

/// `__android_log_assert(cond, tag, fmt, ...)` — see the C shim declared above.
#[cfg(not(has_variadic_log))]
/// Fallback when no C compiler was available at build time: log the format
/// string verbatim and abort, matching Bionic's `noreturn` semantics.
#[no_mangle]
pub unsafe extern "C" fn __android_log_assert(
    cond: *const c_char,
    tag: *const c_char,
    fmt: *const c_char,
) -> ! {
    let tag = cstr_lossy(tag);
    let _ = log_to_stderr(ANDROID_LOG_FATAL, &tag, &cstr_lossy(fmt));
    if !cond.is_null() {
        let _ = log_to_stderr(
            ANDROID_LOG_FATAL,
            &tag,
            &format!("assertion failed: {}", cstr_lossy(cond)),
        );
    }
    libc::abort()
}

/// `__android_log_buf_write(buf_id, prio, tag, text)`.
///
/// The shim has no per-buffer log devices (radio/system/events/main), so
/// `buf_id` is ignored and the entry point behaves exactly like
/// [`__android_log_write`]. Returns the number of bytes written, or a negative
/// value on error.
#[no_mangle]
pub unsafe extern "C" fn __android_log_buf_write(
    _buf_id: c_int,
    prio: c_int,
    tag: *const c_char,
    text: *const c_char,
) -> c_int {
    if text.is_null() {
        return -1;
    }
    let tag = cstr_lossy(tag);
    let text = cstr_lossy(text);
    log_to_stderr(prio, &tag, &text) as c_int
}

/// `__android_log_is_loggable(prio, tag, default_prio)`.
///
/// VERBOSE/DEBUG are opt-in because per-frame input logging otherwise dominates
/// touch latency on the device. INFO and more important priorities remain on.
#[no_mangle]
pub unsafe extern "C" fn __android_log_is_loggable(
    prio: c_int,
    tag: *const c_char,
    _default_prio: c_int,
) -> c_int {
    i32::from(log_tag_priority_enabled(
        prio,
        &cstr_lossy(tag),
        debug_log_enabled(),
    ))
}

/// `__android_log_is_loggable_len(prio, tag, len, default_prio)`.
///
/// Length-bounded variant of [`__android_log_is_loggable`]. `len` is ignored.
#[no_mangle]
pub unsafe extern "C" fn __android_log_is_loggable_len(
    prio: c_int,
    tag: *const c_char,
    _len: usize,
    _default_prio: c_int,
) -> c_int {
    i32::from(log_tag_priority_enabled(
        prio,
        &cstr_lossy(tag),
        debug_log_enabled(),
    ))
}

// ---------------------------------------------------------------------------
// errno (<errno.h>)
// ---------------------------------------------------------------------------

/// `__errno()` — Bionic's accessor for the calling thread's `errno` slot.
///
/// Android exposes `errno` through a function rather than a bare symbol, so we
/// forward to glibc's thread-local [`libc::__errno_location`]. Writing through
/// the returned pointer is therefore visible to both the shim and the guest.
#[no_mangle]
pub unsafe extern "C" fn __errno() -> *mut c_int {
    libc::__errno_location()
}

// ---------------------------------------------------------------------------
// ashmem emulation (<cutils/ashmem.h>)
// ---------------------------------------------------------------------------

/// Create an anonymous, sealable shared-memory region backed by a `memfd`,
/// emulating `ashmem_create_region` without the legacy `/dev/ashmem` driver.
///
/// The returned fd is sized to `size` bytes via `ftruncate`. A zero `size` is
/// rejected (Android treats it as an error). `name` is used as the memfd's
/// name; the portion up to the first interior NUL is honored, and an empty name
/// falls back to `"ashmem"`.
///
/// The memfd is created with `MFD_ALLOW_SEALING` so that
/// [`ashmem_pin_region`] can apply seals; without that flag the kernel rejects
/// `F_ADD_SEALS` with `EPERM`.
pub fn create_ashmem(name: &str, size: usize) -> std::io::Result<RawFd> {
    if size == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "ashmem region size must be non-zero",
        ));
    }

    let trimmed = name.split('\0').next().unwrap_or("");
    let effective = if trimmed.is_empty() {
        "ashmem"
    } else {
        trimmed
    };
    // `effective` is guaranteed NUL-free by the split above.
    let cname = CString::new(effective)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;

    let fd = unsafe { libc::memfd_create(cname.as_ptr(), libc::MFD_ALLOW_SEALING) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }

    if unsafe { libc::ftruncate(fd, size as libc::off_t) } != 0 {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(err);
    }
    Ok(fd)
}

mod ashmem_legacy;

fn ashmem_has_future_write_seal() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let Ok(fd) = create_ashmem("pengudroid-seal-probe", 4096) else {
            return false;
        };
        let supported = unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, libc::F_SEAL_FUTURE_WRITE) } == 0;
        unsafe { libc::close(fd) };
        supported
    })
}

/// `ashmem_create_region(name, size)` — use real ashmem if memfd cannot
/// preserve an existing writer while denying future writable mappings.
#[no_mangle]
pub unsafe extern "C" fn ashmem_create_region(name: *const c_char, size: usize) -> c_int {
    let name = if name.is_null() {
        "ashmem".to_string()
    } else {
        cstr_lossy(name)
    };
    if size == 0 {
        *libc::__errno_location() = libc::EINVAL;
        return -1;
    }
    let region = if ashmem_has_future_write_seal() {
        create_ashmem(&name, size)
    } else {
        // If neither backend can enforce read-only, keep unprotected memfd
        // allocation working. set_prot will still report the seal failure.
        ashmem_legacy::create(&name, size).or_else(|_| create_ashmem(&name, size))
    };
    match region {
        Ok(fd) => fd,
        Err(err) => {
            *libc::__errno_location() = err.raw_os_error().unwrap_or(libc::EINVAL);
            -1
        }
    }
}

/// Restrict future writable mappings of a memfd-backed ashmem region.
/// Existing mappings remain usable, as on ashmem. Chromium checks the actual
/// seals before accepting a read-only shared-memory handle.
#[no_mangle]
pub unsafe extern "C" fn ashmem_set_prot_region(fd: c_int, prot: c_int) -> c_int {
    let seals = libc::fcntl(fd, libc::F_GET_SEALS);
    if seals < 0 {
        let err = *libc::__errno_location();
        if ashmem_legacy::matches(fd) {
            return ashmem_legacy::set_prot(fd, prot);
        }
        *libc::__errno_location() = err;
        return -1;
    }
    if prot & libc::PROT_WRITE != 0 {
        if seals & (libc::F_SEAL_WRITE | libc::F_SEAL_FUTURE_WRITE) != 0 {
            *libc::__errno_location() = libc::EINVAL;
            return -1;
        }
        return 0;
    }
    libc::fcntl(fd, libc::F_ADD_SEALS, libc::F_SEAL_FUTURE_WRITE)
}

/// `ashmem_pin_region(fd, offset, len)`.
///
/// There is no Linux equivalent of ashmem pinning, so we approximate it by
/// sealing the memfd against resize (`F_SEAL_SHRINK | F_SEAL_GROW`). Returns
/// `0` on success, `-1` if the seal could not be applied.
#[no_mangle]
pub unsafe extern "C" fn ashmem_pin_region(fd: c_int, offset: usize, len: usize) -> c_int {
    if ashmem_legacy::matches(fd) {
        return ashmem_legacy::pin(fd, offset, len, true);
    }
    let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW;
    if libc::fcntl(fd, libc::F_ADD_SEALS, seals) == 0 {
        0
    } else {
        -1
    }
}

/// `ashmem_unpin_region(fd, offset, len)`.
///
/// **Limitation:** file seals are irreversible, so the seals applied by
/// [`ashmem_pin_region`] cannot be removed. We report success (`0`) so callers
/// that merely balance pin/unpin keep working.
#[no_mangle]
pub unsafe extern "C" fn ashmem_unpin_region(fd: c_int, offset: usize, len: usize) -> c_int {
    if ashmem_legacy::matches(fd) {
        return ashmem_legacy::pin(fd, offset, len, false);
    }
    0
}

/// `ashmem_get_size_region(fd)` — the region's current size, or `-1` on error.
#[no_mangle]
pub unsafe extern "C" fn ashmem_get_size_region(fd: c_int) -> c_int {
    if ashmem_legacy::matches(fd) {
        return ashmem_legacy::size(fd);
    }
    let off = libc::lseek(fd, 0, libc::SEEK_END);
    if off < 0 {
        -1
    } else {
        off as c_int
    }
}

/// `ashmem_set_name(fd, name)`.
///
/// **Limitation:** a memfd's name is fixed at creation time and cannot be
/// changed afterwards. Rather than rename (which is impossible), we report
/// success (`0`) so callers that only check the return value keep working; the
/// name supplied to [`ashmem_create_region`] remains in effect.
#[no_mangle]
pub unsafe extern "C" fn ashmem_set_name(fd: c_int, name: *const c_char) -> c_int {
    if ashmem_legacy::matches(fd) && !name.is_null() {
        return ashmem_legacy::set_name(fd, CStr::from_ptr(name).to_bytes());
    }
    0
}

/// `ashmem_set_size(fd, size)` — resize the region via `ftruncate`.
///
/// Returns `0` on success. A zero `size` is rejected with `-1` (Android treats
/// an empty region as an error), as is any `ftruncate` failure.
#[no_mangle]
pub unsafe extern "C" fn ashmem_set_size(fd: c_int, size: usize) -> c_int {
    if size == 0 {
        return -1;
    }
    if ashmem_legacy::matches(fd) {
        return ashmem_legacy::set_size(fd, size);
    }
    if libc::ftruncate(fd, size as libc::off_t) == 0 {
        0
    } else {
        -1
    }
}

// ---------------------------------------------------------------------------
// Version / identity
// ---------------------------------------------------------------------------

/// `android_get_device_api_level()` — the API level we advertise to guests.
#[cfg_attr(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64")), export_name = "__pengudroid_android_get_device_api_level")]
#[cfg_attr(not(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64"))), no_mangle)]
pub unsafe extern "C" fn android_get_device_api_level() -> c_int {
    ANDROID_API_LEVEL
}

/// `android_get_application_target_sdk_version()` — the target SDK a guest
/// declared, or the device level if it never declared one.
#[cfg_attr(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64")), export_name = "__pengudroid_android_get_application_target_sdk_version")]
#[cfg_attr(not(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64"))), no_mangle)]
pub unsafe extern "C" fn android_get_application_target_sdk_version() -> c_int {
    match TARGET_SDK.load(Ordering::Relaxed) {
        0 => ANDROID_API_LEVEL,
        v => v as c_int,
    }
}

/// `android_set_abort_message(msg)` — record a fatal message for debuggerd.
///
/// We have no crash daemon, so we simply emit it to stderr.
#[no_mangle]
pub unsafe extern "C" fn android_set_abort_message(msg: *const c_char) {
    let msg = cstr_lossy(msg);
    let _ = log_to_stderr(ANDROID_LOG_FATAL, "abort", &format!("abort message: {msg}"));
}

// ---------------------------------------------------------------------------
// Dynamic linker namespaces (<android/dlext.h>)
// ---------------------------------------------------------------------------
//
// Android's linker gives every app an isolated *namespace*: a private library
// search path plus the set of libraries it is allowed to see. PenguDroid has no
// linker namespaces — every guest shares the host's flat, global symbol scope —
// so these entry points are translated to their glibc equivalents.
// `android_dlopen_ext` forwards to `dlopen`; the namespace-management calls
// succeed as no-ops so a caller that sets up an isolated namespace still
// proceeds. This is the same trade Wine makes: a single process-wide namespace
// instead of the platform's isolation model.
//
// Both the public `android_*` spellings (reached by `libart.so` directly) and
// the internal `__loader_*` spellings (reached by `libdl_android.so`) are
// exported: the compat directory points `libdl_android.so` and `ld-android.so`
// at this shim, so whichever name a guest uses resolves here.

/// `android_dlextinfo.flags` bits we act on.
const ANDROID_DLEXT_RESERVED_ADDRESS: u64 = 0x1;
const ANDROID_DLEXT_USE_LIBRARY_FD: u64 = 0x10;
const ANDROID_DLEXT_USE_LIBRARY_FD_OFFSET: u64 = 0x20;

/// `struct android_dlextinfo` — the extended-`dlopen` argument block.
#[repr(C)]
pub struct AndroidDlextinfo {
    pub flags: u64,
    pub reserved_addr: *mut c_void,
    pub reserved_size: usize,
    pub relro_fd: c_int,
    pub library_fd: c_int,
    pub library_fd_offset: i64,
    pub library_namespace: *mut c_void,
}

/// Opaque stand-in for `struct android_namespace_t`.
///
/// PenguDroid has a single global namespace, so a namespace handle carries no
/// state; a fixed non-null address lets callers treat creation as successful.
static DUMMY_NAMESPACE: u8 = 0;

/// Application target SDK version, set by
/// `android_set_application_target_sdk_version`.
static TARGET_SDK: AtomicU32 = AtomicU32::new(0);

/// `android_dlopen_ext(filename, flags, extinfo)` — `dlopen` with Android's
/// extended options.
///
/// `ANDROID_DLEXT_USE_LIBRARY_FD` is honoured by reopening the file through
/// `/proc/self/fd/<fd>`. Relro and namespace options are ignored because
/// PenguDroid has no relro-sharing or namespace isolation. A mandatory
/// `ANDROID_DLEXT_RESERVED_ADDRESS`, however, cannot be ignored: glibc would
/// load elsewhere, after which ART's `dl_iterate_phdr` reservation lookup
/// aborts. Returning `NULL` selects ART's upstream `ElfOatFile` fallback, which
/// maps OAT into the reservation without involving the host dynamic loader.
#[cfg_attr(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64")), export_name = "__pengudroid_android_dlopen_ext")]
#[cfg_attr(not(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64"))), no_mangle)]
pub unsafe extern "C" fn android_dlopen_ext(
    filename: *const c_char,
    flags: c_int,
    extinfo: *const AndroidDlextinfo,
) -> *mut c_void {
    let mut path = cstr_lossy(filename);
    path = resolve_app_library_path(path);
    if !extinfo.is_null() {
        let info = &*extinfo;
        if info.flags & ANDROID_DLEXT_RESERVED_ADDRESS != 0 {
            static LOGGED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !LOGGED.swap(true, Ordering::Relaxed) {
                eprintln!("[pengudroid:dlopen] mandatory reserved address is unsupported by glibc; failing load so ART uses its internal OAT loader");
            }
            return std::ptr::null_mut();
        }
        if info.flags & ANDROID_DLEXT_USE_LIBRARY_FD != 0 {
            // A non-zero `library_fd_offset` (an APK's embedded `.so`) cannot be
            // expressed as a path; fall back to the plain filename in that case.
            let offset = if info.flags & ANDROID_DLEXT_USE_LIBRARY_FD_OFFSET != 0 {
                info.library_fd_offset
            } else {
                0
            };
            if offset == 0 && info.library_fd >= 0 {
                path = format!("/proc/self/fd/{}", info.library_fd);
            }
        }
    }
    open_android_library(path, flags)
}

/// `android_create_namespace(...)` — always succeeds with a stateless handle.
#[no_mangle]
pub unsafe extern "C" fn android_create_namespace(
    _name: *const c_char,
    _ld_library_path: *const c_char,
    _default_library_path: *const c_char,
    _type: u64,
    _permitted_when_isolated_path: *const c_char,
    _parent: *mut c_void,
) -> *mut c_void {
    &DUMMY_NAMESPACE as *const u8 as *mut c_void
}

/// Bionic's per-network DNS entry points.
///
/// The host has one network namespace, so the `netid`/`mark` arguments are
/// ignored. The result list is converted into Bionic's `struct addrinfo`
/// layout — see [`netdb`] for why that matters.
#[no_mangle]
pub unsafe extern "C" fn android_getaddrinfofornet(
    hostname: *const c_char,
    servname: *const c_char,
    hints: *const netdb::BionicAddrinfo,
    _netid: u32,
    _mark: u32,
    res: *mut *mut netdb::BionicAddrinfo,
) -> c_int {
    netdb::resolve(hostname, servname, hints, res)
}

/// `android_getaddrinfofornetwork(hostname, servname, hints, network, res)`.
#[no_mangle]
pub unsafe extern "C" fn android_getaddrinfofornetwork(
    hostname: *const c_char,
    servname: *const c_char,
    hints: *const netdb::BionicAddrinfo,
    _network: *mut c_void,
    res: *mut *mut netdb::BionicAddrinfo,
) -> c_int {
    netdb::resolve(hostname, servname, hints, res)
}

/// `android_getaddrinfo(hostname, servname, hints, res)`.
#[no_mangle]
pub unsafe extern "C" fn android_getaddrinfo(
    hostname: *const c_char,
    servname: *const c_char,
    hints: *const netdb::BionicAddrinfo,
    res: *mut *mut netdb::BionicAddrinfo,
) -> c_int {
    netdb::resolve(hostname, servname, hints, res)
}

/// `android_freeaddrinfo(res)`.
#[no_mangle]
pub unsafe extern "C" fn android_freeaddrinfo(res: *mut netdb::BionicAddrinfo) {
    netdb::free_bionic_addrinfo(res)
}

/// `getaddrinfo` — Bionic's ABI, not glibc's.
///
/// Android code compiled against Bionic headers reads `ai_addr` at offset
/// `0x20`; glibc's own `getaddrinfo` writes it at `0x18`. Every guest `.so`
/// that resolves names therefore has to see the Bionic layout, so the shim
/// interposes the symbol and converts. Host code that needs the glibc layout
/// must call `libc::getaddrinfo` through `dlsym(RTLD_NEXT, ...)`.
#[no_mangle]
pub unsafe extern "C" fn getaddrinfo(
    hostname: *const c_char,
    servname: *const c_char,
    hints: *const netdb::BionicAddrinfo,
    res: *mut *mut netdb::BionicAddrinfo,
) -> c_int {
    netdb::resolve(hostname, servname, hints, res)
}

/// `freeaddrinfo` — releases a list built by the shim's `getaddrinfo`.
#[no_mangle]
pub unsafe extern "C" fn freeaddrinfo(res: *mut netdb::BionicAddrinfo) {
    netdb::free_bionic_addrinfo(res)
}

/// `getnameinfo` — sockaddr/NI flags are ABI-compatible; EAI errors are not.
#[no_mangle]
pub unsafe extern "C" fn getnameinfo(
    address: *const libc::sockaddr,
    address_len: libc::socklen_t,
    host: *mut c_char,
    host_len: libc::socklen_t,
    service: *mut c_char,
    service_len: libc::socklen_t,
    flags: c_int,
) -> c_int {
    netdb::resolve_name(
        address,
        address_len,
        host,
        host_len,
        service,
        service_len,
        flags,
    )
}

/// `gai_strerror` — Bionic's wording and numbering.
#[no_mangle]
pub unsafe extern "C" fn gai_strerror(code: c_int) -> *const c_char {
    netdb::gai_strerror_text(code).as_ptr()
}

/// `__b64_ntop(src, srclen, target, targsize)` — Bionic's base64 encoder.
///
/// glibc keeps the same implementation in `libresolv`, which the shim loads
/// globally at startup.
#[no_mangle]
pub unsafe extern "C" fn __b64_ntop(
    src: *const u8,
    srclen: usize,
    target: *mut c_char,
    targsize: usize,
) -> c_int {
    type F = unsafe extern "C" fn(*const u8, usize, *mut c_char, usize) -> c_int;
    match dlsym_next::<F>(b"__b64_ntop\0") {
        Some(f) => f(src, srclen, target, targsize),
        None => -1,
    }
}

/// `__b64_pton(src, target, targsize)` — Bionic's base64 decoder.
#[no_mangle]
pub unsafe extern "C" fn __b64_pton(src: *const c_char, target: *mut u8, targsize: usize) -> c_int {
    type F = unsafe extern "C" fn(*const c_char, *mut u8, usize) -> c_int;
    match dlsym_next::<F>(b"__b64_pton\0") {
        Some(f) => f(src, target, targsize),
        None => -1,
    }
}

//// Diagnostic boundary for libpng's jmpbuf ownership. Android's ImageDecoder
/// calls this twice around decode/errors; tracing is opt-in and does not alter
/// the real libpng result.
#[no_mangle]
pub unsafe extern "C" fn png_set_longjmp_fn(
    png: *mut c_void,
    longjmp_fn: *mut c_void,
    size: usize,
) -> *mut c_void {
    type Real = unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void;
    let Some(real) = dlsym_next::<Real>(b"png_set_longjmp_fn\0") else {
        return std::ptr::null_mut();
    };
    let trace = std::env::var_os("PENGUDROID_TRACE_PNG").is_some();
    let mut host_libpng16 = false;
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    if unsafe { libc::dladdr(real as *const c_void, &mut info) } != 0 && !info.dli_fname.is_null() {
        let path = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_string_lossy();
        // Host libpng16 embeds glibc's architecture-specific jmp_buf. The
        // guest passes Bionic's 256-byte PNG jmpbuf size. AArch64 glibc uses
        // 312 bytes; this ARM32 Aurora build compares against 392 (0x188),
        // verified both in its setjmp.h ABI and png_set_longjmp_fn machine
        // code. The actual non-local jump still uses our Bionic longjmp_fn;
        // only libpng's capacity check needs the host size.
        host_libpng16 =
            cfg!(any(target_arch = "aarch64", target_arch = "arm")) && path.contains("libpng16.so");
        if trace {
            eprintln!(
                "[png] real={real:p} library={} offset={:#x}",
                path,
                (real as usize).wrapping_sub(info.dli_fbase as usize)
            );
        }
    }
    let real_size = if host_libpng16 && size == 256 {
        if cfg!(target_arch = "arm") {
            392
        } else {
            312
        }
    } else {
        size
    };
    if trace && !png.is_null() {
        let state = |offset: usize| (png as *const u8).add(offset).cast::<usize>().read();
        eprintln!(
            "[png] before png={png:p} longjmp={longjmp_fn:p} size={size} fn={:#x} buf={:#x} sizeField={:#x}",
            state(256), state(264), state(272)
        );
    }
    let result = real(png, longjmp_fn, real_size);
    if trace {
        eprintln!("[png] after png={png:p} result={result:p} host_size={real_size}");
    }
    result
}

// Bionic allocator introspection (`libmemunreachable`).
///
/// The host allocator cannot enumerate its heap, so these report "unsupported"
/// instead of pretending to walk it.
#[no_mangle]
pub unsafe extern "C" fn malloc_iterate(
    _base: usize,
    _size: usize,
    _callback: *mut c_void,
    _arg: *mut c_void,
) -> c_int {
    -1
}

/// `malloc_disable()` — no-op (the host allocator has no stop-the-world mode).
#[no_mangle]
pub unsafe extern "C" fn malloc_disable() {}

/// `malloc_enable()` — no-op.
#[no_mangle]
pub unsafe extern "C" fn malloc_enable() {}

/// `malloc_info()` — unsupported.
#[no_mangle]
pub unsafe extern "C" fn malloc_info() -> c_int {
    -1
}

/// `malloc_backtrace(ptr, frames, count)` — no frames available.
#[no_mangle]
pub unsafe extern "C" fn malloc_backtrace(
    _ptr: *mut c_void,
    _frames: *mut *mut c_void,
    _frame_count: usize,
) -> usize {
    0
}

/// `__get_h_errno()` — Bionic's accessor for the thread's `h_errno`.
///
/// glibc keeps the same value behind `__h_errno_location()`.
#[no_mangle]
pub unsafe extern "C" fn __get_h_errno() -> *mut c_int {
    extern "C" {
        fn __h_errno_location() -> *mut c_int;
    }
    __h_errno_location()
}

/// `android_mallopt(opcode, arg, arg_size)` — Bionic allocator controls.
///
/// The host allocator has no equivalent knobs, so every request reports
/// "unsupported" (`false`); callers treat that as a no-op.
#[no_mangle]
pub unsafe extern "C" fn android_mallopt(
    _opcode: c_int,
    _arg: *mut c_void,
    _arg_size: usize,
) -> bool {
    false
}

/// `android_get_exported_namespace(name)` — the single global namespace.
///
/// ART's `libnativebridge` asks for the "system" namespace and asserts when it
/// is `NULL`, so every name resolves to the same stateless handle.
#[no_mangle]
pub unsafe extern "C" fn android_get_exported_namespace(_name: *const c_char) -> *mut c_void {
    &DUMMY_NAMESPACE as *const u8 as *mut c_void
}

/// `android_link_namespaces(from, to, sonames)` — a no-op success, since the
/// single global namespace already exposes every library.
#[no_mangle]
pub unsafe extern "C" fn android_link_namespaces(
    _from: *mut c_void,
    _to: *mut c_void,
    _shared_libs_sonames: *const c_char,
) -> bool {
    true
}

/// `android_link_namespaces_all_libs(from, to)` — see
/// [`android_link_namespaces`].
#[no_mangle]
pub unsafe extern "C" fn android_link_namespaces_all_libs(
    _from: *mut c_void,
    _to: *mut c_void,
) -> bool {
    true
}

/// `android_init_anonymous_namespace(sonames, search_path)` — no-op success.
#[no_mangle]
pub unsafe extern "C" fn android_init_anonymous_namespace(
    _shared_libs_sonames: *const c_char,
    _library_search_path: *const c_char,
) -> bool {
    true
}

/// `android_dlwarning(obj, f, arg)` — the linker's "this library is not
/// accessible" callback. Nothing is ever inaccessible here, so do nothing.
#[no_mangle]
pub unsafe extern "C" fn android_dlwarning(_obj: *mut c_void, _f: *mut c_void, _arg: *mut c_void) {}

/// `android_set_application_target_sdk_version(target)` — remember the target
/// and report success.
#[cfg_attr(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64")), export_name = "__pengudroid_android_set_application_target_sdk_version")]
#[cfg_attr(not(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64"))), no_mangle)]
pub unsafe extern "C" fn android_set_application_target_sdk_version(target: u32) -> bool {
    TARGET_SDK.store(target, Ordering::Relaxed);
    true
}

/// `android_get_LD_LIBRARY_PATH(buffer, size)` — copy the process's
/// `LD_LIBRARY_PATH` into `buffer` and return it.
#[no_mangle]
pub unsafe extern "C" fn android_get_LD_LIBRARY_PATH(
    buffer: *mut c_char,
    buffer_size: usize,
) -> *mut c_char {
    if buffer.is_null() || buffer_size == 0 {
        return buffer;
    }
    let path = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
    let bytes = path.as_bytes();
    let n = bytes.len().min(buffer_size - 1);
    std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const c_char, buffer, n);
    *buffer.add(n) = 0;
    buffer
}

/// `android_update_LD_LIBRARY_PATH(path)` — update the process's
/// `LD_LIBRARY_PATH`.
#[no_mangle]
pub unsafe extern "C" fn android_update_LD_LIBRARY_PATH(ld_library_path: *const c_char) {
    let path = cstr_lossy(ld_library_path);
    let Ok(cpath) = CString::new(path) else {
        return;
    };
    let name = c"LD_LIBRARY_PATH";
    libc::setenv(name.as_ptr(), cpath.as_ptr(), 1);
}

// `__loader_*` — the internal spellings the Android linker exports and
// `libdl_android.so` calls. Each forwards to the public entry point above.

/// `__loader_android_dlopen_ext` — see [`android_dlopen_ext`].
#[no_mangle]
pub unsafe extern "C" fn __loader_android_dlopen_ext(
    filename: *const c_char,
    flags: c_int,
    extinfo: *const AndroidDlextinfo,
) -> *mut c_void {
    android_dlopen_ext(filename, flags, extinfo)
}

/// `__loader_android_create_namespace` — see [`android_create_namespace`].
#[no_mangle]
pub unsafe extern "C" fn __loader_android_create_namespace(
    name: *const c_char,
    ld_library_path: *const c_char,
    default_library_path: *const c_char,
    r#type: u64,
    permitted_when_isolated_path: *const c_char,
    parent: *mut c_void,
) -> *mut c_void {
    android_create_namespace(
        name,
        ld_library_path,
        default_library_path,
        r#type,
        permitted_when_isolated_path,
        parent,
    )
}

/// `__loader_android_get_exported_namespace` — see
/// [`android_get_exported_namespace`].
#[no_mangle]
pub unsafe extern "C" fn __loader_android_get_exported_namespace(
    name: *const c_char,
) -> *mut c_void {
    android_get_exported_namespace(name)
}

/// `__loader_android_link_namespaces` — see [`android_link_namespaces`].
#[no_mangle]
pub unsafe extern "C" fn __loader_android_link_namespaces(
    from: *mut c_void,
    to: *mut c_void,
    shared_libs_sonames: *const c_char,
) -> bool {
    android_link_namespaces(from, to, shared_libs_sonames)
}

/// `__loader_android_link_namespaces_all_libs` — see
/// [`android_link_namespaces_all_libs`].
#[no_mangle]
pub unsafe extern "C" fn __loader_android_link_namespaces_all_libs(
    from: *mut c_void,
    to: *mut c_void,
) -> bool {
    android_link_namespaces_all_libs(from, to)
}

/// `__loader_android_init_anonymous_namespace` — see
/// [`android_init_anonymous_namespace`].
#[no_mangle]
pub unsafe extern "C" fn __loader_android_init_anonymous_namespace(
    shared_libs_sonames: *const c_char,
    library_search_path: *const c_char,
) -> bool {
    android_init_anonymous_namespace(shared_libs_sonames, library_search_path)
}

/// `__loader_android_dlwarning` — see [`android_dlwarning`].
#[no_mangle]
pub unsafe extern "C" fn __loader_android_dlwarning(
    obj: *mut c_void,
    f: *mut c_void,
    arg: *mut c_void,
) {
    android_dlwarning(obj, f, arg)
}

/// `__loader_android_set_application_target_sdk_version` — see
/// [`android_set_application_target_sdk_version`].
#[no_mangle]
pub unsafe extern "C" fn __loader_android_set_application_target_sdk_version(target: u32) -> bool {
    android_set_application_target_sdk_version(target)
}

/// `__loader_android_get_application_target_sdk_version` — see
/// [`android_get_application_target_sdk_version`].
#[no_mangle]
pub unsafe extern "C" fn __loader_android_get_application_target_sdk_version() -> c_int {
    android_get_application_target_sdk_version()
}

/// `__loader_android_get_LD_LIBRARY_PATH` — see [`android_get_LD_LIBRARY_PATH`].
#[no_mangle]
pub unsafe extern "C" fn __loader_android_get_LD_LIBRARY_PATH(
    buffer: *mut c_char,
    buffer_size: usize,
) -> *mut c_char {
    android_get_LD_LIBRARY_PATH(buffer, buffer_size)
}

/// `__loader_android_update_LD_LIBRARY_PATH` — see
/// [`android_update_LD_LIBRARY_PATH`].
#[no_mangle]
pub unsafe extern "C" fn __loader_android_update_LD_LIBRARY_PATH(ld_library_path: *const c_char) {
    android_update_LD_LIBRARY_PATH(ld_library_path)
}

// The core `__loader_dl*` entry points the Android linker exports. Guests that
// reach for the linker directly (rather than through `libdl.so`) land here; each
// forwards to the matching glibc call.

/// `__loader_dlopen(filename, flags)` — see `dlopen(3)`.
#[no_mangle]
pub unsafe extern "C" fn __loader_dlopen(filename: *const c_char, flags: c_int) -> *mut c_void {
    if filename.is_null() {
        return libc::dlopen(filename, host_dlopen_mode(flags));
    }
    open_android_library(resolve_app_library_path(cstr_lossy(filename)), flags)
}

/// Approximate Android's app-local dependency lookup for bundled libraries
/// whose exports collide with the Android framework's global libraries.
unsafe fn open_android_library(path: String, flags: c_int) -> *mut c_void {
    let prefer_private = flags & libc::RTLD_NOLOAD == 0
        && std::env::var_os("PENGUDROID_NATIVE_LIB_DIRS")
            .is_some_and(|dirs| prefers_private_app_symbols(std::path::Path::new(&path), &dirs));
    let flags = if prefer_private {
        if std::env::var_os("PENGUDROID_TRACE_DLOPEN").is_some() {
            eprintln!("[pengudroid:dlopen] prefer private app symbols for {path}");
        }
        flags | libc::RTLD_DEEPBIND
    } else {
        flags
    };
    let Ok(path) = CString::new(path) else {
        return std::ptr::null_mut();
    };
    #[cfg(all(feature = "memdl", any(target_arch = "aarch64", target_arch = "arm")))]
    if let Some(handle) = memdl::open_original(&path, flags) {
        return handle;
    }
    let handle = during_dlopen(|| libc::dlopen(path.as_ptr(), flags));
    #[cfg(all(feature = "memdl", any(target_arch = "aarch64", target_arch = "arm")))]
    if handle.is_null() {
        let loaded = memdl::dlopen_fallback(path.as_ptr(), flags);
        if !loaded.is_null() {
            return loaded;
        }
    }
    handle
}

thread_local! {
    static IN_DLOPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// Constructors run synchronously on the calling thread and may load other DSOs.
pub(crate) fn during_dlopen<T>(load: impl FnOnce() -> T) -> T {
    let previous = IN_DLOPEN.replace(true);
    let result = load();
    IN_DLOPEN.set(previous);
    result
}

fn prefers_private_app_symbols(path: &std::path::Path, dirs: &std::ffi::OsStr) -> bool {
    let Some(parent) = path.parent().filter(|_| path.is_absolute()) else {
        return false;
    };
    if !std::env::split_paths(dirs).any(|dir| dir == parent) {
        return false;
    }
    match path.file_name().and_then(std::ffi::OsStr::to_str) {
        // Requery must call its own sqlite3_* and JNI registration functions,
        // not libsqlite/libandroid_runtime's.
        Some("libsqlite3x.so") => true,
        // This SDK statically embeds OpenSSL but makes interposable calls to
        // its own CRYPTO_* exports. System BoringSSL uses a different allocator
        // layout: binding CRYPTO_realloc there frees an invalid pointer.
        Some("libMiHoYoMTRSDK.so") => true,
        _ => prefers_private_openssl(path, parent),
    }
}

fn prefers_private_openssl(path: &std::path::Path, parent: &std::path::Path) -> bool {
    // OpenSSL's opaque objects are not ABI-compatible with BoringSSL's.
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let pairs = [
        ["libcrypto-1.1.so", "libssl-1.1.so"],
        ["libcrypto.so", "libssl.so"],
    ];
    let providers: Vec<_> = pairs
        .into_iter()
        .filter(|pair| pair.iter().all(|name| parent.join(name).is_file()))
        .flatten()
        .collect();
    !providers.is_empty() && needs_private_provider(name, &providers, |library| {
        let file = parent.join(library);
        if !file.is_file() {
            return None;
        }
        pengudroid_elf::needed_libraries(&std::fs::read(file).ok()?).ok()
    })
}

// glibc resolves the whole local group when loading the top-level library.
// A codec, for example, may use OpenSSL through a media library.
fn needs_private_provider(
    name: &str,
    providers: &[&str],
    mut dependencies: impl FnMut(&str) -> Option<Vec<String>>,
) -> bool {
    let mut pending = vec![name.to_owned()];
    let mut seen = std::collections::HashSet::new();
    while let Some(file) = pending.pop() {
        if providers.contains(&file.as_str()) {
            return true;
        }
        if !seen.insert(file.clone()) {
            continue;
        }
        if let Some(needs) = dependencies(&file) {
            for dep in needs {
                if providers.contains(&dep.as_str()) {
                    return true;
                }
                if !dep.contains('/') && dep.ends_with(".so") {
                    pending.push(dep);
                }
            }
        }
    }
    false
}

#[test]
fn private_openssl_follows_local_dependencies_and_stops_at_cycles() {
    let deps = |name: &str| match name {
        "libcodec.so" => Some(vec!["libmedia.so".into()]),
        "libmedia.so" => Some(vec!["libcrypto.so".into()]),
        "libplain.so" => Some(vec!["libplain.so".into(), "../libmedia.so".into()]),
        _ => None,
    };
    let providers = ["libcrypto.so", "libssl.so"];
    assert!(needs_private_provider("libssl.so", &providers, deps));
    assert!(needs_private_provider("libcodec.so", &providers, deps));
    assert!(!needs_private_provider("libplain.so", &providers, deps));
    assert!(!needs_private_provider("libcodec.so", &["libcrypto-1.1.so"], deps));
}

#[test]
fn private_sqlite_lookup_is_limited_to_the_bundled_library() {
    use std::{ffi::OsStr, path::Path};

    let dirs = OsStr::new("/guest/lib/ru.yandex.music:/other/app/lib");
    for (path, expected) in [
        ("/guest/lib/ru.yandex.music/libsqlite3x.so", true),
        ("/guest/lib/ru.yandex.music/libsqlite.so", false),
        ("/guest/lib/libsqlite3x.so", false),
        ("libsqlite3x.so", false),
    ] {
        assert_eq!(prefers_private_app_symbols(Path::new(path), dirs), expected, "{path}");
    }
}

#[test]
fn private_mihoyo_openssl_lookup_is_limited_to_the_bundled_sdk() {
    use std::{ffi::OsStr, path::Path};

    let dirs = OsStr::new("/guest/lib/com.miHoYo.GenshinImpact");
    for (path, expected) in [
        ("/guest/lib/com.miHoYo.GenshinImpact/libMiHoYoMTRSDK.so", true),
        ("/guest/lib/com.miHoYo.GenshinImpact/libyuanshen.so", false),
        ("/guest/lib/libMiHoYoMTRSDK.so", false),
        ("libMiHoYoMTRSDK.so", false),
    ] {
        assert_eq!(prefers_private_app_symbols(Path::new(path), dirs), expected, "{path}");
    }
}

fn resolve_app_library_path(name: String) -> String {
    if name.is_empty() || name.contains('/') {
        return name;
    }
    let Some(dirs) = std::env::var_os("PENGUDROID_NATIVE_LIB_DIRS") else {
        return name;
    };
    for dir in std::env::split_paths(&dirs) {
        let candidate = dir.join(&name);
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    name
}

// Bionic LP32 uses -1/-2 for DEFAULT/NEXT. On LP64 these already
// match glibc. Never translate calls through the host's public interposer.
fn guest_lookup_handle(handle: *mut c_void) -> *mut c_void {
    #[cfg(target_arch = "arm")]
    match handle as isize {
        -1 => return libc::RTLD_DEFAULT,
        -2 => return libc::RTLD_NEXT,
        _ => {}
    }
    handle
}

/// `__loader_dlsym(handle, symbol)` — see `dlsym(3)`.
#[no_mangle]
pub unsafe extern "C" fn __loader_dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void {
    #[cfg(all(feature = "memdl", any(target_arch = "aarch64", target_arch = "arm")))]
    if memdl::is_handle(handle) {
        return memdl::dlsym(handle, symbol);
    }
    let handle = guest_lookup_handle(handle);
    if handle == libc::RTLD_DEFAULT && !symbol.is_null() {
        // Indirect libdl calls must use the same guest ABI as PLT imports.
        match CStr::from_ptr(symbol).to_bytes() {
            b"dlvsym" => return __loader_dlvsym as *const () as *mut c_void,
            b"dlsym" => return __loader_dlsym as *const () as *mut c_void,
            b"dlopen" => return __loader_dlopen as *const () as *mut c_void,
            _ => {}
        }
    }
    libc::dlsym(handle, symbol)
}

/// Resolve the requested version in the guest object or host provider.
#[no_mangle]
pub unsafe extern "C" fn __loader_dlvsym(
    handle: *mut c_void,
    symbol: *const c_char,
    version: *const c_char,
) -> *mut c_void {
    if version.is_null() {
        return __loader_dlsym(handle, symbol);
    }
    #[cfg(all(feature = "memdl", any(target_arch = "aarch64", target_arch = "arm")))]
    if memdl::is_handle(handle) {
        return memdl::dlvsym(handle, symbol, version);
    }
    libc::dlvsym(guest_lookup_handle(handle), symbol, version)
}

#[test]
fn android_special_lookup_handles_follow_the_guest_abi() {
    let (default, next) = if cfg!(target_arch = "arm") { (-1isize, -2isize) } else { (0, -1) };
    assert_eq!(guest_lookup_handle(default as *mut c_void), libc::RTLD_DEFAULT);
    assert_eq!(guest_lookup_handle(next as *mut c_void), libc::RTLD_NEXT);
    let ordinary = std::ptr::dangling_mut::<u8>().cast();
    assert_eq!(guest_lookup_handle(ordinary), ordinary);
}

fn host_dlopen_mode(flags: c_int) -> c_int {
    // Bionic accepts mode 0 (and NOLOAD/NODELETE without a binding mode),
    // while glibc requires LAZY or NOW. Preserve all other flag bits.
    if flags & (libc::RTLD_LAZY | libc::RTLD_NOW) == 0 {
        flags | libc::RTLD_NOW
    } else {
        flags
    }
}

#[test]
fn android_dlopen_defaults_the_binding_mode_only_when_absent() {
    assert_eq!(host_dlopen_mode(0), libc::RTLD_NOW);
    assert_eq!(
        host_dlopen_mode(libc::RTLD_NOLOAD | libc::RTLD_GLOBAL),
        libc::RTLD_NOLOAD | libc::RTLD_GLOBAL | libc::RTLD_NOW
    );
    let explicit = libc::RTLD_LAZY | libc::RTLD_NODELETE;
    assert_eq!(host_dlopen_mode(explicit), explicit);
}

/// glibc does not search the compat directory for an absolute dlopen path.
/// Resolve only the guest ABI's canonical Bionic aliases to our preloaded
/// provider, just as we do for the corresponding DT_NEEDED sonames.
#[cfg(any(test, target_arch = "arm", target_arch = "aarch64"))]
fn bionic_library_alias(path: &[u8], is_64: bool) -> Option<&'static CStr> {
    let name = if is_64 {
        path.strip_prefix(b"/system/lib64/")
            .or_else(|| path.strip_prefix(b"/apex/com.android.runtime/lib64/bionic/"))?
    } else {
        path.strip_prefix(b"/system/lib/")
            .or_else(|| path.strip_prefix(b"/apex/com.android.runtime/lib/bionic/"))?
    };
    matches!(name, b"libc.so" | b"libdl.so" | b"libm.so").then_some(c"libpengudroid_shim.so")
}

#[test]
fn bionic_library_alias_is_abi_specific_and_preserves_unrelated_paths() {
    for (is_64, dir) in [(true, "lib64"), (false, "lib")] {
        for prefix in [format!("/system/{dir}"), format!("/apex/com.android.runtime/{dir}/bionic")] {
            for name in ["libc.so", "libm.so", "libdl.so"] {
                let path = format!("{prefix}/{name}");
                assert_eq!(bionic_library_alias(path.as_bytes(), is_64), Some(c"libpengudroid_shim.so"));
                assert_eq!(bionic_library_alias(path.as_bytes(), !is_64), None);
            }
        }
        for path in ["libc.so", "/data/app/libc.so", "/system/lib64/vendor/libc.so", "/system/lib/libcrypto.so"] {
            assert_eq!(bionic_library_alias(path.as_bytes(), is_64), None);
        }
    }
}

#[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
#[no_mangle]
pub unsafe extern "C" fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void {
    type Real = unsafe extern "C" fn(*const c_char, c_int) -> *mut c_void;
    static NEXT: OnceLock<Option<Real>> = OnceLock::new();
    let Some(real) = *NEXT.get_or_init(|| dlsym_next(b"dlopen\0")) else {
        return std::ptr::null_mut();
    };
    #[cfg(all(feature = "aurora-yandex-taxi-test", target_arch = "aarch64"))]
    let installed = if filename.is_null() {
        None
    } else {
        match aurora_yandex_taxi_test::replacement(CStr::from_ptr(filename).to_bytes()) {
            Some(Ok(path)) => {
                eprintln!("[pengudroid:dlopen] Yandex Go test: using signed package library {}", path.display());
                CString::new(path.into_os_string().into_encoded_bytes()).ok()
            }
            Some(Err(error)) => {
                eprintln!("[pengudroid:dlopen] Yandex Go test: load rejected: {error}");
                return std::ptr::null_mut();
            }
            None => None,
        }
    };
    #[cfg(all(feature = "aurora-yandex-taxi-test", target_arch = "aarch64"))]
    let filename = installed.as_ref().map_or(filename, |path| path.as_ptr());
    let host_flags = host_dlopen_mode(flags);
    if !filename.is_null() {
        if let Some(alias) = bionic_library_alias(
            CStr::from_ptr(filename).to_bytes(),
            cfg!(target_pointer_width = "64"),
        ) {
            return during_dlopen(|| real(alias.as_ptr(), host_flags));
        }
    }
    #[cfg(feature = "memdl")]
    if !filename.is_null() {
        if let Some(handle) = memdl::open_original(CStr::from_ptr(filename), host_flags) {
            return handle;
        }
    }
    let handle = during_dlopen(|| real(filename, host_flags));
    if handle.is_null() && std::env::var_os("PENGUDROID_TRACE_DLOPEN").is_some() {
        let name = if filename.is_null() {
            "<process>".into()
        } else {
            std::ffi::CStr::from_ptr(filename).to_string_lossy()
        };
        // dlerror() is destructive. Tracing must not consume the caller's
        // only diagnostic, including after an RTLD_NOLOAD miss.
        eprintln!("[pengudroid:dlopen] host load failed: {name} flags={flags:#x}");
    }
    #[cfg(all(feature = "memdl", any(target_arch = "aarch64", target_arch = "arm")))]
    if handle.is_null() {
        let loaded = memdl::dlopen_fallback(filename, host_flags);
        if !loaded.is_null() {
            return loaded;
        }
    }
    // ART's CheckLoadedBuild constructor probes libartbase with RTLD_NOLOAD
    // while that same DSO is still initializing. Older glibc returns NULL in
    // this state; retrying without NOLOAD returns its existing link map. Do
    // this only for the ARMv7 release self-check, never for the absent debug DSO.
    #[cfg(target_arch = "arm")]
    if handle.is_null()
        && flags & libc::RTLD_NOLOAD != 0
        && !filename.is_null()
        && std::ffi::CStr::from_ptr(filename).to_bytes() == b"libartbase.so"
    {
        let existing = during_dlopen(|| real(filename, host_flags & !libc::RTLD_NOLOAD));
        if !existing.is_null() {
            return existing;
        }
        // CheckLoadedBuild uses this result only as a boolean and deliberately
        // keeps the handle. Older glibc also rejects the non-NOLOAD retry while
        // the constructor is active, so return the process-global handle rather
        // than attempting to map another DSO recursively.
        return real(std::ptr::null(), libc::RTLD_NOW);
    }
    handle
}

// The baseline libdl symbol version is specific to the host ABI.
#[cfg(target_arch = "aarch64")]
const HOST_DL_VERSION: &CStr = c"GLIBC_2.17";
#[cfg(target_arch = "arm")]
const HOST_DL_VERSION: &CStr = c"GLIBC_2.4";

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
#[no_mangle]
pub unsafe extern "C" fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void {
    #[cfg(feature = "memdl")]
    if memdl::is_handle(handle) {
        return memdl::dlsym(handle, symbol);
    }
    type Real = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
    static NEXT: OnceLock<Option<Real>> = OnceLock::new();
    let real = NEXT.get_or_init(|| {
        // libc::dlsym resolves through our public interposer. dlvsym avoids
        // recursing while initializing the interposer's own next-function slot.
        let pointer = libc::dlvsym(
            RTLD_NEXT,
            b"dlsym\0".as_ptr().cast(),
            HOST_DL_VERSION.as_ptr(),
        );
        (!pointer.is_null()).then(|| std::mem::transmute(pointer))
    });
    real.map_or(std::ptr::null_mut(), |real| real(handle, symbol))
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
#[no_mangle]
pub unsafe extern "C" fn dladdr(addr: *const c_void, info: *mut libc::Dl_info) -> c_int {
    #[cfg(feature = "memdl")]
    if memdl::dladdr(addr, info) != 0 {
        return 1;
    }
    type Real = unsafe extern "C" fn(*const c_void, *mut libc::Dl_info) -> c_int;
    static NEXT: OnceLock<Option<Real>> = OnceLock::new();
    let real = NEXT.get_or_init(|| {
        let pointer = libc::dlvsym(
            RTLD_NEXT,
            b"dladdr\0".as_ptr().cast(),
            HOST_DL_VERSION.as_ptr(),
        );
        (!pointer.is_null()).then(|| std::mem::transmute(pointer))
    });
    real.map_or(0, |real| real(addr, info))
}

thread_local! {
    static NULL_DLCLOSE_ERROR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

unsafe fn guest_dlerror() -> *mut c_char {
    type Real = unsafe extern "C" fn() -> *mut c_char;
    static NEXT: OnceLock<Option<Real>> = OnceLock::new();
    let host_error = (*NEXT.get_or_init(|| dlsym_next(b"dlerror\0")))
        .map_or(std::ptr::null_mut(), |real| real());
    #[cfg(all(feature = "memdl", any(target_arch = "aarch64", target_arch = "arm")))]
    let memory_error = memdl::take_error();
    #[cfg(all(feature = "memdl", any(target_arch = "aarch64", target_arch = "arm")))]
    if !memory_error.is_null() {
        return memory_error;
    }
    let null_close = NULL_DLCLOSE_ERROR.with(|error| error.replace(false));
    if host_error.is_null() && null_close {
        c"dlclose failed: invalid handle".as_ptr().cast_mut()
    } else {
        host_error
    }
}

unsafe fn guest_dlclose(handle: *mut c_void) -> c_int {
    // Bionic reports an invalid handle when a guest tries to close the NULL
    // returned by a failed optional library probe. Aurora's glibc instead
    // dereferences NULL as a link_map in _dl_close.
    if handle.is_null() {
        let _ = guest_dlerror();
        NULL_DLCLOSE_ERROR.with(|error| error.set(true));
        return -1;
    }
    #[cfg(all(feature = "memdl", any(target_arch = "aarch64", target_arch = "arm")))]
    if memdl::is_handle(handle) {
        return memdl::close(handle);
    }
    type Real = unsafe extern "C" fn(*mut c_void) -> c_int;
    static NEXT: OnceLock<Option<Real>> = OnceLock::new();
    (*NEXT.get_or_init(|| dlsym_next(b"dlclose\0"))).map_or(-1, |real| real(handle))
}

// de-bionic also resolves the public libdl imports, not just __loader_*.
#[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
#[no_mangle]
pub unsafe extern "C" fn dlerror() -> *mut c_char {
    guest_dlerror()
}

#[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
#[no_mangle]
pub unsafe extern "C" fn dlclose(handle: *mut c_void) -> c_int {
    guest_dlclose(handle)
}

/// `__loader_dlerror()` — see `dlerror(3)`.
#[no_mangle]
pub unsafe extern "C" fn __loader_dlerror() -> *mut c_char {
    guest_dlerror()
}

/// `__loader_dlclose(handle)` — see `dlclose(3)`.
#[no_mangle]
pub unsafe extern "C" fn __loader_dlclose(handle: *mut c_void) -> c_int {
    guest_dlclose(handle)
}

#[test]
fn android_dlclose_rejects_null_without_closing_a_valid_handle() {
    unsafe {
        let _ = __loader_dlerror();
        assert_eq!(__loader_dlclose(std::ptr::null_mut()), -1);
        assert!(std::thread::spawn(|| __loader_dlerror().is_null())
            .join()
            .unwrap());
        let error = __loader_dlerror();
        assert!(!error.is_null());
        assert_eq!(
            std::ffi::CStr::from_ptr(error),
            c"dlclose failed: invalid handle"
        );
        assert!(__loader_dlerror().is_null());
        let process = libc::dlopen(std::ptr::null(), libc::RTLD_NOW);
        assert!(!process.is_null());
        assert_eq!(__loader_dlclose(process), 0);
        assert!(__loader_dlerror().is_null());
    }
}

/// `__loader_dladdr(addr, info)` — see `dladdr(3)`.
#[no_mangle]
pub unsafe extern "C" fn __loader_dladdr(addr: *const c_void, info: *mut libc::Dl_info) -> c_int {
    #[cfg(all(feature = "memdl", any(target_arch = "aarch64", target_arch = "arm")))]
    if memdl::dladdr(addr, info) != 0 {
        return 1;
    }
    libc::dladdr(addr, info)
}

/// `__loader_dl_iterate_phdr(callback, data)` — see `dl_iterate_phdr(3)`.
#[no_mangle]
pub unsafe extern "C" fn __loader_dl_iterate_phdr(
    callback: Option<
        unsafe extern "C" fn(
            info: *mut libc::dl_phdr_info,
            size: usize,
            data: *mut c_void,
        ) -> c_int,
    >,
    data: *mut c_void,
) -> c_int {
    #[cfg(all(feature = "memdl", any(target_arch = "aarch64", target_arch = "arm")))]
    {
        memdl::dl_iterate_phdr(callback, data)
    }
    #[cfg(not(all(feature = "memdl", any(target_arch = "aarch64", target_arch = "arm"))))]
    {
        libc::dl_iterate_phdr(callback, data)
    }
}

// ---------------------------------------------------------------------------
// Property system (<sys/system_properties.h>)
// ---------------------------------------------------------------------------

/// Process-local property store, keyed by name. Seeded on first use by
/// [`seeded_props`].
static PROPS: LazyLock<Mutex<BTreeMap<String, String>>> =
    LazyLock::new(|| Mutex::new(seeded_props()));

/// The property store's initial contents: [`default_props`] overlaid with the
/// supported sysroot's own `build.prop` version metadata.
///
/// A configured sysroot must prove it is Android 17 / API 37. Neither adopting
/// an older image's SDK nor hiding an unreadable image behind the defaults is
/// safe: the framework and the shim must use the same ABI.
fn seeded_props() -> BTreeMap<String, String> {
    let mut props = default_props();
    let Some(root) = std::env::var_os("PENGUDROID_ROOT") else {
        return props;
    };
    let path = std::path::Path::new(&root).join("system/build.prop");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!("cannot verify Android {ANDROID_RELEASE} / API {ANDROID_API_LEVEL} sysroot identity at {}: {error}", path.display())
    });
    overlay_version_properties(&mut props, &text)
        .unwrap_or_else(|error| panic!("invalid sysroot identity at {}: {error}", path.display()));
    props
}

/// Validate the image before changing any properties; defaults must not mask
/// missing or incompatible SDK/release declarations. Preserve image version
/// metadata, including the full SDK, but never its hardware/device identity.
fn overlay_version_properties(
    props: &mut BTreeMap<String, String>,
    text: &str,
) -> Result<(), String> {
    let mut image = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            if key.starts_with("ro.build.version.") {
                image.insert(key, value.trim());
            }
        }
    }

    let sdk = ANDROID_API_LEVEL.to_string();
    for (key, expected) in [
        ("ro.build.version.sdk", sdk.as_str()),
        ("ro.build.version.release", ANDROID_RELEASE),
    ] {
        let actual = image.get(key).copied();
        if actual != Some(expected) {
            return Err(format!(
                "Android {ANDROID_RELEASE} / API {ANDROID_API_LEVEL} {HOST_RUNTIME_ARCH} only: {key} must be {expected:?}, got {actual:?}"
            ));
        }
    }
    if let Some(value) = image.get("ro.build.version.sdk_full") {
        let valid = value.split_once('.').is_some_and(|(major, minor)| {
            major == sdk && !minor.is_empty() && minor.bytes().all(|b| b.is_ascii_digit())
        });
        if !valid {
            return Err(format!(
                "ro.build.version.sdk_full must be {sdk}.<minor>, got {value:?}"
            ));
        }
    }

    props.extend(
        image
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.to_string())),
    );
    Ok(())
}

/// Mutation counter for the property store, mirroring Bionic's per-area serial.
///
/// Bionic bumps a 32-bit serial every time the property area changes so that
/// waiters can detect updates. We model the whole store as a single area; the
/// counter starts at `1` (as Android's does) and wraps naturally on overflow.
static SERIAL: AtomicU32 = AtomicU32::new(1);

/// The built-in property defaults plus validated `PENGUDROID_PROP_*` overrides.
///
/// Environment variables named `PENGUDROID_PROP_<name>` seed a property named
/// `<name>` (verbatim). Dotted names work through `env` or process APIs, though
/// not ordinary shell assignment syntax. Platform version/ABI changes panic
/// rather than silently accepting or ignoring an incompatible configuration.
pub fn default_props() -> BTreeMap<String, String> {
    default_props_with_overrides(std::env::vars())
}

fn default_props_with_overrides(
    overrides: impl IntoIterator<Item = (String, String)>,
) -> BTreeMap<String, String> {
    let mut props = BTreeMap::new();
    let sdk = ANDROID_API_LEVEL.to_string();
    let sdk_full = format!("{ANDROID_API_LEVEL}.0");
    let fingerprint = format!(
        "google/pixel11/pixel11:{ANDROID_RELEASE}/CP2A.260605.012/eng.pengudroid:user/release-keys"
    );
    let seed: &[(&str, &str)] = &[
        ("ro.build.version.sdk", &sdk),
        ("ro.build.version.sdk_full", &sdk_full),
        ("ro.build.version.release", ANDROID_RELEASE),
        ("ro.build.version.release_or_codename", ANDROID_RELEASE),
        (
            "ro.build.version.release_or_preview_display",
            ANDROID_RELEASE,
        ),
        ("ro.build.version.codename", "REL"),
        // `Build.VERSION.ACTIVE_CODENAMES` indexes `ALL_CODENAMES[0]` and
        // `getStringList` returns a *zero-length* array when the property is
        // empty, so a missing `all_codenames` aborts `Build$VERSION.<clinit>`
        // with ArrayIndexOutOfBoundsException and takes the whole framework
        // down with it.
        ("ro.build.version.all_codenames", "REL"),
        ("ro.build.version.known_codenames", "REL"),
        ("ro.build.version.incremental", "eng.pengudroid"),
        ("ro.build.version.preview_sdk", "0"),
        ("ro.build.version.preview_sdk_fingerprint", "REL"),
        ("ro.build.version.security_patch", "2026-01-01"),
        ("ro.build.version.base_os", ""),
        ("ro.build.version.min_supported_target_sdk", "23"),
        ("ro.product.model", "PenguDroid"),
        ("ro.product.manufacturer", "PenguDroid"),
        ("ro.debuggable", "1"),
        ("ro.secure", "0"),
        ("ro.kernel.qemu", "0"),
        ("ro.boot.qemu", "0"),
        ("ro.hardware", "pengudroid"),
        ("ro.build.characteristics", "default"),
        // `Build.<clinit>` reads these. An empty ABI list makes it index an
        // empty array and the whole framework fails to initialise, so they have
        // Advertise only the ABI that native host code can actually load.
        // On x86_64 the optional ARM translator adds its own guest properties.
        ("ro.product.cpu.abilist", HOST_CPU_ABI),
        ("ro.product.cpu.abilist64", HOST_CPU_ABI64),
        ("ro.product.cpu.abilist32", HOST_CPU_ABI32),
        ("ro.product.cpu.abi", HOST_CPU_ABI),
        ("ro.product.cpu.abi2", ""),
        ("ro.product.name", "pengudroid"),
        ("ro.product.device", "pengudroid"),
        ("ro.product.brand", "PenguDroid"),
        ("ro.product.board", "pengudroid"),
        ("ro.product.first_api_level", "37"),
        ("ro.build.id", "CP2A.260605.012"),
        ("ro.build.display.id", "CP2A.260605.012"),
        ("ro.build.type", "user"),
        ("ro.build.tags", "release-keys"),
        ("ro.build.user", "pengudroid"),
        ("ro.build.host", "pengudroid"),
        ("ro.build.date.utc", "0"),
        ("ro.build.fingerprint", &fingerprint),
        ("ro.system.build.fingerprint", &fingerprint),
        ("ro.bootloader", "unknown"),
        ("ro.boot.hardware.sku", "unknown"),
        ("ro.boot.product.hardware.sku", "unknown"),
        ("ro.hw_timeout_multiplier", "1"),
        ("ro.treble.enabled", "false"),
        // The compatibility profile reports a Pixel 11 product identity, but the
        // SoC string stays truthful: this process runs x86_64 host code, and
        // claiming a Tensor part would invite apps to load unavailable ARM64 code.
        ("ro.soc.manufacturer", "pengudroid"),
        ("ro.soc.model", "pengudroid"),
        ("ro.sf.lcd_density", "420"),
        // `libhidlbase` waits for `hwservicemanager.ready` before it will hand
        // out any HIDL service. The manager is emulated in-process (the broker
        // answers handle 0), so it is always ready.
        // API 37 libbinder waits for this before using the hosted context
        // manager. Its in-process dispatcher is available from shim startup.
        ("servicemanager.ready", "true"),
        ("init.svc.servicemanager", "running"),
        ("hwservicemanager.ready", "true"),
        ("init.svc.hwservicemanager", "running"),
    ];
    for (k, v) in seed {
        props.insert(k.to_string(), v.to_string());
    }
    // Pixel 11 compatibility metadata. It changes app-visible product strings
    // and release-like debug/root flags, but no runtime ABI or host privilege.
    for (key, value) in pengudroid_device::DEFAULT_PROFILE {
        props.insert((*key).to_string(), (*value).to_string());
    }
    // Hybris shares its Android graphics stack with the guest RenderThread.
    // HWUI's disk shader cache used to crash in that configuration while
    // hashing the driver identity (`glGetString(GL_VERSION)`); the framework's
    // emulator path disables only this optional disk cache, not GL rendering
    // or application behaviour.
    let hybris_egl = if cfg!(target_arch = "arm") {
        "/usr/libexec/droid-hybris/system/lib/libEGL.so"
    } else {
        "/usr/libexec/droid-hybris/system/lib64/libEGL.so"
    };
    // AArch64 Dialog-S (release 469): the cache is created and read back
    // without a fault, so it stays enabled there; `PENGUDROID_SHADER_CACHE=0`
    // restores the emulator path for a device where the driver identity
    // still does not hash.
    let disable_shader_cache = match std::env::var("PENGUDROID_SHADER_CACHE").as_deref() {
        Ok("1") => false,
        Ok(_) => true,
        Err(_) => cfg!(target_arch = "arm"),
    };
    if cfg!(any(target_arch = "aarch64", target_arch = "arm"))
        && disable_shader_cache
        && std::path::Path::new("/usr/lib/libhybris-common.so.1").is_file()
        && std::path::Path::new(hybris_egl).is_file()
    {
        props.insert("ro.boot.qemu".to_string(), "1".to_string());
        props.insert("ro.kernel.qemu".to_string(), "1".to_string());
    }
    for (key, value) in overrides {
        if let Some(rest) = key.strip_prefix("PENGUDROID_PROP_") {
            if !rest.is_empty() {
                apply_property_override(&mut props, rest, &value)
                    .unwrap_or_else(|error| panic!("invalid environment override {key}: {error}"));
            }
        }
    }
    props
}

fn apply_property_override(
    props: &mut BTreeMap<String, String>,
    name: &str,
    value: &str,
) -> Result<(), String> {
    validate_platform_property_override(name, value, props.get(name).map(String::as_str))?;
    props.insert(name.to_string(), value.to_string());
    Ok(())
}

/// Lock the property store, recovering from a poisoned mutex (a panic in
/// another thread must not wedge the shim).
fn props_lock() -> std::sync::MutexGuard<'static, BTreeMap<String, String>> {
    PROPS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Safe accessor: look up a property, returning `None` if unset.
static APPCOMPAT_PROPERTIES: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn appcompat_properties_enabled() -> bool {
    APPCOMPAT_PROPERTIES.load(Ordering::Acquire)
        || std::env::var_os("BIONIC_APPCOMPAT_OVERRIDE").is_some()
}

pub fn get_prop(name: &str) -> Option<String> {
    let props = props_lock();
    if appcompat_properties_enabled() && !name.starts_with("ro.appcompat_override.") {
        if let Some(value) = props.get(&format!("ro.appcompat_override.{name}")) {
            return Some(value.clone());
        }
    }
    props.get(name).cloned()
}

/// Safe mutator: insert or update a non-platform property, or reassert an
/// identical platform value. Other platform writes panic without mutation.
///
/// Unlike Android, non-platform `ro.*` writes are allowed after boot. Each
/// accepted write bumps [`prop_serial`]; rejected writes leave it unchanged.
pub fn set_prop(name: &str, value: &str) {
    try_set_prop(name, value).unwrap_or_else(|error| panic!("{error}"));
}

fn try_set_prop(name: &str, value: &str) -> Result<(), String> {
    apply_property_override(&mut props_lock(), name, value)?;
    SERIAL.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

fn set_prop_from_c(name: &str, value: &str) -> c_int {
    match try_set_prop(name, value) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("[pengudroid:props] {error}");
            unsafe {
                *libc::__errno_location() = libc::EPERM;
            }
            -1
        }
    }
}

/// The property store's current mutation serial (see [`SERIAL`]).
///
/// Bionic callers use this together with `__system_property_wait` to block
/// until a property changes; the value strictly increases across [`set_prop`]
/// calls (modulo `u32` wraparound).
pub fn prop_serial() -> u32 {
    SERIAL.load(Ordering::SeqCst)
}

/// `__system_property_get(name, value)`.
///
/// Copies at most `PROP_VALUE_MAX - 1` bytes plus a NUL terminator into `value`
/// and returns the number of bytes copied. Unknown properties yield an empty
/// string and `0`.
#[no_mangle]
pub unsafe extern "C" fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int {
    if name.is_null() {
        return 0;
    }
    let name = cstr_lossy(name);
    let val = get_prop(&name).unwrap_or_default();
    if std::env::var_os("PENGUDROID_TRACE_PROPS").is_some() {
        eprintln!("[props] get({name}) -> {val:?}\n");
    }
    if value.is_null() {
        return 0;
    }

    let bytes = val.as_bytes();
    let n = bytes.len().min(PROP_VALUE_MAX - 1);
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), value as *mut u8, n);
    *value.add(n) = 0;
    n as c_int
}

/// `__system_property_set(name, value)`.
///
/// Returns `0` on an accepted write or `-1` for a null `name`. Attempts to
/// change platform identity return `-1` with `errno = EPERM` and a diagnostic.
#[no_mangle]
pub unsafe extern "C" fn __system_property_set(name: *const c_char, value: *const c_char) -> c_int {
    if name.is_null() {
        return -1;
    }
    let name = cstr_lossy(name);
    let value = cstr_lossy(value);
    set_prop_from_c(&name, &value)
}

/// A fake `prop_info` for the modern property API.
///
/// bionic's `__system_property_find` returns an opaque pointer that is only ever
/// handed back to `__system_property_read_callback`/`__system_property_read`, so
/// the shim can define its own layout. Java's `SystemProperties.get` uses this
/// path (not the legacy `__system_property_get`), and an earlier stub that always
/// returned `NULL` made every Java-side property read come back empty - which
/// broke `Build.<clinit>` (`"".split(",")` is a zero-length array in Java).
#[repr(C)]
struct FakeProp {
    magic: u64,
    serial: u32,
    _pad: u32,
    name: std::ffi::CString,
    value: std::ffi::CString,
}

const FAKE_PROP_MAGIC: u64 = 0x5045_4e47_5550_5221; // "PENGUPR!"

/// Fake property records, one per name, so repeated `find` calls return the same
/// pointer (callers may compare them).
static FAKE_PROPS: LazyLock<Mutex<BTreeMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn fake_prop_for(name: &str) -> *const c_void {
    let mut map = FAKE_PROPS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ptr) = map.get(name) {
        return *ptr as *const c_void;
    }
    let value = match props_lock().get(name) {
        Some(v) => v.clone(),
        None => return std::ptr::null(),
    };
    let Ok(cname) = std::ffi::CString::new(name) else {
        return std::ptr::null();
    };
    let Ok(cvalue) = std::ffi::CString::new(value) else {
        return std::ptr::null();
    };
    let node = Box::new(FakeProp {
        magic: FAKE_PROP_MAGIC,
        serial: SERIAL.load(Ordering::Relaxed),
        _pad: 0,
        name: cname,
        value: cvalue,
    });
    let raw = Box::into_raw(node);
    map.insert(name.to_string(), raw as usize);
    raw as *const c_void
}

unsafe fn as_fake_prop<'a>(pi: *const c_void) -> Option<&'a FakeProp> {
    if pi.is_null() {
        return None;
    }
    let p = &*(pi as *const FakeProp);
    (p.magic == FAKE_PROP_MAGIC).then_some(p)
}

/// `__system_property_find(name)` — a stable record for a known property.
#[no_mangle]
pub unsafe extern "C" fn __system_property_find(name: *const c_char) -> *const c_void {
    if name.is_null() {
        return std::ptr::null();
    }
    let name = CStr::from_ptr(name).to_string_lossy();
    let override_name = format!("ro.appcompat_override.{name}");
    let effective = if appcompat_properties_enabled() && props_lock().contains_key(&override_name) {
        override_name.as_str()
    } else {
        name.as_ref()
    };
    let found = fake_prop_for(effective);
    if std::env::var_os("PENGUDROID_TRACE_PROPS").is_some() {
        eprintln!(
            "[props] find({name}) -> {}\n",
            if found.is_null() {
                "NULL".to_string()
            } else {
                format!("{found:p}")
            }
        );
    }
    found
}

/// `__system_property_read_callback(pi, cb, cookie)`.
#[no_mangle]
pub unsafe extern "C" fn __system_property_read_callback(
    pi: *const c_void,
    cb: Option<extern "C" fn(*mut c_void, *const c_char, *const c_char, u32)>,
    cookie: *mut c_void,
) {
    let (Some(prop), Some(cb)) = (as_fake_prop(pi), cb) else {
        return;
    };
    cb(cookie, prop.name.as_ptr(), prop.value.as_ptr(), prop.serial);
}

// ---------------------------------------------------------------------------
// Legacy property API (<cutils/properties.h>)
// ---------------------------------------------------------------------------

/// Shared implementation of `property_get`: copy `val` into `value` (at most
/// `PROP_VALUE_MAX - 1` bytes plus a NUL) and return the payload length.
///
/// A null `value` skips the copy but still reports the length.
unsafe fn copy_prop_value(val: &str, value: *mut c_char) -> c_int {
    let bytes = val.as_bytes();
    let n = bytes.len().min(PROP_VALUE_MAX - 1);
    if !value.is_null() {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), value as *mut u8, n);
        *value.add(n) = 0;
    }
    n as c_int
}

/// `property_get(name, value, default_value)` (libcutils).
///
/// Looks `name` up in the store. On a hit the stored value is copied into
/// `value`; on a miss the caller-supplied `default_value` is used instead (or
/// the empty string when `default_value` is null). Returns the number of payload
/// bytes copied. A null `name` returns `0` without touching `value`.
#[no_mangle]
pub unsafe extern "C" fn property_get(
    name: *const c_char,
    value: *mut c_char,
    default_value: *const c_char,
) -> c_int {
    if name.is_null() {
        return 0;
    }
    let name = cstr_lossy(name);
    let val = match get_prop(&name) {
        Some(v) => v,
        None => cstr_lossy(default_value),
    };
    copy_prop_value(&val, value)
}

/// `property_set(name, value)` (libcutils).
///
/// Returns `0` on an accepted write or `-1` for a null `name` or `value`.
/// Platform identity changes return `-1` with `errno = EPERM` and a diagnostic.
#[no_mangle]
pub unsafe extern "C" fn property_set(name: *const c_char, value: *const c_char) -> c_int {
    if name.is_null() || value.is_null() {
        return -1;
    }
    let name = cstr_lossy(name);
    let value = cstr_lossy(value);
    set_prop_from_c(&name, &value)
}

/// `__system_property_serial(pi)` — the store's mutation serial.
///
/// The shim has no real `prop_info` objects, so `pi` is ignored and the single
/// global serial (see [`prop_serial`]) is returned.
#[no_mangle]
pub unsafe extern "C" fn __system_property_serial(_pi: *const c_void) -> u32 {
    prop_serial()
}

/// `__system_property_area_serial()` — a pointer to the property area's serial.
///
/// Bionic hands callers a `uint32_t*` they can poll for changes; the shim's
/// single serial (see [`SERIAL`]) is returned directly.
#[no_mangle]
pub unsafe extern "C" fn __system_property_area_serial() -> *mut u32 {
    SERIAL.as_ptr()
}

/// `__system_properties_init()` — Bionic's one-time property-area setup.
///
/// The shim's store is a plain in-process map that needs no initialisation, so
/// this reports success.
#[no_mangle]
pub unsafe extern "C" fn __system_properties_init() -> c_int {
    0
}

/// API 35+ zygote hook. The hosted store has no SELinux property-area mappings
/// to remap; enable its app-compat view and propagate that view to descendants.
#[no_mangle]
pub unsafe extern "C" fn __system_properties_zygote_reload() -> c_int {
    if libc::syscall(libc::SYS_gettid) != libc::getpid() as libc::c_long {
        *libc::__errno_location() = libc::EINVAL;
        return -1;
    }
    if libc::setenv(c"BIONIC_APPCOMPAT_OVERRIDE".as_ptr(), c"1".as_ptr(), 1) != 0 {
        return -1;
    }
    APPCOMPAT_PROPERTIES.store(true, Ordering::Release);
    0
}

/// `__system_property_wait(pi, old_serial, new_serial, timeout)`.
///
/// We cannot block on a real property area, so this reports the current serial
/// (if `new_serial` is non-null) and returns `0` immediately rather than waiting.
#[no_mangle]
pub unsafe extern "C" fn __system_property_wait(
    _pi: *const c_void,
    _old_serial: u32,
    new_serial: *mut u32,
    _timeout: *const c_void,
) -> c_int {
    if !new_serial.is_null() {
        *new_serial = prop_serial();
    }
    0
}

/// `__system_property_read(pi, name, value)`.
///
/// Copies the record's name and value into the caller's buffers, which are
/// `PROP_NAME_MAX`/`PROP_VALUE_MAX` bytes.
#[no_mangle]
pub unsafe extern "C" fn __system_property_read(
    pi: *const c_void,
    name: *mut c_char,
    value: *mut c_char,
) -> c_int {
    let Some(prop) = as_fake_prop(pi) else {
        return -1;
    };
    if !name.is_null() {
        let n = prop.name.as_bytes_with_nul();
        std::ptr::copy_nonoverlapping(
            n.as_ptr() as *const c_char,
            name,
            n.len().min(PROP_NAME_MAX),
        );
    }
    if !value.is_null() {
        let v = prop.value.as_bytes_with_nul();
        std::ptr::copy_nonoverlapping(
            v.as_ptr() as *const c_char,
            value,
            v.len().min(PROP_VALUE_MAX),
        );
    }
    prop.value.as_bytes().len() as c_int
}

/// `__system_property_foreach(callback, cookie)` — no-op.
///
/// There is no shared property area to enumerate, and invoking `callback` with
/// fabricated entries would mislead guests, so the callback is never called.
#[no_mangle]
pub unsafe extern "C" fn __system_property_foreach(
    _callback: Option<extern "C" fn(*const c_void, *mut c_void)>,
    _cookie: *mut c_void,
) {
}

// ---------------------------------------------------------------------------
// <string.h> fortify helpers (_FORTIFY_SOURCE)
// ---------------------------------------------------------------------------
//
// Bionic's `_FORTIFY_SOURCE` wrappers are ordinary exported symbols that
// Android-built objects import at load time, but glibc does *not* provide
// `__strlen_chk`, `__strchr_chk`, `__strrchr_chk`, or `__memchr_chk` (unlike
// glibc's own `__memcpy_chk`/`__sprintf_chk`). Real APK libraries therefore
// fail to load with `undefined symbol: __strlen_chk` unless the shim defines
// them. On a bounds violation we call [`libc::abort`], mirroring Bionic's
// `__chk_fail`, which aborts too.

/// `__strlen_chk(s, slen)` — bounded `strlen`.
///
/// Scans `s` up to and including index `slen` for a NUL and returns its index
/// (the length); `slen` is thus the largest length that is still in bounds
/// (the buffer holds at least `slen + 1` bytes, the last of which may be the
/// NUL). A `NULL` `s`, or the absence of a NUL in that range, is a buffer
/// overflow and aborts.
#[no_mangle]
pub unsafe extern "C" fn __strlen_chk(s: *const c_char, slen: usize) -> usize {
    // Bionic: `ret = strlen(s); if (ret >= s_len) fatal; return ret;`
    if s.is_null() {
        libc::abort();
    }
    let ret = libc::strlen(s);
    if ret >= slen {
        libc::abort();
    }
    ret
}

/// `__strchr_chk(s, c, slen)` — bounded `strchr`.
///
/// `c == 0` yields the address of the terminating NUL. A NUL must be found
/// within `slen` bytes or this aborts; if `c` is found before that NUL its
/// address is returned, otherwise `NULL`.
#[no_mangle]
pub unsafe extern "C" fn __strchr_chk(s: *const c_char, c: c_int, slen: usize) -> *mut c_char {
    // Bionic walks at most `s_len` bytes and fails on the byte *after* the
    // last one it may read, so a NUL at exactly `s_len - 1` is still fine.
    if s.is_null() {
        libc::abort();
    }
    let bytes = s as *const u8;
    let needle = c as u8;
    let mut i = 0usize;
    loop {
        if i == slen {
            libc::abort();
        }
        let b = *bytes.add(i);
        // Ordering matters: when `c == 0` this returns the NUL's address.
        if b == needle {
            return bytes.add(i) as *mut c_char;
        }
        if b == 0 {
            return std::ptr::null_mut();
        }
        i += 1;
    }
}

/// `__strrchr_chk(s, c, slen)` — bounded `strrchr`.
///
/// Like [`__strchr_chk`] but returns the *last* occurrence of `c`. A NUL must
/// still be found within `slen` bytes or this aborts.
#[no_mangle]
pub unsafe extern "C" fn __strrchr_chk(s: *const c_char, c: c_int, slen: usize) -> *mut c_char {
    if s.is_null() {
        libc::abort();
    }
    let bytes = s as *const u8;
    let needle = c as u8;
    let mut found: *mut c_char = std::ptr::null_mut();
    let mut i = 0usize;
    loop {
        if i == slen {
            libc::abort();
        }
        let b = *bytes.add(i);
        if b == needle {
            found = bytes.add(i) as *mut c_char;
        }
        if b == 0 {
            return found;
        }
        i += 1;
    }
}

/// `__memchr_chk(s, c, n, slen)` — bounded `memchr`.
///
/// Rejects a bound wider than the object (`n > slen`) by aborting; otherwise
/// delegates to glibc's `memchr`.
#[no_mangle]
pub unsafe extern "C" fn __memchr_chk(
    s: *const c_void,
    c: c_int,
    n: usize,
    slen: usize,
) -> *mut c_void {
    if n > slen {
        libc::abort();
    }
    libc::memchr(s, c, n)
}

/// Bionic's bounded `strncpy`. Aborts when the requested length exceeds the
/// destination capacity.
#[no_mangle]
pub unsafe extern "C" fn __strncpy_chk(
    dst: *mut c_char,
    src: *const c_char,
    n: usize,
    dst_len: usize,
) -> *mut c_char {
    if n > dst_len {
        libc::abort();
    }
    libc::strncpy(dst, src, n)
}

/// Bionic's `strncpy` that knows both buffer sizes.
#[no_mangle]
pub unsafe extern "C" fn __strncpy_chk2(
    dst: *mut c_char,
    src: *const c_char,
    n: usize,
    dst_len: usize,
    src_len: usize,
) -> *mut c_char {
    // Bionic does *not* reject `n > src_len`: `strncpy` stops at the source's
    // NUL, so copying a 1-byte string into a 4 KiB buffer is legal. It only
    // fails when the copy would actually read past the end of `src`, which is
    // why the check has to happen inside the loop. Rejecting `n > src_len`
    // outright (glibc's rule) aborts libroblox, which does exactly that.
    if n > dst_len {
        libc::abort();
    }
    if n != 0 {
        let mut i = 0usize;
        loop {
            if i >= src_len {
                libc::abort();
            }
            let c = *src.add(i);
            *dst.add(i) = c;
            i += 1;
            if c == 0 {
                while i < n {
                    *dst.add(i) = 0;
                    i += 1;
                }
                break;
            }
            if i == n {
                break;
            }
        }
    }
    dst
}

/// `stpncpy` is not exposed by the `libc` crate; implement it directly.
unsafe fn stpncpy_impl(dst: *mut c_char, src: *const c_char, n: usize) -> *mut c_char {
    let mut i = 0usize;
    while i < n {
        let ch = *src.add(i);
        *dst.add(i) = ch;
        if ch == 0 {
            for j in (i + 1)..n {
                *dst.add(j) = 0;
            }
            return dst.add(i);
        }
        i += 1;
    }
    dst.add(n)
}

/// `strlcpy` is not exposed by the `libc` crate; implement it directly.
///
/// Copies at most `siz - 1` bytes and always NUL-terminates (when `siz > 0`),
/// returning the length of `src` so truncation is detectable.
unsafe fn strlcpy_impl(dst: *mut c_char, src: *const c_char, siz: usize) -> usize {
    let src_len = libc::strlen(src);
    if siz != 0 {
        let n = src_len.min(siz - 1);
        std::ptr::copy_nonoverlapping(src, dst, n);
        *dst.add(n) = 0;
    }
    src_len
}

/// `strlcat` is not exposed by the `libc` crate; implement it directly.
///
/// Appends `src` to the NUL-terminated `dst`, writing at most `siz` bytes total,
/// and returns the length it tried to create (`strlen(dst) + strlen(src)`).
unsafe fn strlcat_impl(dst: *mut c_char, src: *const c_char, siz: usize) -> usize {
    let dst_len = libc::strlen(dst);
    let src_len = libc::strlen(src);
    if dst_len >= siz {
        return siz + src_len;
    }
    let n = src_len.min(siz - dst_len - 1);
    std::ptr::copy_nonoverlapping(src, dst.add(dst_len), n);
    *dst.add(dst_len + n) = 0;
    dst_len + src_len
}

#[cfg(any(target_arch = "arm", target_arch = "aarch64", test))]
unsafe fn is_art_jit_cache(name: *const c_char, setting: Option<&str>) -> bool {
    !name.is_null() && CStr::from_ptr(name) == c"jit-cache" && env_flag(setting)
}

// ART can select its anonymous single-view cache if memfd creation fails,
// but not if the executable view fails later. Check only the fresh JIT fd.
// Linux rounds the length up to a page. Never touch the mapping: ART hasn't
// sized the file yet. No fixed address, writable mapping or code execution.
#[cfg(any(target_arch = "aarch64", test))]
unsafe fn probe_jit_cache_rx(fd: RawFd) -> Result<(), c_int> {
    let view = libc::mmap(
        std::ptr::null_mut(),
        1,
        libc::PROT_READ | libc::PROT_EXEC,
        libc::MAP_SHARED,
        fd,
        0,
    );
    if view == libc::MAP_FAILED {
        return Err(*libc::__errno_location());
    }
    libc::munmap(view, 1);
    Ok(())
}

#[cfg(any(target_arch = "aarch64", test))]
unsafe fn checked_jit_cache_fd(fd: RawFd, probe: Result<(), c_int>) -> RawFd {
    if let Err(error @ (libc::EACCES | libc::EPERM)) = probe {
        libc::close(fd);
        eprintln!("art: shared JIT cache RX denied (errno {error}); requesting ART single-view fallback");
        *libc::__errno_location() = error;
        return -1;
    }
    fd
}

#[cfg(target_arch = "arm")]
#[no_mangle]
pub unsafe extern "C" fn memfd_create(name: *const c_char, flags: libc::c_uint) -> c_int {
    type Real = unsafe extern "C" fn(*const c_char, libc::c_uint) -> c_int;
    static NEXT: OnceLock<Option<Real>> = OnceLock::new();
    if is_art_jit_cache(name, std::env::var("PENGUDROID_ART_JIT").ok().as_deref()) {
        // This kernel/sandbox denies PROT_EXEC on a shared memfd. ART has a
        // documented anonymous single-view fallback for kernels without
        // memfd_create; select it only when the launcher enables JIT.
        *libc::__errno_location() = libc::ENOSYS;
        return -1;
    }
    let Some(real) = *NEXT.get_or_init(|| dlsym_next(b"memfd_create\0")) else {
        *libc::__errno_location() = libc::ENOSYS;
        return -1;
    };
    real(name, flags)
}

// AArch64 libart calls this C++ entry point directly. Leave libc's
// memfd_create alone there, including calls made by the host graphics stack.
#[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
#[export_name = "_ZN3art12memfd_createEPKcj"]
pub unsafe extern "C" fn art_memfd_create(name: *const c_char, flags: libc::c_uint) -> c_int {
    type Real = unsafe extern "C" fn(*const c_char, libc::c_uint) -> c_int;
    let jit = is_art_jit_cache(name, std::env::var("PENGUDROID_ART_JIT").ok().as_deref());
    #[cfg(target_arch = "arm")]
    if jit {
        *libc::__errno_location() = libc::ENOSYS;
        return -1;
    }
    static NEXT: OnceLock<Option<Real>> = OnceLock::new();
    let Some(real) = *NEXT.get_or_init(|| {
        let handle = libc::dlopen(c"libartbase.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD);
        if handle.is_null() {
            return None;
        }
        let symbol = libc::dlsym(handle, c"_ZN3art12memfd_createEPKcj".as_ptr());
        (!symbol.is_null()).then(|| std::mem::transmute::<*mut c_void, Real>(symbol))
    }) else {
        *libc::__errno_location() = libc::ENOSYS;
        return -1;
    };
    let fd = real(name, flags);
    #[cfg(target_arch = "aarch64")]
    if jit && fd >= 0 {
        return checked_jit_cache_fd(fd, probe_jit_cache_rx(fd));
    }
    fd
}

#[cfg(target_arch = "arm")]
#[no_mangle]
pub unsafe extern "C" fn __mmap2(
    addr: *mut c_void,
    len: usize,
    prot: c_int,
    flags: c_int,
    fd: c_int,
    page_offset: libc::c_ulong,
) -> *mut c_void {
    // Bionic's private ARM syscall stub takes an offset in 4096-byte pages.
    libc::syscall(192, addr, len, prot, flags, fd, page_offset) as *mut c_void
}

#[cfg(target_arch = "arm")]
#[no_mangle]
pub unsafe extern "C" fn cacheflush(
    start: libc::c_ulong,
    end: libc::c_ulong,
    flags: c_int,
) -> c_int {
    // ARM's private __ARM_NR_cacheflush (__ARM_NR_BASE + 2). Bionic uses
    // this after linking/JIT writes; glibc does not export a cacheflush symbol.
    libc::syscall(0x000f_0002, start, end, flags) as c_int
}

#[no_mangle]
pub unsafe extern "C" fn strlcpy(dst: *mut c_char, src: *const c_char, siz: usize) -> usize {
    strlcpy_impl(dst, src, siz)
}

#[no_mangle]
pub unsafe extern "C" fn strlcat(dst: *mut c_char, src: *const c_char, siz: usize) -> usize {
    strlcat_impl(dst, src, siz)
}

#[no_mangle]
pub unsafe extern "C" fn __stpncpy_chk(
    dst: *mut c_char,
    src: *const c_char,
    n: usize,
    dst_len: usize,
) -> *mut c_char {
    if n > dst_len {
        libc::abort();
    }
    stpncpy_impl(dst, src, n)
}

#[no_mangle]
pub unsafe extern "C" fn __stpncpy_chk2(
    dst: *mut c_char,
    src: *const c_char,
    n: usize,
    dst_len: usize,
    src_len: usize,
) -> *mut c_char {
    // Same read-past-the-end rule as `__strncpy_chk2`; Bionic returns `dst`
    // here rather than `stpncpy`'s end pointer.
    if n > dst_len {
        libc::abort();
    }
    if n != 0 {
        let mut i = 0usize;
        loop {
            if i >= src_len {
                libc::abort();
            }
            let c = *src.add(i);
            *dst.add(i) = c;
            i += 1;
            if c == 0 {
                while i < n {
                    *dst.add(i) = 0;
                    i += 1;
                }
                break;
            }
            if i == n {
                break;
            }
        }
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn __strncat_chk(
    dst: *mut c_char,
    src: *const c_char,
    n: usize,
    dst_len: usize,
) -> *mut c_char {
    // Bionic copies at most `n` bytes and stops at the source's NUL; it only
    // fails when the destination actually runs out of room.
    if n == 0 {
        return dst;
    }
    let cur = __strlen_chk(dst, dst_len);
    let mut d = dst.add(cur);
    let mut room = dst_len - cur;
    let mut s = src;
    let mut left = n;
    while *s != 0 {
        *d = *s;
        d = d.add(1);
        s = s.add(1);
        left -= 1;
        room -= 1;
        if room == 0 {
            libc::abort();
        }
        if left == 0 {
            break;
        }
    }
    *d = 0;
    dst
}

#[no_mangle]
pub unsafe extern "C" fn __strcat_chk(
    dst: *mut c_char,
    src: *const c_char,
    dst_len: usize,
) -> *mut c_char {
    let cur = libc::strlen(dst);
    let add = libc::strlen(src);
    if cur.saturating_add(add) >= dst_len {
        libc::abort();
    }
    libc::strcat(dst, src)
}

/// Reverse `memchr`, bounded.
#[no_mangle]
pub unsafe extern "C" fn __memrchr_chk(
    s: *const c_void,
    c: c_int,
    n: usize,
    slen: usize,
) -> *mut c_void {
    if n > slen {
        libc::abort();
    }
    let bytes = s as *const u8;
    let target = c as u8;
    let mut i = n;
    while i > 0 {
        i -= 1;
        if *bytes.add(i) == target {
            return bytes.add(i) as *mut c_void;
        }
    }
    std::ptr::null_mut()
}

/// Bionic's bounded `FD_SET`/`FD_CLR`/`FD_ISSET` variants.
#[no_mangle]
pub unsafe extern "C" fn __FD_SET_chk(fd: c_int, set: *mut libc::fd_set, set_size: usize) -> c_int {
    if fd < 0 || (fd as usize) >= set_size.saturating_mul(8) {
        libc::abort();
    }
    libc::FD_SET(fd, set);
    0
}

#[no_mangle]
pub unsafe extern "C" fn __FD_CLR_chk(fd: c_int, set: *mut libc::fd_set, set_size: usize) -> c_int {
    if fd < 0 || (fd as usize) >= set_size.saturating_mul(8) {
        libc::abort();
    }
    libc::FD_CLR(fd, set);
    0
}

#[no_mangle]
pub unsafe extern "C" fn __FD_ISSET_chk(
    fd: c_int,
    set: *const libc::fd_set,
    set_size: usize,
) -> c_int {
    if fd < 0 || (fd as usize) >= set_size.saturating_mul(8) {
        libc::abort();
    }
    i32::from(libc::FD_ISSET(fd, set))
}

// ---------------------------------------------------------------------------
// <stdio.h> / <string.h> / <unistd.h> fortify wrappers
// ---------------------------------------------------------------------------
//
// The remaining `_FORTIFY_SOURCE` entry points a Bionic-built object may
// reference. Each forwards to the host C library; the size argument is checked
// only where a mismatch is unambiguously a caller bug, and otherwise ignored so
// a guest's own overflow cannot abort the whole host process.

/// `__fwrite_chk(buf, size, count, stream, buf_size)`.
#[no_mangle]
pub unsafe extern "C" fn __fwrite_chk(
    buf: *const c_void,
    size: usize,
    count: usize,
    stream: *mut libc::FILE,
    _buf_size: usize,
) -> usize {
    libc::fwrite(buf, size, count, stream)
}

/// `__fread_chk(buf, buf_size, size, count, stream)`.
#[no_mangle]
pub unsafe extern "C" fn __fread_chk(
    buf: *mut c_void,
    _buf_size: usize,
    size: usize,
    count: usize,
    stream: *mut libc::FILE,
) -> usize {
    libc::fread(buf, size, count, stream)
}

/// `__fgets_chk(buf, size, stream, buf_size)` — Bionic keeps stream third,
/// unlike glibc's fortified helper, which places buf_size third.
#[no_mangle]
pub unsafe extern "C" fn __fgets_chk(
    buf: *mut c_char,
    size: c_int,
    stream: *mut libc::FILE,
    _buf_size: usize,
) -> *mut c_char {
    libc::fgets(buf, size, stream)
}

/// `__memcpy_chk(dst, src, len, dst_size)`.
#[no_mangle]
pub unsafe extern "C" fn __memcpy_chk(
    dst: *mut c_void,
    src: *const c_void,
    len: usize,
    dst_size: usize,
) -> *mut c_void {
    if len > dst_size {
        libc::abort();
    }
    libc::memcpy(dst, src, len)
}

/// `__memmove_chk(dst, src, len, dst_size)`.
#[no_mangle]
pub unsafe extern "C" fn __memmove_chk(
    dst: *mut c_void,
    src: *const c_void,
    len: usize,
    dst_size: usize,
) -> *mut c_void {
    if len > dst_size {
        libc::abort();
    }
    libc::memmove(dst, src, len)
}

/// Bionic/C23 `memset_explicit`: unlike memset, dead stores must be retained.
#[no_mangle]
pub unsafe extern "C" fn memset_explicit(dst: *mut c_void, c: c_int, len: usize) -> *mut c_void {
    let bytes = dst.cast::<u8>();
    for offset in 0..len {
        bytes.add(offset).write_volatile(c as u8);
    }
    dst
}

/// `__memset_chk(dst, c, len, dst_size)`.
#[no_mangle]
pub unsafe extern "C" fn __memset_chk(
    dst: *mut c_void,
    c: c_int,
    len: usize,
    dst_size: usize,
) -> *mut c_void {
    if len > dst_size {
        libc::abort();
    }
    libc::memset(dst, c, len)
}

/// `__strcpy_chk(dst, src, dst_size)`.
#[no_mangle]
pub unsafe extern "C" fn __strcpy_chk(
    dst: *mut c_char,
    src: *const c_char,
    dst_size: usize,
) -> *mut c_char {
    if libc::strlen(src) >= dst_size {
        libc::abort();
    }
    libc::strcpy(dst, src)
}

/// `__strlcpy_chk(dst, src, siz, dst_size)` — Bionic's bounded copy.
#[no_mangle]
pub unsafe extern "C" fn __strlcpy_chk(
    dst: *mut c_char,
    src: *const c_char,
    siz: usize,
    _dst_size: usize,
) -> usize {
    strlcpy_impl(dst, src, siz)
}

/// `__strlcat_chk(dst, src, siz, dst_size)` — Bionic's bounded append.
#[no_mangle]
pub unsafe extern "C" fn __strlcat_chk(
    dst: *mut c_char,
    src: *const c_char,
    siz: usize,
    _dst_size: usize,
) -> usize {
    strlcat_impl(dst, src, siz)
}

/// `__strnlen_chk(s, n, slen)`.
#[no_mangle]
pub unsafe extern "C" fn __strnlen_chk(s: *const c_char, n: usize, slen: usize) -> usize {
    if n > slen {
        libc::abort();
    }
    libc::strnlen(s, n)
}

/// `__read_chk(fd, buf, count, buf_size)`.
#[no_mangle]
pub unsafe extern "C" fn __read_chk(
    fd: c_int,
    buf: *mut c_void,
    count: usize,
    _buf_size: usize,
) -> isize {
    libc::read(fd, buf, count)
}

/// `__write_chk(fd, buf, count, buf_size)`.
#[no_mangle]
pub unsafe extern "C" fn __write_chk(
    fd: c_int,
    buf: *const c_void,
    count: usize,
    _buf_size: usize,
) -> isize {
    libc::write(fd, buf, count)
}

/// `__pread_chk(fd, buf, count, offset, buf_size)`.
#[no_mangle]
pub unsafe extern "C" fn __pread_chk(
    fd: c_int,
    buf: *mut c_void,
    count: usize,
    offset: libc::off_t,
    _buf_size: usize,
) -> isize {
    libc::pread(fd, buf, count, offset)
}

/// `__pwrite_chk(fd, buf, count, offset, buf_size)`.
#[no_mangle]
pub unsafe extern "C" fn __pwrite_chk(
    fd: c_int,
    buf: *const c_void,
    count: usize,
    offset: libc::off_t,
    _buf_size: usize,
) -> isize {
    libc::pwrite(fd, buf, count, offset)
}

/// `__readlink_chk(path, buf, size, buf_size)`.
#[no_mangle]
pub unsafe extern "C" fn __readlink_chk(
    path: *const c_char,
    buf: *mut c_char,
    size: usize,
    _buf_size: usize,
) -> isize {
    libc::readlink(path, buf, size)
}

/// `__umask_chk(mode)`.
#[no_mangle]
pub unsafe extern "C" fn __umask_chk(mode: libc::mode_t) -> libc::mode_t {
    libc::umask(mode)
}

/// `__pread64_chk(fd, buf, count, offset, buf_size)`.
#[no_mangle]
pub unsafe extern "C" fn __pread64_chk(
    fd: c_int,
    buf: *mut c_void,
    count: usize,
    offset: libc::off64_t,
    _buf_size: usize,
) -> isize {
    libc::pread64(fd, buf, count, offset)
}

/// `__pwrite64_chk(fd, buf, count, offset, buf_size)`.
#[no_mangle]
pub unsafe extern "C" fn __pwrite64_chk(
    fd: c_int,
    buf: *const c_void,
    count: usize,
    offset: libc::off64_t,
    _buf_size: usize,
) -> isize {
    libc::pwrite64(fd, buf, count, offset)
}

/// `__recvfrom_chk(fd, buf, len, buf_size, flags, addr, addrlen)`.
#[no_mangle]
pub unsafe extern "C" fn __recvfrom_chk(
    fd: c_int,
    buf: *mut c_void,
    len: usize,
    _buf_size: usize,
    flags: c_int,
    addr: *mut libc::sockaddr,
    addrlen: *mut libc::socklen_t,
) -> isize {
    libc::recvfrom(fd, buf, len, flags, addr, addrlen)
}

/// `__sendto_chk(fd, buf, len, buf_size, flags, addr, addrlen)`.
#[no_mangle]
pub unsafe extern "C" fn __sendto_chk(
    fd: c_int,
    buf: *const c_void,
    len: usize,
    _buf_size: usize,
    flags: c_int,
    addr: *const libc::sockaddr,
    addrlen: libc::socklen_t,
) -> isize {
    libc::sendto(fd, buf, len, flags, addr, addrlen)
}

/// `__open_chk(path, flags, mode)`.
#[no_mangle]
pub unsafe extern "C" fn __open_chk(path: *const c_char, flags: c_int, mode: c_int) -> c_int {
    libc::open(path, flags, mode)
}

/// `__openat_chk(dirfd, path, flags, mode)`.
#[no_mangle]
pub unsafe extern "C" fn __openat_chk(
    dirfd: c_int,
    path: *const c_char,
    flags: c_int,
    mode: c_int,
) -> c_int {
    libc::openat(dirfd, path, flags, mode)
}

/// `__getcwd_chk(buf, len, buf_size)`.
#[no_mangle]
pub unsafe extern "C" fn __getcwd_chk(
    buf: *mut c_char,
    len: usize,
    _buf_size: usize,
) -> *mut c_char {
    libc::getcwd(buf, len)
}

/// `__realpath_chk(path, resolved, resolved_size)`.
#[no_mangle]
pub unsafe extern "C" fn __realpath_chk(
    path: *const c_char,
    resolved: *mut c_char,
    _resolved_size: usize,
) -> *mut c_char {
    libc::realpath(path, resolved)
}

/// `__poll_chk(fds, nfds, timeout, fds_size)`.
#[no_mangle]
pub unsafe extern "C" fn __poll_chk(
    fds: *mut libc::pollfd,
    nfds: libc::nfds_t,
    timeout: c_int,
    _fds_size: usize,
) -> c_int {
    libc::poll(fds, nfds, timeout)
}

/// `__ppoll_chk(fds, nfds, timeout, sigmask, fds_size)`.
#[no_mangle]
pub unsafe extern "C" fn __ppoll_chk(
    fds: *mut libc::pollfd,
    nfds: libc::nfds_t,
    timeout: *const libc::timespec,
    sigmask: *const BionicSigset,
    _fds_size: usize,
) -> c_int {
    ppoll(fds, nfds, timeout, sigmask)
}

// ---------------------------------------------------------------------------
// libc++ helpers
// ---------------------------------------------------------------------------

/// `__gnu_strerror_r(errnum, buf, buflen)` — Bionic's GNU-flavoured
/// `strerror_r`, which returns a `char*` rather than an error code.
///
/// glibc only exposes the XSI variant (returning `int`), so this adapts it: on
/// success the caller's buffer is returned, and on failure (an unknown `errnum`
/// or a buffer too small) the static string from `strerror` is returned, which
/// is exactly what the GNU contract permits.
#[no_mangle]
pub unsafe extern "C" fn __gnu_strerror_r(
    errnum: c_int,
    buf: *mut c_char,
    buflen: usize,
) -> *mut c_char {
    if libc::strerror_r(errnum, buf, buflen) == 0 {
        return buf;
    }
    libc::strerror(errnum)
}

/// `getprogname()` — the BSD/Android accessor for the program's short name.
///
/// glibc keeps this in `program_invocation_short_name`, which is exactly the
/// basename of `argv[0]` that the BSD contract asks for.
#[no_mangle]
pub unsafe extern "C" fn getprogname() -> *const c_char {
    extern "C" {
        static program_invocation_short_name: *mut c_char;
    }
    program_invocation_short_name
}

/// `setprogname(name)` — BSD/Android setter. glibc derives the short name from
/// `argv[0]` and does not allow overriding it, so this is a no-op.
#[no_mangle]
pub unsafe extern "C" fn setprogname(_name: *const c_char) {}

/// `arc4random_buf(buf, n)` — Bionic's never-failing random bytes.
///
/// glibc only gained `arc4random_buf` in 2.36; `libartbase` and every
/// `libexpat` built against Bionic import it, so on older hosts (Ubuntu 22.04
/// is 2.35) the whole ART closure failed to load for want of this one symbol.
/// Bionic aborts rather than return predictable bytes, and so does this.
#[no_mangle]
pub unsafe extern "C" fn arc4random_buf(buf: *mut c_void, n: usize) {
    let mut filled = 0usize;
    while filled < n {
        let got = libc::getrandom((buf as *mut u8).add(filled).cast(), n - filled, 0);
        if got > 0 {
            filled += got as usize;
        } else if *libc::__errno_location() != libc::EINTR {
            std::process::abort();
        }
    }
}

/// `arc4random()` — 32 bits from [`arc4random_buf`].
#[no_mangle]
pub unsafe extern "C" fn arc4random() -> u32 {
    let mut value = 0u32;
    arc4random_buf((&mut value as *mut u32).cast(), std::mem::size_of::<u32>());
    value
}

/// `pidfd_open(pid, flags)` — the Linux 5.3 syscall behind Bionic's wrapper.
///
/// glibc only gained it in 2.36; `libart` and `libandroid_runtime` call it
/// directly. `syscall(2)` reports failure as `-1` with `errno` set, which is
/// the contract callers expect.
#[no_mangle]
pub unsafe extern "C" fn pidfd_open(pid: libc::pid_t, flags: libc::c_uint) -> libc::c_int {
    libc::syscall(libc::SYS_pidfd_open, pid, flags) as libc::c_int
}

#[cfg(test)]
mod bionic_random_and_pidfd_tests {
    use super::*;

    #[test]
    fn mandatory_dlext_reservation_fails_instead_of_loading_elsewhere() {
        let name = CString::new("libc.so.6").unwrap();
        let mut info: AndroidDlextinfo = unsafe { std::mem::zeroed() };
        info.flags = ANDROID_DLEXT_RESERVED_ADDRESS;
        info.reserved_addr = 0x1000 as *mut c_void;
        info.reserved_size = 4096;
        let handle = unsafe { android_dlopen_ext(name.as_ptr(), libc::RTLD_NOW, &info) };
        assert!(handle.is_null());
    }

    #[test]
    fn arc4random_buf_fills_the_buffer_differently_each_time() {
        let (mut first, mut second) = ([0u8; 64], [0u8; 64]);
        unsafe {
            arc4random_buf(first.as_mut_ptr().cast(), first.len());
            arc4random_buf(second.as_mut_ptr().cast(), second.len());
            arc4random_buf((first.as_mut_ptr() as *mut u8).add(60).cast(), 0);
        }
        assert!(first.iter().any(|&byte| byte != 0));
        assert_ne!(first, second);
    }

    #[test]
    fn pidfd_open_opens_the_process_and_reports_a_missing_pid() {
        unsafe {
            assert!(pidfd_open(std::process::id() as libc::pid_t, 0) >= 0);
            *libc::__errno_location() = 0;
            assert_eq!(pidfd_open(libc::c_int::MAX, 0), -1);
            assert_eq!(*libc::__errno_location(), libc::ESRCH);
        }
    }
}

// ---------------------------------------------------------------------------
// ctype table
// ---------------------------------------------------------------------------
//
// Bionic exports `_ctype_` as a pointer to a character-classification table
// with one leading EOF slot, then a byte per input byte. glibc has no such
// symbol; it uses `__ctype_b_loc()` with a different table layout.

/// Bionic's `_ctype_` flag bits.
const CTYPE_U: u8 = 0x01; // upper
const CTYPE_L: u8 = 0x02; // lower
const CTYPE_N: u8 = 0x04; // digit
const CTYPE_S: u8 = 0x08; // space
const CTYPE_P: u8 = 0x10; // punctuation
const CTYPE_C: u8 = 0x20; // control
const CTYPE_X: u8 = 0x40; // hex digit
const CTYPE_B: u8 = 0x80; // blank

const fn build_ctype() -> [u8; 257] {
    let mut t = [0u8; 257];
    let mut i = 0usize;
    while i < 256 {
        let c = i as u8;
        let mut f = 0u8;
        if c >= b'A' && c <= b'Z' {
            f |= CTYPE_U;
        }
        if c >= b'a' && c <= b'z' {
            f |= CTYPE_L;
        }
        if c >= b'0' && c <= b'9' {
            f |= CTYPE_N;
        }
        if c == b' ' || (c >= 0x09 && c <= 0x0d) {
            f |= CTYPE_S;
        }
        if (c >= 0x21 && c <= 0x2f)
            || (c >= 0x3a && c <= 0x40)
            || (c >= 0x5b && c <= 0x60)
            || (c >= 0x7b && c <= 0x7e)
        {
            f |= CTYPE_P;
        }
        if c < 0x20 || c == 0x7f {
            f |= CTYPE_C;
        }
        if (c >= b'0' && c <= b'9') || (c >= b'A' && c <= b'F') || (c >= b'a' && c <= b'f') {
            f |= CTYPE_X;
        }
        if c == b' ' || c == b'\t' {
            f |= CTYPE_B;
        }
        t[i + 1] = f;
        i += 1;
    }
    t
}

static BIONIC_CTYPE: [u8; 257] = build_ctype();

/// The exported data object contains the table address, not the table bytes.
#[no_mangle]
pub static mut _ctype_: *const u8 = BIONIC_CTYPE.as_ptr();

/// Bionic's case tables use 16-bit entries: EOF at index zero, followed by the
/// mapping for each byte. The exported data symbols are pointers to those
/// tables (four bytes on ARMv7), not inline arrays.
const fn build_case_table(to_lower: bool) -> [i16; 257] {
    let mut table = [0i16; 257];
    table[0] = -1; // EOF
    let mut index = 0usize;
    while index < 256 {
        let value = index as u8;
        let mapped = if to_lower && value >= b'A' && value <= b'Z' {
            value + (b'a' - b'A')
        } else if !to_lower && value >= b'a' && value <= b'z' {
            value - (b'a' - b'A')
        } else {
            value
        };
        table[index + 1] = mapped as i16;
        index += 1;
    }
    table
}

static BIONIC_TOLOWER: [i16; 257] = build_case_table(true);
static BIONIC_TOUPPER: [i16; 257] = build_case_table(false);

#[no_mangle]
#[allow(non_upper_case_globals)]
pub static mut _tolower_tab_: *const i16 = BIONIC_TOLOWER.as_ptr();

#[no_mangle]
#[allow(non_upper_case_globals)]
pub static mut _toupper_tab_: *const i16 = BIONIC_TOUPPER.as_ptr();

#[cfg(test)]
mod bionic_case_table_tests {
    use super::*;

    #[test]
    fn case_tables_have_the_bionic_eof_and_ascii_layout() {
        unsafe {
            assert_eq!(*_tolower_tab_, -1);
            assert_eq!(*_toupper_tab_, -1);
            assert_eq!(*_tolower_tab_.add(b'A' as usize + 1), b'a' as i16);
            assert_eq!(*_toupper_tab_.add(b'z' as usize + 1), b'Z' as i16);
            assert_eq!(*_tolower_tab_.add(256), 255);
        }
    }
}

// ---------------------------------------------------------------------------
// Bionic floating-point classification ABI
// ---------------------------------------------------------------------------

/// FP_* values shared by Bionic and glibc: NAN, INFINITE, ZERO, SUBNORMAL,
/// NORMAL. These functions return the classification itself, not a boolean.
fn fp_class_to_bionic(class: std::num::FpCategory) -> c_int {
    match class {
        std::num::FpCategory::Nan => 0,
        std::num::FpCategory::Infinite => 1,
        std::num::FpCategory::Zero => 2,
        std::num::FpCategory::Subnormal => 3,
        std::num::FpCategory::Normal => 4,
    }
}

// Android ARM32 uses the softfp convention even though the Aurora host is
// hard-float: double/float arguments arrive in core registers, not d0/s0.
// Integer bit containers preserve that calling convention without VFP thunk
// assembly; on the other targets the ordinary C floating-point ABI applies.
#[cfg(target_arch = "arm")]
type BionicDouble = u64;
#[cfg(not(target_arch = "arm"))]
type BionicDouble = f64;
#[cfg(target_arch = "arm")]
type BionicFloat = u32;
#[cfg(not(target_arch = "arm"))]
type BionicFloat = f32;

#[cfg(target_arch = "arm")]
fn bionic_double(value: BionicDouble) -> f64 {
    f64::from_bits(value)
}
#[cfg(not(target_arch = "arm"))]
fn bionic_double(value: BionicDouble) -> f64 {
    value
}
#[cfg(target_arch = "arm")]
fn bionic_float(value: BionicFloat) -> f32 {
    f32::from_bits(value)
}
#[cfg(not(target_arch = "arm"))]
fn bionic_float(value: BionicFloat) -> f32 {
    value
}

#[no_mangle]
pub extern "C" fn __fpclassify(value: BionicDouble) -> c_int {
    __fpclassifyd(value)
}

#[no_mangle]
pub extern "C" fn __fpclassifyd(value: BionicDouble) -> c_int {
    fp_class_to_bionic(bionic_double(value).classify())
}

#[no_mangle]
pub extern "C" fn __fpclassifyf(value: BionicFloat) -> c_int {
    fp_class_to_bionic(bionic_float(value).classify())
}

#[no_mangle]
pub extern "C" fn __isnan(value: BionicDouble) -> c_int {
    bionic_double(value).is_nan() as c_int
}

#[no_mangle]
pub extern "C" fn __isnanf(value: BionicFloat) -> c_int {
    bionic_float(value).is_nan() as c_int
}

#[no_mangle]
pub extern "C" fn __isinf(value: BionicDouble) -> c_int {
    bionic_double(value).is_infinite() as c_int
}

#[no_mangle]
pub extern "C" fn __isinff(value: BionicFloat) -> c_int {
    bionic_float(value).is_infinite() as c_int
}

#[no_mangle]
pub extern "C" fn __isfinite(value: BionicDouble) -> c_int {
    bionic_double(value).is_finite() as c_int
}

#[no_mangle]
pub extern "C" fn __isfinitef(value: BionicFloat) -> c_int {
    bionic_float(value).is_finite() as c_int
}

#[no_mangle]
pub extern "C" fn __isnormal(value: BionicDouble) -> c_int {
    bionic_double(value).is_normal() as c_int
}

#[no_mangle]
pub extern "C" fn __isnormalf(value: BionicFloat) -> c_int {
    bionic_float(value).is_normal() as c_int
}

#[no_mangle]
pub extern "C" fn __signbit(value: BionicDouble) -> c_int {
    bionic_double(value).is_sign_negative() as c_int
}

#[no_mangle]
pub extern "C" fn __signbitf(value: BionicFloat) -> c_int {
    bionic_float(value).is_sign_negative() as c_int
}

#[cfg(test)]
mod bionic_fp_tests {
    use super::*;

    #[test]
    fn bionic_fp_classification_and_signs() {
        let double = |v: f64| BionicDouble::from_ne_bytes(v.to_ne_bytes());
        let float = |v: f32| BionicFloat::from_ne_bytes(v.to_ne_bytes());
        assert_eq!(__fpclassifyd(double(f64::NAN)), 0);
        assert_eq!(__fpclassifyd(double(f64::INFINITY)), 1);
        assert_eq!(__fpclassifyd(double(0.0)), 2);
        assert_eq!(__fpclassifyd(double(f64::from_bits(1))), 3);
        assert_eq!(__fpclassifyd(double(1.0)), 4);
        assert_eq!(__fpclassifyf(float(f32::NAN)), 0);
        assert_eq!(__isnan(double(f64::NAN)), 1);
        assert_eq!(__isfinite(double(1.0)), 1);
        assert_eq!(__isfinitef(float(f32::INFINITY)), 0);
        assert_eq!(__isnormal(double(1.0)), 1);
        assert_eq!(__isnormalf(float(0.0)), 0);
        assert_eq!(__isinff(float(f32::NEG_INFINITY)), 1);
        assert_eq!(__signbit(double(-0.0)), 1);
        assert_eq!(__signbitf(float(1.0)), 0);
    }
}

// ---------------------------------------------------------------------------
// CFI runtime
// ---------------------------------------------------------------------------
//
// Android's Control Flow Integrity instrumentation calls `__cfi_slowpath` when
// a cross-DSO indirect call cannot be verified at link time. The host process is
// not built with the same CFI scheme, so there is nothing to verify against;
// the calls are accepted as no-ops.

/// `__cfi_slowpath(call_site_type_id, ptr)`.
#[no_mangle]
pub unsafe extern "C" fn __cfi_slowpath(_call_site_type_id: u64, _ptr: *mut c_void) {}

/// `__cfi_slowpath_diag(call_site_type_id, ptr, diag)`.
#[no_mangle]
pub unsafe extern "C" fn __cfi_slowpath_diag(
    _call_site_type_id: u64,
    _ptr: *mut c_void,
    _diag: *mut c_void,
) {
}

// ---------------------------------------------------------------------------
// fdsan (<android/fdsan.h>)
// ---------------------------------------------------------------------------
//
// Bionic's file-descriptor sanitizer tags each fd with an owner so that a
// double-close or a close-by-the-wrong-owner is caught. PenguDroid has no
// fdsan runtime, so tags are computed and exchanged as pure bookkeeping and
// never enforced: the tag arithmetic is kept exact so a guest that round-trips
// a tag observes the value it created.

/// `android_fdsan_create_owner_tag(type, tag)` — pack an owner type and tag.
#[no_mangle]
pub unsafe extern "C" fn android_fdsan_create_owner_tag(owner_type: u64, tag: u64) -> u64 {
    (owner_type << 56) | (tag & 0x00ff_ffff_ffff_ffff)
}

/// `android_fdsan_exchange_owner_tag(fd, expected_tag, new_tag)` — no-op.
#[no_mangle]
pub unsafe extern "C" fn android_fdsan_exchange_owner_tag(
    _fd: c_int,
    _expected_tag: u64,
    _new_tag: u64,
) {
}

/// `android_fdsan_get_owner_tag(fd)` — the shim tracks no tags.
#[no_mangle]
pub unsafe extern "C" fn android_fdsan_get_owner_tag(_fd: c_int) -> u64 {
    0
}

/// `android_fdsan_get_tag_type(tag)`.
#[no_mangle]
pub unsafe extern "C" fn android_fdsan_get_tag_type(tag: u64) -> c_int {
    ((tag >> 56) & 0xff) as c_int
}

/// `android_fdsan_get_tag_value(tag)`.
#[no_mangle]
pub unsafe extern "C" fn android_fdsan_get_tag_value(tag: u64) -> usize {
    (tag & 0x00ff_ffff_ffff_ffff) as usize
}

/// `android_fdsan_close_with_tag(fd, tag)` — close the fd, ignoring the tag.
#[no_mangle]
pub unsafe extern "C" fn android_fdsan_close_with_tag(fd: c_int, _tag: u64) -> c_int {
    libc::close(fd)
}

// ---------------------------------------------------------------------------
// liblog event API (<android/log.h>)
// ---------------------------------------------------------------------------
//
// The `log_msg`-based API (`android_log_write_list` and friends) builds a binary
// log record in a caller-owned buffer. PenguDroid has no binary log transport,
// so the record builders succeed without writing and the list writer emits a
// short textual note instead.

/// `__android_log_error_write(tag, sub_tag, uid, msg, msg_len)`.
#[no_mangle]
pub unsafe extern "C" fn __android_log_error_write(
    tag: c_int,
    sub_tag: *const c_char,
    _uid: i32,
    msg: *const c_char,
    _msg_len: u32,
) -> c_int {
    let sub = cstr_lossy(sub_tag);
    let text = cstr_lossy(msg);
    log_to_stderr(tag, &sub, &text) as c_int
}

/// `android_log_write_list(msg, id)` — accept and drop the record.
#[no_mangle]
pub unsafe extern "C" fn android_log_write_list(_msg: *mut c_void, _id: c_int) -> c_int {
    0
}

/// Opaque stand-in for `struct android_log_context`.
static DUMMY_LOG_CONTEXT: u8 = 0;

/// `create_android_logger(tag)` — begin building a binary log record.
///
/// The record is never emitted, but a non-null context is returned so callers
/// that chain `android_log_write_*` calls proceed normally.
#[no_mangle]
pub unsafe extern "C" fn create_android_logger(_tag: u32) -> *mut c_void {
    &DUMMY_LOG_CONTEXT as *const u8 as *mut c_void
}

/// `create_android_log_parser(msg, len)` — begin parsing a binary log record.
///
/// Parsing is unsupported, so `NULL` is returned, which the API defines as
/// failure.
#[no_mangle]
pub unsafe extern "C" fn create_android_log_parser(
    _msg: *const c_char,
    _len: usize,
) -> *mut c_void {
    std::ptr::null_mut()
}

/// `android_log_write_int32(msg, value)` — accept and drop the field.
#[no_mangle]
pub unsafe extern "C" fn android_log_write_int32(_msg: *mut c_void, _value: i32) -> c_int {
    0
}

/// `__android_log_close()`.
#[no_mangle]
pub unsafe extern "C" fn __android_log_close() {}

/// `__android_log_reset()`.
#[no_mangle]
pub unsafe extern "C" fn __android_log_reset() {}

/// `__android_log_btwrite(prio, tag, buf, len)` — binary event log.
///
/// There is no binary log transport, so the record is dropped.
#[no_mangle]
pub unsafe extern "C" fn __android_log_btwrite(
    _prio: c_int,
    _tag: *const c_char,
    _buf: *const c_void,
    _len: usize,
) -> c_int {
    0
}

/// `__android_log_bwrite(tag, buf, len)` — binary event log.
#[no_mangle]
pub unsafe extern "C" fn __android_log_bwrite(
    _tag: *const c_char,
    _buf: *const c_void,
    _len: usize,
) -> c_int {
    0
}

/// `__android_log_security(buf, len)` — security log.
#[no_mangle]
pub unsafe extern "C" fn __android_log_security(_buf: *const c_void, _len: usize) -> c_int {
    0
}

/// `__android_log_security_bwrite(tag, buf, len)` — security log.
#[no_mangle]
pub unsafe extern "C" fn __android_log_security_bwrite(
    _tag: *const c_char,
    _buf: *const c_void,
    _len: usize,
) -> c_int {
    0
}

/// `__android_log_security_bswrite(tag, str)` — security log.
#[no_mangle]
pub unsafe extern "C" fn __android_log_security_bswrite(
    _tag: *const c_char,
    _s: *const c_char,
) -> c_int {
    0
}

/// `android_logger_open(list, log_id)` — no log reader.
#[no_mangle]
pub unsafe extern "C" fn android_logger_open(_list: *mut c_void, _log_id: c_int) -> *mut c_void {
    std::ptr::null_mut()
}

/// `android_logger_close(logger)`.
#[no_mangle]
pub unsafe extern "C" fn android_logger_close(_logger: *mut c_void) {}

/// `android_logger_get_log_size(logger)`.
#[no_mangle]
pub unsafe extern "C" fn android_logger_get_log_size(_logger: *mut c_void) -> u32 {
    0
}

/// `android_logger_get_log_readable_size(logger)`.
#[no_mangle]
pub unsafe extern "C" fn android_logger_get_log_readable_size(_logger: *mut c_void) -> u32 {
    0
}

/// `android_logger_get_log_version(logger)`.
#[no_mangle]
pub unsafe extern "C" fn android_logger_get_log_version(_logger: *mut c_void) -> c_int {
    0
}

/// `android_logger_get_id(logger)`.
#[no_mangle]
pub unsafe extern "C" fn android_logger_get_id(_logger: *mut c_void) -> c_int {
    0
}

/// `android_logger_get_statistics(logger, buf, len)` — unsupported.
#[no_mangle]
pub unsafe extern "C" fn android_logger_get_statistics(
    _logger: *mut c_void,
    _buf: *mut c_char,
    _len: usize,
) -> c_int {
    -1
}

/// `android_logger_clear(logger)` — unsupported.
#[no_mangle]
pub unsafe extern "C" fn android_logger_clear(_logger: *mut c_void) -> c_int {
    -1
}

/// `android_logger_set_log_size(logger, size)` — unsupported.
#[no_mangle]
pub unsafe extern "C" fn android_logger_set_log_size(_logger: *mut c_void, _size: usize) -> c_int {
    -1
}

/// `android_logger_list_alloc(mode, tail, pid)` — no log reader.
#[no_mangle]
pub unsafe extern "C" fn android_logger_list_alloc(
    _mode: c_int,
    _tail: u32,
    _pid: u32,
) -> *mut c_void {
    std::ptr::null_mut()
}

/// `android_logger_list_alloc_time(mode, start, pid)` — no log reader.
#[no_mangle]
pub unsafe extern "C" fn android_logger_list_alloc_time(
    _mode: c_int,
    _start: u64,
    _pid: u32,
) -> *mut c_void {
    std::ptr::null_mut()
}

/// `android_logger_list_free(list)`.
#[no_mangle]
pub unsafe extern "C" fn android_logger_list_free(_list: *mut c_void) {}

/// `android_logger_list_read(list, msg)` — end of stream.
#[no_mangle]
pub unsafe extern "C" fn android_logger_list_read(_list: *mut c_void, _msg: *mut c_void) -> c_int {
    -1
}

/// `android_log_write_int64(msg, value)` — accept and drop the field.
#[no_mangle]
pub unsafe extern "C" fn android_log_write_int64(_msg: *mut c_void, _value: i64) -> c_int {
    0
}

/// `android_log_write_float32(msg, value)` — accept and drop the field.
#[no_mangle]
pub unsafe extern "C" fn android_log_write_float32(_msg: *mut c_void, _value: f32) -> c_int {
    0
}

/// `android_log_write_string8(msg, value)` — accept and drop the field.
#[no_mangle]
pub unsafe extern "C" fn android_log_write_string8(
    _msg: *mut c_void,
    _value: *const c_char,
) -> c_int {
    0
}

/// `android_log_write_string8_len(msg, value, max_len)` — accept and drop.
#[no_mangle]
pub unsafe extern "C" fn android_log_write_string8_len(
    _msg: *mut c_void,
    _value: *const c_char,
    _max_len: usize,
) -> c_int {
    0
}

/// `android_log_destroy(msg)` — release the caller's record buffer.
#[no_mangle]
pub unsafe extern "C" fn android_log_destroy(_msg: *mut *mut c_void) {}

// ---------------------------------------------------------------------------
// sysconf
// ---------------------------------------------------------------------------
//
// Bionic and glibc number the `sysconf` names differently. A Bionic object
// asking for `_SC_PAGESIZE` passes 39 (Bionic's value); glibc reads 39 as
// `_SC_BC_STRING_MAX` and answers 99, so a page-size check fails. The shim
// translates the names Android code actually uses and passes everything else
// through.
//
// Passing the rest through is what keeps a *glibc* caller correct: glibc's
// `_SC_PAGESIZE` is 30 and `_SC_NPROCESSORS_ONLN` is 84, and neither 30 nor 84
// is a Bionic name this table translates, so those calls reach glibc unchanged.

/// Bionic `_SC_*` name → glibc `_SC_*` name, for the names Android code uses.
///
/// A table rather than a `match`: the compiler turned the `match` into a
/// jump-table dispatch that re-entered itself for the arms mapping to 30
/// (`_SC_PAGESIZE`), spinning forever. A linear scan over a small table cannot.
const SYSCONF_NAMES: &[(c_int, c_int)] = &[
    (0x00, 0),   // _SC_ARG_MAX
    (0x05, 1),   // _SC_CHILD_MAX
    (0x06, 2),   // _SC_CLK_TCK
    (0x0a, 3),   // _SC_NGROUPS_MAX
    (0x0b, 4),   // _SC_OPEN_MAX
    (0x1b, 5),   // _SC_STREAM_MAX
    (0x1c, 6),   // _SC_TZNAME_MAX
    (0x17, 7),   // _SC_JOB_CONTROL
    (0x18, 8),   // _SC_SAVED_IDS
    (0x19, 29),  // _SC_VERSION
    (0x27, 30),  // _SC_PAGESIZE
    (0x28, 30),  // _SC_PAGE_SIZE
    (0x1a, 43),  // _SC_RE_DUP_MAX
    (0x25, 54),  // _SC_ATEXIT_MAX
    (0x26, 55),  // _SC_IOV_MAX
    (0x60, 83),  // _SC_NPROCESSORS_CONF
    (0x61, 84),  // _SC_NPROCESSORS_ONLN
    (0x62, 85),  // _SC_PHYS_PAGES
    (0x63, 86),  // _SC_AVPHYS_PAGES
    (0x64, 149), // _SC_MONOTONIC_CLOCK
    (0x8f, 185), // _SC_LEVEL1_ICACHE_SIZE
    (0x90, 186), // _SC_LEVEL1_ICACHE_ASSOC
    (0x91, 187), // _SC_LEVEL1_ICACHE_LINESIZE
    (0x92, 188), // _SC_LEVEL1_DCACHE_SIZE
    (0x93, 189), // _SC_LEVEL1_DCACHE_ASSOC
    (0x94, 190), // _SC_LEVEL1_DCACHE_LINESIZE
    (0x95, 191), // _SC_LEVEL2_CACHE_SIZE
    (0x96, 192), // _SC_LEVEL2_CACHE_ASSOC
    (0x97, 193), // _SC_LEVEL2_CACHE_LINESIZE
    (0x98, 194), // _SC_LEVEL3_CACHE_SIZE
    (0x99, 195), // _SC_LEVEL3_CACHE_ASSOC
    (0x9a, 196), // _SC_LEVEL3_CACHE_LINESIZE
    (0x9b, 197), // _SC_LEVEL4_CACHE_SIZE
    (0x9c, 198), // _SC_LEVEL4_CACHE_ASSOC
    (0x9d, 199), // _SC_LEVEL4_CACHE_LINESIZE
];

/// Translate a Bionic `_SC_*` name to glibc's numbering.
fn translate_sysconf_name(name: c_int) -> c_int {
    for &(bionic, glibc) in SYSCONF_NAMES {
        if name == bionic {
            return glibc;
        }
    }
    name
}

/// `sysconf(name)` — Bionic's numbering translated to glibc's.
///
/// The real `sysconf` is reached through `dlsym(RTLD_NEXT)`: naming it directly
/// would resolve to *this* function (the shim exports `sysconf`), turning the
/// call into unbounded recursion.
#[no_mangle]
pub unsafe extern "C" fn sysconf(name: c_int) -> libc::c_long {
    match dlsym_next::<Sysconf>(b"sysconf\0") {
        Some(real) => real(translate_sysconf_name(name)),
        None => -1,
    }
}

type Sysconf = unsafe extern "C" fn(c_int) -> libc::c_long;

// ---------------------------------------------------------------------------
// liblog logger API
// ---------------------------------------------------------------------------
//
// Bionic's liblog lets a process install its own logger, minimum priority and
// default tag. libbase and ART reference these as **weak** undefined symbols, so
// when the shim does not provide them they resolve to `null` and the first call
// jumps to address zero — a crash with no diagnostic. Providing them is what
// keeps that from happening; the installed logger is remembered but not invoked,
// since the shim already writes to stderr.

/// The logger installed by `__android_log_set_logger`.
static LOGGER: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// The minimum priority installed by `__android_log_set_minimum_priority`.
static MIN_PRIORITY: AtomicU32 = AtomicU32::new(ANDROID_LOG_DEFAULT as u32);
/// The default tag installed by `__android_log_set_default_tag`.
static DEFAULT_TAG: LazyLock<Mutex<Option<CString>>> = LazyLock::new(|| Mutex::new(None));
/// The aborter installed by `__android_log_set_aborter`.
static ABORTER: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// `__android_log_set_logger(logger)` — remember the process's logger.
#[no_mangle]
pub unsafe extern "C" fn __android_log_set_logger(logger: *mut c_void) {
    LOGGER.store(logger, Ordering::Relaxed);
}

/// `__android_log_set_minimum_priority(priority)` — remember the threshold.
#[no_mangle]
pub unsafe extern "C" fn __android_log_set_minimum_priority(priority: c_int) {
    MIN_PRIORITY.store(priority as u32, Ordering::Relaxed);
}

/// `__android_log_get_minimum_priority()` — the remembered threshold.
#[no_mangle]
pub unsafe extern "C" fn __android_log_get_minimum_priority() -> c_int {
    MIN_PRIORITY.load(Ordering::Relaxed) as c_int
}

/// `__android_log_set_default_tag(tag)` — remember the default tag.
#[no_mangle]
pub unsafe extern "C" fn __android_log_set_default_tag(tag: *const c_char) {
    let tag = if tag.is_null() {
        None
    } else {
        CStr::from_ptr(tag).to_owned().into()
    };
    *DEFAULT_TAG.lock().unwrap() = tag;
}

/// `__android_log_logd_logger(log_id, priority, tag, file, line, message)` —
/// the default logger liblog installs. It writes to the shim's single sink.
#[no_mangle]
pub unsafe extern "C" fn __android_log_logd_logger(
    _log_id: c_int,
    priority: c_int,
    tag: *const c_char,
    _file: *const c_char,
    _line: u32,
    message: *const c_char,
) {
    let _ = log_to_stderr(priority, &cstr_lossy(tag), &cstr_lossy(message));
}

/// `struct __android_log_message` — the record `__android_log_write_log_message`
/// consumes.
#[repr(C)]
pub struct AndroidLogMessage {
    pub struct_size: usize,
    pub buffer_id: i32,
    pub priority: i32,
    pub tag: *const c_char,
    pub file: *const c_char,
    pub line: u32,
    pub message: *const c_char,
}

/// `__android_log_stderr_logger(log_message)` — liblog's debug logger.
///
/// Since API 30 the logger signature takes the whole `__android_log_message`
/// record; this is the implementation `libndk_translation.so` picks up.
#[no_mangle]
pub unsafe extern "C" fn __android_log_stderr_logger(log_message: *const AndroidLogMessage) {
    if log_message.is_null() {
        return;
    }
    let m = &*log_message;
    let _ = log_to_stderr(m.priority, &cstr_lossy(m.tag), &cstr_lossy(m.message));
}

/// `__android_log_write_log_message(log_message)` — emit a log record.
#[no_mangle]
pub unsafe extern "C" fn __android_log_write_log_message(log_message: *mut AndroidLogMessage) {
    if log_message.is_null() {
        return;
    }
    let m = &*log_message;
    let _ = log_to_stderr(m.priority, &cstr_lossy(m.tag), &cstr_lossy(m.message));
}

/// `__android_log_set_aborter(aborter)` — remember the abort handler.
#[no_mangle]
pub unsafe extern "C" fn __android_log_set_aborter(aborter: *mut c_void) {
    ABORTER.store(aborter, Ordering::Relaxed);
}

/// `__android_log_default_aborter(abort_message)` — liblog's default abort
/// handler: report the message and terminate.
#[no_mangle]
pub unsafe extern "C" fn __android_log_default_aborter(abort_message: *const c_char) {
    let msg = cstr_lossy(abort_message);
    let _ = log_to_stderr(ANDROID_LOG_FATAL, "abort", &msg);
    libc::abort();
}

/// `__android_log_call_aborter(message)` — invoke the abort handler, or abort.
#[no_mangle]
pub unsafe extern "C" fn __android_log_call_aborter(message: *const c_char) {
    let aborter = ABORTER.load(Ordering::Relaxed);
    if !aborter.is_null() {
        let f: extern "C" fn(*const c_char) = std::mem::transmute(aborter);
        f(message);
    }
    libc::abort();
}

/// `async_safe_write_log(priority, tag, message)` — the async-signal-safe
/// logger. It writes straight to the descriptor, as its contract requires.
#[no_mangle]
pub unsafe extern "C" fn async_safe_write_log(
    priority: c_int,
    tag: *const c_char,
    message: *const c_char,
) {
    let _ = log_to_stderr(priority, &cstr_lossy(tag), &cstr_lossy(message));
}

// ---------------------------------------------------------------------------
// fdsan error level
// ---------------------------------------------------------------------------

/// `android_fdsan_get_error_level()` — the shim never enforces, so `none`.
#[no_mangle]
pub unsafe extern "C" fn android_fdsan_get_error_level() -> c_int {
    0
}

/// `android_fdsan_set_error_level(level)` — accepted and ignored.
#[no_mangle]
pub unsafe extern "C" fn android_fdsan_set_error_level(_level: c_int) -> c_int {
    0
}

// ---------------------------------------------------------------------------
// Linker thread-local destructors and CFI
// ---------------------------------------------------------------------------

/// `__loader_add_thread_local_dtor(dso)` — glibc owns TLS destructors, so this
/// is a no-op.
#[no_mangle]
pub unsafe extern "C" fn __loader_add_thread_local_dtor(_dso: *mut c_void) {}

/// `__loader_remove_thread_local_dtor(dso)` — see
/// [`__loader_add_thread_local_dtor`].
#[no_mangle]
pub unsafe extern "C" fn __loader_remove_thread_local_dtor(_dso: *mut c_void) {}

/// `__loader_cfi_fail(...)` — the host is not built with Android's CFI scheme,
/// so a cross-DSO check cannot fail.
#[no_mangle]
pub unsafe extern "C" fn __loader_cfi_fail(
    _call_site_type_id: u64,
    _ptr: *mut c_void,
    _diag: *mut c_void,
) {
}

// ---------------------------------------------------------------------------
// Bionic TLS introspection
// ---------------------------------------------------------------------------

/// `__libc_get_static_tls_bounds(start, end)` — Bionic's static-TLS window.
///
/// glibc has no equivalent region, so an empty window is reported; callers use
/// this only to decide whether a pointer lies in static TLS.
#[no_mangle]
pub unsafe extern "C" fn __libc_get_static_tls_bounds(
    start: *mut *mut c_void,
    end: *mut *mut c_void,
) {
    if !start.is_null() {
        *start = std::ptr::null_mut();
    }
    if !end.is_null() {
        *end = std::ptr::null_mut();
    }
}

/// `__libc_iterate_dynamic_tls(tid, cb, arg)` — Bionic's dynamic-TLS walk.
///
/// There is no dynamic-TLS registry to walk, so the callback is never invoked.
#[no_mangle]
pub unsafe extern "C" fn __libc_iterate_dynamic_tls(
    _tid: c_int,
    _cb: *mut c_void,
    _arg: *mut c_void,
) {
}

/// `__cxa_demangle(mangled, out, len, status)` — the C++ demangler.
///
/// glibc does not provide one and the shim has no demangler, so this reports
/// "invalid name" (`status = -2`) and returns `NULL`, which is the documented
/// failure result callers already handle.
#[no_mangle]
pub unsafe extern "C" fn __cxa_demangle(
    _mangled: *const c_char,
    _out: *mut c_char,
    _len: *mut usize,
    status: *mut c_int,
) -> *mut c_char {
    if !status.is_null() {
        *status = -2;
    }
    std::ptr::null_mut()
}

/// The linker compatibility switch is unnecessary on a native 4 KiB host:
/// its loader can already map ELF segments aligned to 4 KiB. A larger-page
/// host needs a real loader adapter; do not silently claim to emulate it.
#[no_mangle]
pub unsafe extern "C" fn android_set_16kb_appcompat_mode(enabled: bool) {
    if enabled && libc::sysconf(libc::_SC_PAGESIZE) > 4096 {
        let _ = log_to_stderr(
            ANDROID_LOG_FATAL,
            "linker",
            "16 KiB host app-compat mapping is not implemented",
        );
        libc::abort();
    }
}

#[no_mangle]
pub unsafe extern "C" fn __loader_android_set_16kb_appcompat_mode(enabled: bool) {
    android_set_16kb_appcompat_mode(enabled);
}

/// Bionic exposes a scalar uintptr_t, not a pointer to separate storage.
/// Initialize it from the host TLS canary before Android code can use it.
#[no_mangle]
pub static __stack_chk_guard: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(target_arch = "x86_64")]
unsafe fn host_stack_guard() -> usize {
    let value: usize;
    core::arch::asm!("mov {}, fs:[0x28]", out(reg) value, options(nostack, readonly, preserves_flags));
    value
}

/// Zygote-only operation: replace the current thread's canary using kernel
/// entropy. Like Bionic, callers must never unwind/return through existing
/// stack-protected frames after this call. Ordinary app launches do not call it.
#[no_mangle]
pub unsafe extern "C" fn android_reset_stack_guards() {
    #[cfg(target_arch = "x86_64")]
    {
        let mut value = 0usize;
        let mut received = 0usize;
        while received < std::mem::size_of::<usize>() {
            let rc = libc::syscall(
                libc::SYS_getrandom,
                (&mut value as *mut usize).cast::<u8>().add(received),
                std::mem::size_of::<usize>() - received,
                0,
            ) as isize;
            if rc < 0 && *libc::__errno_location() == libc::EINTR {
                continue;
            }
            if rc <= 0 {
                libc::abort();
            }
            received += rc as usize;
        }
        __stack_chk_guard.store(value, Ordering::Relaxed);
        core::arch::asm!("mov fs:[0x28], {}", in(reg) value, options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "x86_64"))]
    libc::abort(); // no validated host TLS layout for another architecture yet
}

// ---------------------------------------------------------------------------
// `AndroidRuntime` entry points
// ---------------------------------------------------------------------------

/// `AndroidRuntime::getJavaVM()`
///
/// The real implementation returns `gCurRuntime->mJavaVM`, and `gCurRuntime` is
/// installed by `app_process`, which PenguDroid deliberately does not run. Ask
/// the VM itself instead of dereferencing null.
#[no_mangle]
pub unsafe extern "C" fn _ZN7android14AndroidRuntime9getJavaVMEv() -> *mut c_void {
    created_java_vm()
}

/// `AndroidRuntime::getJNIEnv()`
///
/// Same story: the real one goes through `getJavaVM()`. Several framework
/// natives call it from destructors (e.g. `NativeDisplayEventReceiver`), where
/// there is no `JNIEnv` argument to fall back on.
///
/// A detached thread is attached on demand. On a device every thread that ends
/// up here was created with `canCallJava`, so `libutils` had already attached
/// it; that attaching code lives in `app_process`'s runtime, which PenguDroid
/// does not have, so a framework callback thread (MediaCodec's
/// `MediaCodec_loop`, which delivers `onInputBufferAvailable`) would otherwise
/// get a null env and fault on the first `CallVoidMethod`.
#[no_mangle]
pub unsafe extern "C" fn _ZN7android14AndroidRuntime9getJNIEnvEv() -> *mut c_void {
    let vm = created_java_vm();
    if vm.is_null() {
        return std::ptr::null_mut();
    }
    // `JavaVM` is a pointer to a table: 0-2 reserved, 3 DestroyJavaVM,
    // 4 AttachCurrentThread, 5 DetachCurrentThread, 6 GetEnv.
    let table = *(vm as *const *const *mut c_void);
    if table.is_null() {
        return std::ptr::null_mut();
    }
    let get_env: unsafe extern "C" fn(*mut c_void, *mut *mut c_void, i32) -> i32 =
        std::mem::transmute(*table.add(6));
    let mut env: *mut c_void = std::ptr::null_mut();
    if get_env(vm, &mut env, 0x0001_0004) == 0 {
        return env;
    }
    // Slot 4 is `AttachCurrentThread`. The thread stays attached for its whole
    // life, exactly like a Java thread: the callers here are framework native
    // threads that live as long as the object they serve.
    let attach: unsafe extern "C" fn(*mut c_void, *mut *mut c_void, *mut c_void) -> i32 =
        std::mem::transmute(*table.add(4));
    if attach(vm, &mut env, std::ptr::null_mut()) != 0 {
        return std::ptr::null_mut();
    }
    env
}

/// Publish this process's `JavaVM` into `android::AndroidRuntime::mJavaVM`.
///
/// `AndroidRuntime::getJavaVM()`/`getJNIEnv()` are exported and this shim
/// interposes them, but Android's build uses LTO, so several framework
/// translation units inline the accessor and read the *static member* directly
/// through the GOT. `NativeDisplayEventReceiver::dispatchVsync` is one of them:
/// it faults on a null `mJavaVM` on the very first vsync, which is exactly when
/// the first frame is produced.
///
/// On a device `app_process` sets this member. PenguDroid creates the VM itself,
/// so it has to fill the slot in.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_publish_java_vm() -> bool {
    let vm = created_java_vm();
    if vm.is_null() {
        return false;
    }
    let p = libc::dlsym(
        libc::RTLD_DEFAULT,
        b"_ZN7android14AndroidRuntime7mJavaVME\0".as_ptr() as *const c_char,
    );
    if p.is_null() {
        return false;
    }
    *(p as *mut *mut c_void) = vm;
    true
}

/// The process's `JavaVM`, via the JNI invocation API.
unsafe fn created_java_vm() -> *mut c_void {
    type GetCreatedJavaVMs = unsafe extern "C" fn(*mut *mut c_void, i32, *mut i32) -> i32;
    let Some(get_vms) = dlsym_next::<GetCreatedJavaVMs>(b"JNI_GetCreatedJavaVMs\0") else {
        return std::ptr::null_mut();
    };
    let mut vm: *mut c_void = std::ptr::null_mut();
    let mut count: i32 = 0;
    if get_vms(&mut vm, 1, &mut count) != 0 || count == 0 {
        return std::ptr::null_mut();
    }
    vm
}

/// `AndroidRuntime::setArgv0(proc_name, set_proc_name)`
///
/// On a device, `app_process` constructs an `AndroidRuntime` and publishes it
/// through `AndroidRuntime::getRuntime()`. PenguDroid hosts ART *without*
/// `app_process` (that is the entire point — no zygote, no boot), so
/// `getRuntime()` returns null. `Process.setArgV0`, which
/// `ActivityThread.main` calls before its main loop, passes that null pointer
/// here, and the function dereferences `this->mArgv0` (offset 0x38) and dies.
///
/// Setting the thread name is the only externally visible effect that remains
/// meaningful without an `AndroidRuntime` instance, so that is what we
/// reproduce. The call is reached through the PLT (`android_os_Process_
/// setArgV0` -> `setArgv0@plt`), so an `LD_PRELOAD` interposition takes effect.
#[no_mangle]
pub unsafe extern "C" fn _ZN7android14AndroidRuntime8setArgv0EPKcb(
    runtime: *mut c_void,
    proc_name: *const c_char,
    set_proc_name: bool,
) {
    if runtime.is_null() {
        if set_proc_name && !proc_name.is_null() {
            let bytes = CStr::from_ptr(proc_name).to_bytes();
            // Bionic keeps the *last* 15 bytes when the name is longer; the
            // kernel allows 15 bytes plus NUL.
            let tail = if bytes.len() > 15 {
                &bytes[bytes.len() - 15..]
            } else {
                bytes
            };
            if let Ok(name) = std::ffi::CString::new(tail) {
                libc::pthread_setname_np(libc::pthread_self(), name.as_ptr());
            }
        }
        return;
    }
    if std::env::var_os("PENGUDROID_TRACE_SETARGV0").is_some() {
        eprintln!("[pengudroid] AndroidRuntime::setArgv0 runtime={runtime:p}, proc_name={proc_name:p}, set_proc_name={set_proc_name}");
    }
    type SetArgv0 = unsafe extern "C" fn(*mut c_void, *const c_char, bool);
    if let Some(real) = dlsym_next::<SetArgv0>(b"_ZN7android14AndroidRuntime8setArgv0EPKcb\0") {
        real(runtime, proc_name, set_proc_name);
    }
    if std::env::var_os("PENGUDROID_TRACE_SETARGV0").is_some() {
        eprintln!("[pengudroid] AndroidRuntime::setArgv0 returned");
    }
}

// ---------------------------------------------------------------------------
// Signal API: Bionic layout on a glibc libc
// ---------------------------------------------------------------------------
//
// `sigset_t` and `struct sigaction` are *not* ABI compatible between Bionic and
// glibc:
//
// | type                  | Bionic (LP64) | glibc (x86-64) |
// |-----------------------|---------------|----------------|
// | `sigset_t`            | 8 bytes       | 128 bytes      |
// | `struct sigaction`    | 32 bytes      | 152 bytes      |
//
// Handing a Bionic 8-byte `sigset_t` to glibc's `sigfillset` writes 128 bytes,
// and letting glibc's `sigaction` fill in a Bionic 32-byte `struct sigaction`
// writes 152 bytes. Both are silent buffer overruns; the second one is what
// corrupted `art::gFaultManager` (whose `sigaction` sits at offset 0x30 of an
// 88-byte object), because libart's static initializer does
//
//     sigaction(SIGSEGV, nullptr, &gFaultManager.sa_);   // query the handler
//
// So every signal entry point a guest library can reach is interposed and
// translated here. The bit numbering is identical (signal `n` is bit `n - 1`),
// so the conversion is just a widening/narrowing of the bit set.

/// Bionic's `sigset_t` is pointer-sized: 64 bits on LP64 and 32 on ILP32.
pub type BionicSigset = usize;
pub type BionicSigset64 = u64;

/// Bionic's LP64 `struct sigaction`.
#[cfg(target_pointer_width = "64")]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BionicSigAction {
    pub sa_flags: c_int,
    pub _pad: c_int,
    pub sa_handler: usize,
    pub sa_mask: BionicSigset,
    pub sa_restorer: usize,
}

/// Bionic's ILP32 `struct sigaction`: handler, 32-bit mask, flags, restorer.
#[cfg(target_pointer_width = "32")]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BionicSigAction {
    pub sa_handler: usize,
    pub sa_mask: BionicSigset,
    pub sa_flags: c_int,
    pub sa_restorer: usize,
}

/// ILP32 sigaction64 moves flags/restorer before the 64-bit mask.
#[cfg(target_pointer_width = "32")]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BionicSigAction64 {
    pub sa_handler: usize,
    pub sa_flags: c_int,
    pub sa_restorer: usize,
    // ILP32 sigset64_t is unsigned long[2], so its alignment is four,
    // unlike Rust's u64 alignment on ARM.
    pub sa_mask: [u32; 2],
}

#[cfg(target_pointer_width = "64")]
pub type BionicSigAction64 = BionicSigAction;

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<BionicSigAction>() == 32);
#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(std::mem::size_of::<BionicSigAction>() == 16);
    assert!(std::mem::size_of::<BionicSigAction64>() == 20);
};
const _: () = assert!(std::mem::size_of::<libc::sigset_t>() == 128);

/// Widen a Bionic signal set to glibc's 1024-bit representation.
fn sigset_to_glibc(mask: BionicSigset) -> libc::sigset_t {
    let mut out: libc::sigset_t = unsafe { std::mem::zeroed() };
    unsafe {
        std::ptr::copy_nonoverlapping(
            &mask as *const BionicSigset as *const u8,
            &mut out as *mut libc::sigset_t as *mut u8,
            std::mem::size_of::<BionicSigset>(),
        );
    }
    out
}

fn sigset64_to_glibc(mask: BionicSigset64) -> libc::sigset_t {
    let mut out: libc::sigset_t = unsafe { std::mem::zeroed() };
    unsafe {
        std::ptr::copy_nonoverlapping(
            &mask as *const BionicSigset64 as *const u8,
            &mut out as *mut libc::sigset_t as *mut u8,
            std::mem::size_of::<BionicSigset64>(),
        );
    }
    out
}

/// Narrow glibc's signal set to Bionic's pointer-sized representation.
fn sigset_from_glibc(set: &libc::sigset_t) -> BionicSigset {
    unsafe { *(set as *const libc::sigset_t as *const BionicSigset) }
}

fn sigset64_from_glibc(set: &libc::sigset_t) -> BionicSigset64 {
    let mut out = 0u64;
    unsafe {
        std::ptr::copy_nonoverlapping(
            set as *const libc::sigset_t as *const u8,
            &mut out as *mut u64 as *mut u8,
            std::mem::size_of::<u64>(),
        );
    }
    out
}

/// Translate a Bionic `struct sigaction` into glibc's.
fn sigaction_to_glibc(a: &BionicSigAction) -> libc::sigaction {
    let mut out: libc::sigaction = unsafe { std::mem::zeroed() };
    out.sa_sigaction = a.sa_handler;
    out.sa_mask = sigset_to_glibc(a.sa_mask);
    out.sa_flags = a.sa_flags;
    out.sa_restorer =
        unsafe { std::mem::transmute::<usize, Option<extern "C" fn()>>(a.sa_restorer) };
    out
}

/// Translate a glibc `struct sigaction` back into Bionic's.
fn sigaction_from_glibc(g: &libc::sigaction) -> BionicSigAction {
    BionicSigAction {
        sa_handler: g.sa_sigaction,
        sa_mask: sigset_from_glibc(&g.sa_mask),
        sa_flags: g.sa_flags,
        #[cfg(target_pointer_width = "64")]
        _pad: 0,
        sa_restorer: unsafe {
            std::mem::transmute::<Option<extern "C" fn()>, usize>(g.sa_restorer)
        },
    }
}

type RealSigaction =
    unsafe extern "C" fn(c_int, *const libc::sigaction, *mut libc::sigaction) -> c_int;
type RealSigprocmask =
    unsafe extern "C" fn(c_int, *const libc::sigset_t, *mut libc::sigset_t) -> c_int;
type RealSigpending = unsafe extern "C" fn(*mut libc::sigset_t) -> c_int;
type RealSigsuspend = unsafe extern "C" fn(*const libc::sigset_t) -> c_int;
type RealSigwait = unsafe extern "C" fn(*const libc::sigset_t, *mut c_int) -> c_int;
type RealSigaltstack = unsafe extern "C" fn(*const libc::stack_t, *mut libc::stack_t) -> c_int;
type RealPpoll = unsafe extern "C" fn(
    *mut libc::pollfd,
    libc::nfds_t,
    *const libc::timespec,
    *const libc::sigset_t,
) -> c_int;

/// A native bridge signal callback. `NativeBridgeGetSignalHandler(sig)` returns
/// this function pointer — never a `struct sigaction` — and the callback returns
/// `true` when it consumed the fault. Guests need those callbacks installed:
/// without them the translator cannot resolve the page faults it uses for lazy
/// code translation, and ART's fault manager ends up handling them instead
/// (which looks like a silent crash).
type BridgeSignalHandler = unsafe extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) -> bool;

const BRIDGE_SIGNAL_SLOTS: usize = 65;

/// Callbacks are published before guest code can fault and are read without
/// locks from the signal handler itself.
static BRIDGE_CALLBACKS: [std::sync::atomic::AtomicUsize; BRIDGE_SIGNAL_SLOTS] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; BRIDGE_SIGNAL_SLOTS];
/// The `libc::sigaction` displaced by ours. It is boxed because a signal may
/// arrive while an installation is replaced, and deliberately never freed.
static BRIDGE_PREVIOUS: [std::sync::atomic::AtomicUsize; BRIDGE_SIGNAL_SLOTS] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; BRIDGE_SIGNAL_SLOTS];
/// `sigaction` resolved once at install time: resolving symbols inside a signal
/// handler is not async-signal-safe.
static BRIDGE_REAL_SIGACTION: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Install `callback` for `signum`, chaining to whatever handler ART (or the
/// application) had installed: the bridge callback runs first and a `false`
/// result forwards the fault instead of swallowing it.
///
/// The action is installed through the real `sigaction` (`dlsym(RTLD_NEXT)`),
/// never through our own interposed Bionic-layout one. Repeated installation
/// only replaces the callback; it never forwards our own action to itself.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_install_bridge_handler(
    signum: c_int,
    callback: Option<BridgeSignalHandler>,
) -> c_int {
    use std::sync::atomic::Ordering;
    let Some(callback) = callback else {
        return -1;
    };
    if signum <= 0 || signum as usize >= BRIDGE_SIGNAL_SLOTS {
        return -1;
    }
    let slot = signum as usize;
    let Some(real) = dlsym_next::<RealSigaction>(b"sigaction\0") else {
        return -1;
    };
    BRIDGE_REAL_SIGACTION.store(real as usize, Ordering::Release);
    if BRIDGE_PREVIOUS[slot].load(Ordering::Acquire) == 0 {
        let handler: unsafe extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) =
            bridge_chain_handler;
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        libc::sigemptyset(&mut action.sa_mask);
        let mut previous: libc::sigaction = std::mem::zeroed();
        if real(signum, &action, &mut previous) != 0 {
            return -1;
        }
        BRIDGE_PREVIOUS[slot].store(
            Box::into_raw(Box::new(previous)) as usize,
            Ordering::Release,
        );
    }
    BRIDGE_CALLBACKS[slot].store(callback as usize, Ordering::Release);
    0
}

unsafe extern "C" fn bridge_chain_handler(
    signum: c_int,
    info: *mut libc::siginfo_t,
    context: *mut c_void,
) {
    use std::sync::atomic::Ordering;
    if signum <= 0 || signum as usize >= BRIDGE_SIGNAL_SLOTS {
        return;
    }
    let slot = signum as usize;
    let callback = BRIDGE_CALLBACKS[slot].load(Ordering::Acquire);
    if callback != 0 {
        let callback: BridgeSignalHandler = std::mem::transmute(callback);
        if callback(signum, info, context) {
            return;
        }
    }
    forward_previous_bridge_handler(slot, signum, info, context);
}

unsafe fn forward_previous_bridge_handler(
    slot: usize,
    signum: c_int,
    info: *mut libc::siginfo_t,
    context: *mut c_void,
) {
    use std::sync::atomic::Ordering;
    let previous = BRIDGE_PREVIOUS[slot].load(Ordering::Acquire) as *const libc::sigaction;
    if !previous.is_null() {
        let action = &*previous;
        if action.sa_sigaction == libc::SIG_IGN {
            return;
        }
        if action.sa_sigaction != libc::SIG_DFL && action.sa_sigaction != libc::SIG_ERR {
            if action.sa_flags & libc::SA_SIGINFO != 0 {
                let handler: unsafe extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) =
                    std::mem::transmute(action.sa_sigaction);
                handler(signum, info, context);
            } else {
                let handler: unsafe extern "C" fn(c_int) = std::mem::transmute(action.sa_sigaction);
                handler(signum);
            }
            return;
        }
    }
    // No usable previous handler: restore the default disposition and re-raise,
    // so the process gets exactly the termination/core semantics it would have
    // had without this chain.
    let real = BRIDGE_REAL_SIGACTION.load(Ordering::Acquire);
    if real != 0 {
        let real: RealSigaction = std::mem::transmute(real);
        let mut default: libc::sigaction = std::mem::zeroed();
        default.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&mut default.sa_mask);
        real(signum, &default, std::ptr::null_mut());
    }
    libc::raise(signum);
}

/// `sigemptyset(set)`.
#[no_mangle]
pub unsafe extern "C" fn sigemptyset(set: *mut BionicSigset) -> c_int {
    if set.is_null() {
        return -1;
    }
    *set = 0;
    0
}

/// `sigfillset(set)` — every one of the 64 signals.
#[no_mangle]
pub unsafe extern "C" fn sigfillset(set: *mut BionicSigset) -> c_int {
    if set.is_null() {
        return -1;
    }
    *set = usize::MAX;
    0
}

/// `sigaddset(set, signum)`.
#[no_mangle]
pub unsafe extern "C" fn sigaddset(set: *mut BionicSigset, signum: c_int) -> c_int {
    if set.is_null() || !(1..=64).contains(&signum) {
        return -1;
    }
    *set |= 1usize << (signum - 1);
    0
}

// The x86_64 Bionic sigsetjmp/jump pair is assembled by build.rs from
// src/jump.rs, into the cdylib only. Never forward an 88-byte Bionic jump
// buffer to glibc's __sigsetjmp; host __sigsetjmp itself stays uninterposed.

/// `sigdelset(set, signum)`.
#[no_mangle]
pub unsafe extern "C" fn sigdelset(set: *mut BionicSigset, signum: c_int) -> c_int {
    if set.is_null() || !(1..=64).contains(&signum) {
        return -1;
    }
    *set &= !(1usize << (signum - 1));
    0
}

/// `sigismember(set, signum)`.
#[no_mangle]
pub unsafe extern "C" fn sigismember(set: *const BionicSigset, signum: c_int) -> c_int {
    if set.is_null() || !(1..=64).contains(&signum) {
        return -1;
    }
    ((*set >> (signum - 1)) & 1) as c_int
}

/// `sigaction(signum, act, oldact)` — Bionic `struct sigaction` in and out.
#[no_mangle]
pub unsafe extern "C" fn sigaction(
    signum: c_int,
    act: *const BionicSigAction,
    oldact: *mut BionicSigAction,
) -> c_int {
    let Some(real) = dlsym_next::<RealSigaction>(b"sigaction\0") else {
        return -1;
    };
    let gact = if act.is_null() {
        None
    } else {
        Some(sigaction_to_glibc(&*act))
    };
    #[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
    if let Some(action) = &gact {
        pthread_sync::suspend_signal::prepare_guest_handler(signum, action);
    }
    let mut gold: libc::sigaction = std::mem::zeroed();
    let rc = install_user_handler(
        real,
        signum,
        gact.as_ref().map_or(std::ptr::null(), |a| a as *const _),
        if oldact.is_null() {
            std::ptr::null_mut()
        } else {
            &mut gold
        },
    );
    if rc == 0 && !oldact.is_null() {
        *oldact = sigaction_from_glibc(&gold);
    }
    if rc == 0
        && gact.is_some()
        && (std::env::var_os("PENGUDROID_DUMP_BEFORE_ART").is_some()
            || std::env::var_os("PENGUDROID_ART_JIT").is_some())
    {
        if let Some(index) = CRASH_SIGNALS.iter().position(|&s| s == signum) {
            let replacement = gact.unwrap();
            if replacement.sa_sigaction != pengudroid_fault_handler as usize {
                SAVED_HANDLERS[index] = SavedHandler {
                    action: replacement.sa_sigaction,
                    flags: replacement.sa_flags,
                };
                let mut ours: libc::sigaction = std::mem::zeroed();
                ours.sa_sigaction = pengudroid_fault_handler as usize;
                ours.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                libc::sigemptyset(&mut ours.sa_mask);
                install_user_handler(real, signum, &ours, std::ptr::null_mut());
            }
        }
    }
    rc
}

/// `sigprocmask(how, set, oldset)`.
#[no_mangle]
pub unsafe extern "C" fn sigprocmask(
    how: c_int,
    set: *const BionicSigset,
    oldset: *mut BionicSigset,
) -> c_int {
    let Some(real) = dlsym_next::<RealSigprocmask>(b"sigprocmask\0") else {
        return -1;
    };
    let gset = if set.is_null() {
        None
    } else {
        Some(sigset_to_glibc(*set))
    };
    let mut gold: libc::sigset_t = std::mem::zeroed();
    let rc = real(
        how,
        gset.as_ref().map_or(std::ptr::null(), |s| s as *const _),
        if oldset.is_null() {
            std::ptr::null_mut()
        } else {
            &mut gold
        },
    );
    if rc == 0 && !oldset.is_null() {
        *oldset = sigset_from_glibc(&gold);
    }
    rc
}

/// `pthread_sigmask(how, set, oldset)`.
#[no_mangle]
pub unsafe extern "C" fn pthread_sigmask(
    how: c_int,
    set: *const BionicSigset,
    oldset: *mut BionicSigset,
) -> c_int {
    let Some(real) = dlsym_next::<RealSigprocmask>(b"pthread_sigmask\0") else {
        return -1;
    };
    let gset = if set.is_null() {
        None
    } else {
        Some(sigset_to_glibc(*set))
    };
    let mut gold: libc::sigset_t = std::mem::zeroed();
    let rc = real(
        how,
        gset.as_ref().map_or(std::ptr::null(), |s| s as *const _),
        if oldset.is_null() {
            std::ptr::null_mut()
        } else {
            &mut gold
        },
    );
    if rc == 0 && !oldset.is_null() {
        *oldset = sigset_from_glibc(&gold);
    }
    rc
}

/// `sigpending(set)`.
#[no_mangle]
pub unsafe extern "C" fn sigpending(set: *mut BionicSigset) -> c_int {
    let Some(real) = dlsym_next::<RealSigpending>(b"sigpending\0") else {
        return -1;
    };
    let mut gold: libc::sigset_t = std::mem::zeroed();
    let rc = real(&mut gold);
    if rc == 0 && !set.is_null() {
        *set = sigset_from_glibc(&gold);
    }
    rc
}

/// `sigsuspend(set)`.
#[no_mangle]
pub unsafe extern "C" fn sigsuspend(set: *const BionicSigset) -> c_int {
    let Some(real) = dlsym_next::<RealSigsuspend>(b"sigsuspend\0") else {
        return -1;
    };
    let gset = if set.is_null() {
        None
    } else {
        Some(sigset_to_glibc(*set))
    };
    real(gset.as_ref().map_or(std::ptr::null(), |s| s as *const _))
}

/// `sigwait(set, sig)`.
#[no_mangle]
pub unsafe extern "C" fn sigwait(set: *const BionicSigset, sig: *mut c_int) -> c_int {
    let Some(real) = dlsym_next::<RealSigwait>(b"sigwait\0") else {
        return -1;
    };
    let gset = if set.is_null() {
        None
    } else {
        Some(sigset_to_glibc(*set))
    };
    real(
        gset.as_ref().map_or(std::ptr::null(), |s| s as *const _),
        sig,
    )
}

/// LP64 Bionic and glibc use the Linux siginfo and timespec layouts here;
/// signal masks still require widening from 8 to 128 bytes.
#[no_mangle]
pub unsafe extern "C" fn sigtimedwait(
    set: *const BionicSigset,
    info: *mut libc::siginfo_t,
    timeout: *const libc::timespec,
) -> c_int {
    type Real = unsafe extern "C" fn(
        *const libc::sigset_t,
        *mut libc::siginfo_t,
        *const libc::timespec,
    ) -> c_int;
    let Some(real) = dlsym_next::<Real>(b"sigtimedwait\0") else {
        *libc::__errno_location() = libc::ENOSYS;
        return -1;
    };
    let mask = set.as_ref().map(|mask| sigset_to_glibc(*mask));
    real(mask.as_ref().map_or(std::ptr::null(), |m| m), info, timeout)
}

#[no_mangle]
pub unsafe extern "C" fn sigwaitinfo(
    set: *const BionicSigset,
    info: *mut libc::siginfo_t,
) -> c_int {
    sigtimedwait(set, info, std::ptr::null())
}

#[no_mangle]
pub unsafe extern "C" fn sigtimedwait64(
    set: *const BionicSigset,
    info: *mut libc::siginfo_t,
    timeout: *const libc::timespec,
) -> c_int {
    sigtimedwait(set, info, timeout)
}

#[no_mangle]
pub unsafe extern "C" fn sigwaitinfo64(
    set: *const BionicSigset,
    info: *mut libc::siginfo_t,
) -> c_int {
    sigwaitinfo(set, info)
}

/// `sigaltstack(ss, old_ss)` — `stack_t` has the same layout in both libcs.
#[no_mangle]
pub unsafe extern "C" fn sigaltstack(
    ss: *const libc::stack_t,
    old_ss: *mut libc::stack_t,
) -> c_int {
    match dlsym_next::<RealSigaltstack>(b"sigaltstack\0") {
        Some(real) => real(ss, old_ss),
        None => -1,
    }
}

/// `ppoll(fds, nfds, timeout, sigmask)`.
#[no_mangle]
pub unsafe extern "C" fn ppoll(
    fds: *mut libc::pollfd,
    nfds: libc::nfds_t,
    timeout: *const libc::timespec,
    sigmask: *const BionicSigset,
) -> c_int {
    let Some(real) = dlsym_next::<RealPpoll>(b"ppoll\0") else {
        return -1;
    };
    let gmask = if sigmask.is_null() {
        None
    } else {
        Some(sigset_to_glibc(*sigmask))
    };
    real(
        fds,
        nfds,
        timeout,
        gmask.as_ref().map_or(std::ptr::null(), |s| s as *const _),
    )
}

/// `sigemptyset64(set)` — Bionic's always-64-bit signal-set variant.
#[no_mangle]
pub unsafe extern "C" fn sigemptyset64(set: *mut BionicSigset64) -> c_int {
    if set.is_null() {
        return -1;
    }
    *set = 0;
    0
}

#[no_mangle]
pub unsafe extern "C" fn sigfillset64(set: *mut BionicSigset64) -> c_int {
    if set.is_null() {
        return -1;
    }
    *set = u64::MAX;
    0
}

#[no_mangle]
pub unsafe extern "C" fn sigaddset64(set: *mut BionicSigset64, signum: c_int) -> c_int {
    if set.is_null() || !(1..=64).contains(&signum) {
        return -1;
    }
    *set |= 1u64 << (signum - 1);
    0
}

#[no_mangle]
pub unsafe extern "C" fn sigdelset64(set: *mut BionicSigset64, signum: c_int) -> c_int {
    if set.is_null() || !(1..=64).contains(&signum) {
        return -1;
    }
    *set &= !(1u64 << (signum - 1));
    0
}

#[no_mangle]
pub unsafe extern "C" fn sigismember64(set: *const BionicSigset64, signum: c_int) -> c_int {
    if set.is_null() || !(1..=64).contains(&signum) {
        return -1;
    }
    ((*set >> (signum - 1)) & 1) as c_int
}

#[no_mangle]
pub unsafe extern "C" fn sigprocmask64(
    how: c_int,
    set: *const BionicSigset64,
    oldset: *mut BionicSigset64,
) -> c_int {
    let Some(real) = dlsym_next::<RealSigprocmask>(b"sigprocmask\0") else {
        return -1;
    };
    let gset = if set.is_null() {
        None
    } else {
        Some(sigset64_to_glibc(*set))
    };
    let mut gold: libc::sigset_t = std::mem::zeroed();
    let rc = real(
        how,
        gset.as_ref().map_or(std::ptr::null(), |s| s as *const _),
        if oldset.is_null() {
            std::ptr::null_mut()
        } else {
            &mut gold
        },
    );
    if rc == 0 && !oldset.is_null() {
        *oldset = sigset64_from_glibc(&gold);
    }
    rc
}

#[no_mangle]
pub unsafe extern "C" fn pthread_sigmask64(
    how: c_int,
    set: *const BionicSigset64,
    oldset: *mut BionicSigset64,
) -> c_int {
    let Some(real) = dlsym_next::<RealSigprocmask>(b"pthread_sigmask\0") else {
        return -1;
    };
    let gset = if set.is_null() {
        None
    } else {
        Some(sigset64_to_glibc(*set))
    };
    let mut gold: libc::sigset_t = std::mem::zeroed();
    let rc = real(
        how,
        gset.as_ref().map_or(std::ptr::null(), |s| s as *const _),
        if oldset.is_null() {
            std::ptr::null_mut()
        } else {
            &mut gold
        },
    );
    if rc == 0 && !oldset.is_null() {
        *oldset = sigset64_from_glibc(&gold);
    }
    rc
}

#[no_mangle]
pub unsafe extern "C" fn sigpending64(set: *mut BionicSigset64) -> c_int {
    let Some(real) = dlsym_next::<RealSigpending>(b"sigpending\0") else {
        return -1;
    };
    let mut gold: libc::sigset_t = std::mem::zeroed();
    let rc = real(&mut gold);
    if rc == 0 && !set.is_null() {
        *set = sigset64_from_glibc(&gold);
    }
    rc
}

#[no_mangle]
pub unsafe extern "C" fn sigsuspend64(set: *const BionicSigset64) -> c_int {
    let Some(real) = dlsym_next::<RealSigsuspend>(b"sigsuspend\0") else {
        return -1;
    };
    let gset = if set.is_null() {
        None
    } else {
        Some(sigset64_to_glibc(*set))
    };
    real(gset.as_ref().map_or(std::ptr::null(), |s| s as *const _))
}

#[no_mangle]
pub unsafe extern "C" fn sigwait64(set: *const BionicSigset64, sig: *mut c_int) -> c_int {
    let Some(real) = dlsym_next::<RealSigwait>(b"sigwait\0") else {
        return -1;
    };
    let gset = if set.is_null() {
        None
    } else {
        Some(sigset64_to_glibc(*set))
    };
    real(
        gset.as_ref().map_or(std::ptr::null(), |s| s as *const _),
        sig,
    )
}

#[cfg(target_pointer_width = "64")]
#[no_mangle]
pub unsafe extern "C" fn sigaction64(
    signum: c_int,
    act: *const BionicSigAction64,
    oldact: *mut BionicSigAction64,
) -> c_int {
    sigaction(signum, act, oldact)
}

#[cfg(target_pointer_width = "32")]
#[no_mangle]
pub unsafe extern "C" fn sigaction64(
    signum: c_int,
    act: *const BionicSigAction64,
    oldact: *mut BionicSigAction64,
) -> c_int {
    let Some(real) = dlsym_next::<RealSigaction>(b"sigaction\0") else {
        return -1;
    };
    let gact = if act.is_null() {
        None
    } else {
        let a = &*act;
        let mut out: libc::sigaction = std::mem::zeroed();
        out.sa_sigaction = a.sa_handler;
        out.sa_mask = sigset64_to_glibc(a.sa_mask[0] as u64 | ((a.sa_mask[1] as u64) << 32));
        out.sa_flags = a.sa_flags;
        out.sa_restorer = std::mem::transmute::<usize, Option<extern "C" fn()>>(a.sa_restorer);
        Some(out)
    };
    #[cfg(any(target_arch = "arm", test))]
    if let Some(action) = &gact {
        pthread_sync::suspend_signal::prepare_guest_handler(signum, action);
    }
    let mut gold: libc::sigaction = std::mem::zeroed();
    let rc = real(
        signum,
        gact.as_ref().map_or(std::ptr::null(), |a| a as *const _),
        if oldact.is_null() {
            std::ptr::null_mut()
        } else {
            &mut gold
        },
    );
    if rc == 0 && !oldact.is_null() {
        *oldact = BionicSigAction64 {
            sa_handler: gold.sa_sigaction,
            sa_flags: gold.sa_flags,
            sa_restorer: std::mem::transmute::<Option<extern "C" fn()>, usize>(gold.sa_restorer),
            sa_mask: {
                let mask = sigset64_from_glibc(&gold.sa_mask);
                [mask as u32, (mask >> 32) as u32]
            },
        };
    }
    rc
}

// ---------------------------------------------------------------------------
// pthread helpers
// ---------------------------------------------------------------------------

/// `pthread_gettid_np(thread)` — Bionic's accessor for a thread's kernel TID.
///
/// A translated guest record carries its own TID. Native guests have host
/// pthread handles. Aurora's glibc predates pthread_gettid_np, but NPTL
/// exposes a live thread's kernel TID in its Linux CPU clock ID.
#[cfg_attr(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64")), export_name = "__pengudroid_pthread_gettid_np")]
#[cfg_attr(not(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64"))), no_mangle)]
pub unsafe extern "C" fn pthread_gettid_np(thread: libc::pthread_t) -> libc::pid_t {
    #[cfg(all(
        target_os = "linux",
        target_env = "gnu",
        target_arch = "x86_64",
        target_pointer_width = "64"
    ))]
    if let Some(tid) = bridge_tls::guest_record_tid(thread as usize) {
        return tid;
    }
    if thread == libc::pthread_self() {
        return libc::gettid();
    }
    let mut clock = 0;
    if thread == 0 || libc::pthread_getcpuclockid(thread, &mut clock) != 0 {
        return -1;
    }
    thread_clock_tid(clock).unwrap_or(-1)
}

/// Invert Linux MAKE_THREAD_CPUCLOCK(tid, CPUCLOCK_SCHED). clockid_t is
/// signed 32-bit on both ARM ABIs, independent of pthread_t's width. Do not
/// interpret a process clock, a fixed POSIX clock or a dead thread as a TID.
fn thread_clock_tid(clock: libc::clockid_t) -> Option<libc::pid_t> {
    const THREAD_SCHED: i32 = 4 | 2;
    let tid = !(clock >> 3);
    (clock & 7 == THREAD_SCHED && tid > 0).then_some(tid)
}

#[cfg(test)]
mod thread_id_tests {
    use super::*;

    #[test]
    fn only_live_thread_sched_clocks_encode_a_tid() {
        assert_eq!(thread_clock_tid(-10), Some(1));
        assert_eq!(thread_clock_tid((!12345 << 3) | 6), Some(12345));
        for other in [libc::CLOCK_THREAD_CPUTIME_ID, libc::CLOCK_REALTIME, -2, -14, -11, 6] {
            assert_eq!(thread_clock_tid(other), None);
        }
    }

    #[test]
    fn worker_can_query_its_parent_tid() {
        let parent = unsafe { libc::pthread_self() };
        let expected = unsafe { libc::gettid() };
        std::thread::spawn(move || unsafe {
            assert_ne!(libc::gettid(), expected);
            assert_eq!(pthread_gettid_np(libc::pthread_self()), libc::gettid());
            assert_eq!(pthread_gettid_np(parent), expected);
        }).join().unwrap();
    }
}

#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    target_arch = "x86_64",
    target_pointer_width = "64"
))]
fn host_pthread_handle(handle: libc::pthread_t) -> libc::pthread_t {
    bridge_tls::host_handle(handle as usize) as libc::pthread_t
}

// Native AArch64 guests use real host pthread handles. Digitalis' synthetic
// Bionic TLS records are an x86_64-host-only mechanism.
#[cfg(not(all(
    target_os = "linux",
    target_env = "gnu",
    target_arch = "x86_64",
    target_pointer_width = "64"
)))]
fn host_pthread_handle(handle: libc::pthread_t) -> libc::pthread_t {
    handle
}

// A translated ARM64 thread's `pthread_self()` is a synthetic Bionic record
// (see bridge_tls), but every call below is served by glibc, which reads its
// argument as its own TCB. Genshin Impact's worker threads begin with
// `pthread_detach(pthread_self())`; glibc then followed garbage into
// `__nptl_deallocate_stack` and the process died. Each wrapper maps a guest
// record to the host thread it stands for and passes anything else through,
// so host callers are unaffected.
macro_rules! host_pthread_call {
    ($name:ident, $symbol:literal, ($($arg:ident: $ty:ty),*) -> $ret:ty) => {
        #[no_mangle]
        pub unsafe extern "C" fn $name(thread: libc::pthread_t $(, $arg: $ty)*) -> $ret {
            type Next = unsafe extern "C" fn(libc::pthread_t $(, $ty)*) -> $ret;
            static NEXT: OnceLock<Option<Next>> = OnceLock::new();
            let Some(next) = *NEXT.get_or_init(|| dlsym_next($symbol)) else { return libc::ENOSYS as $ret };
            next(host_pthread_handle(thread) $(, $arg)*)
        }
    };
}
host_pthread_call!(pthread_detach, b"pthread_detach\0", () -> c_int);
host_pthread_call!(pthread_join, b"pthread_join\0", (retval: *mut *mut c_void) -> c_int);
#[no_mangle]
pub unsafe extern "C" fn pthread_kill(thread: libc::pthread_t, signal: c_int) -> c_int {
    type Next = unsafe extern "C" fn(libc::pthread_t, c_int) -> c_int;
    static NEXT: OnceLock<Option<Next>> = OnceLock::new();
    let Some(next) = *NEXT.get_or_init(|| dlsym_next(b"pthread_kill\0")) else {
        return libc::ENOSYS;
    };
    #[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
    let trace = signal == libc::SIGPWR && pthread_sync::wait_trace::signal_begin();
    let rc = unsafe { next(host_pthread_handle(thread), signal) };
    #[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
    if trace {
        pthread_sync::wait_trace::signal_end(rc);
    }
    rc
}

/// Bionic and glibc use the same callback signatures for pthread_atfork.
/// Forward registrations instead of leaving Android native libraries with an
/// unresolved symbol; callbacks execute only if the hosted process forks.
#[no_mangle]
pub unsafe extern "C" fn pthread_atfork(
    prepare: Option<unsafe extern "C" fn()>,
    parent: Option<unsafe extern "C" fn()>,
    child: Option<unsafe extern "C" fn()>,
) -> c_int {
    type Next = unsafe extern "C" fn(
        Option<unsafe extern "C" fn()>,
        Option<unsafe extern "C" fn()>,
        Option<unsafe extern "C" fn()>,
    ) -> c_int;
    static NEXT: OnceLock<Option<Next>> = OnceLock::new();
    let Some(next) = *NEXT.get_or_init(|| dlsym_next(b"pthread_atfork\0")) else {
        return libc::ENOSYS;
    };
    next(prepare, parent, child)
}

#[cfg(target_pointer_width = "64")]
#[repr(C)]
struct BionicPthreadAttr {
    flags: u32,
    _pad: u32,
    stack_base: *mut c_void,
    stack_size: usize,
    guard_size: usize,
    sched_policy: c_int,
    sched_priority: c_int,
    _reserved: [u8; 16],
}

#[cfg(target_pointer_width = "32")]
#[repr(C)]
struct BionicPthreadAttr {
    flags: u32,
    stack_base: *mut c_void,
    stack_size: usize,
    guard_size: usize,
    sched_policy: c_int,
    sched_priority: c_int,
}

#[cfg(target_pointer_width = "64")]
const BIONIC_PTHREAD_ATTR_SIZE: usize = 56;
#[cfg(target_pointer_width = "32")]
const BIONIC_PTHREAD_ATTR_SIZE: usize = 24;
const _: () = assert!(std::mem::size_of::<BionicPthreadAttr>() == BIONIC_PTHREAD_ATTR_SIZE);

/// `pthread_getattr_np(thread, attr)` with an explicit Bionic layout.
///
/// Bionic's 56-byte attribute is smaller than glibc's 64-byte one. Never let
/// glibc write its struct into the guest allocation: query each field instead.
#[no_mangle]
pub unsafe extern "C" fn pthread_getattr_np(
    thread: libc::pthread_t,
    attr: *mut BionicPthreadAttr,
) -> c_int {
    if attr.is_null() {
        return libc::EINVAL;
    }
    type GetAttr = unsafe extern "C" fn(libc::pthread_t, *mut libc::pthread_attr_t) -> c_int;
    let Some(real) = dlsym_next::<GetAttr>(b"pthread_getattr_np\0") else {
        return libc::ENOSYS;
    };
    let mut host: libc::pthread_attr_t = std::mem::zeroed();
    let rc = real(host_pthread_handle(thread), &mut host);
    if rc != 0 {
        return rc;
    }
    let out = &mut *attr;
    std::ptr::write_bytes(out, 0, 1);
    // Query the public glibc accessors instead of copying its private object.
    // Bionic's ILP32 attribute is 24 bytes and LP64 is 56; neither is a safe
    // destination for glibc's architecture-specific pthread_attr_t.
    type GetDetach = unsafe extern "C" fn(*const libc::pthread_attr_t, *mut c_int) -> c_int;
    let Some(get_detach) = (unsafe { dlsym_next::<GetDetach>(b"pthread_attr_getdetachstate\0") })
    else {
        return libc::ENOSYS;
    };
    type GetStack =
        unsafe extern "C" fn(*const libc::pthread_attr_t, *mut *mut c_void, *mut usize) -> c_int;
    type GetSize = unsafe extern "C" fn(*const libc::pthread_attr_t, *mut usize) -> c_int;
    type GetPolicy = unsafe extern "C" fn(*const libc::pthread_attr_t, *mut c_int) -> c_int;
    type GetParam =
        unsafe extern "C" fn(*const libc::pthread_attr_t, *mut libc::sched_param) -> c_int;
    let Some(get_stack) = dlsym_next::<GetStack>(b"pthread_attr_getstack\0") else {
        return libc::ENOSYS;
    };
    let Some(get_guard) = dlsym_next::<GetSize>(b"pthread_attr_getguardsize\0") else {
        return libc::ENOSYS;
    };
    let Some(get_policy) = dlsym_next::<GetPolicy>(b"pthread_attr_getschedpolicy\0") else {
        return libc::ENOSYS;
    };
    let Some(get_param) = dlsym_next::<GetParam>(b"pthread_attr_getschedparam\0") else {
        return libc::ENOSYS;
    };
    let mut detached = 0;
    let mut stack = std::ptr::null_mut();
    let mut stack_size = 0usize;
    let mut guard_size = 0usize;
    let mut policy = 0;
    let mut sched: libc::sched_param = std::mem::zeroed();
    if get_detach(&host, &mut detached) != 0
        || get_stack(&host, &mut stack, &mut stack_size) != 0
        || get_guard(&host, &mut guard_size) != 0
        || get_policy(&host, &mut policy) != 0
        || get_param(&host, &mut sched) != 0
    {
        if let Some(destroy) = dlsym_next::<unsafe extern "C" fn(*mut libc::pthread_attr_t) -> c_int>(
            b"pthread_attr_destroy\0",
        ) {
            destroy(&mut host);
        }
        return libc::EINVAL;
    }
    out.flags = (detached == libc::PTHREAD_CREATE_DETACHED) as u32;
    out.stack_base = stack;
    out.stack_size = stack_size;
    // ART adds this value to its own reserved stack region. Returning the
    // host's MiB-sized guard makes GetStackEnd exceed the current frame and
    // aborts RenderThread in FindStackTop. Keep only the Bionic page guard;
    // the host continues to enforce its real guard independently.
    out.guard_size = guard_size.min(4096);
    out.sched_policy = policy;
    out.sched_priority = sched.sched_priority;
    if let Some(destroy) = dlsym_next::<unsafe extern "C" fn(*mut libc::pthread_attr_t) -> c_int>(
        b"pthread_attr_destroy\0",
    ) {
        destroy(&mut host);
    }
    if std::env::var_os("PENGUDROID_TRACE_PTHREAD_ATTR").is_some() {
        eprintln!("[pengudroid] pthread_getattr_np: stack={:?} size={} guard={} policy={} priority={} flags={:#x}",
            out.stack_base, out.stack_size, out.guard_size, out.sched_policy, out.sched_priority, out.flags);
    }
    0
}

#[cfg(target_arch = "arm")]
#[cfg_attr(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64")), export_name = "__pengudroid_dl_unwind_find_exidx")]
#[cfg_attr(not(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64"))), no_mangle)]
pub unsafe extern "C" fn dl_unwind_find_exidx(pc: *mut c_void, count: *mut c_int) -> *mut c_void {
    #[cfg(feature = "memdl")]
    if let Some(table) = memdl::find_exidx(pc, count) {
        return table;
    }
    type Real = unsafe extern "C" fn(*mut c_void, *mut c_int) -> *mut c_void;
    static NEXT: OnceLock<Option<Real>> = OnceLock::new();
    match NEXT.get_or_init(|| dlsym_next(b"__gnu_Unwind_Find_exidx\0")) {
        Some(real) => real(pc, count),
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn real_pthread_attr_getstack(
    attr: *const BionicPthreadAttr,
    stack_base: *mut *mut c_void,
    stack_size: *mut usize,
) -> c_int {
    pthread_attr_getstack(attr, stack_base, stack_size)
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_getstack(
    attr: *const BionicPthreadAttr,
    stack_base: *mut *mut c_void,
    stack_size: *mut usize,
) -> c_int {
    *stack_base = (*attr).stack_base;
    *stack_size = (*attr).stack_size;
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_getstacksize(
    attr: *const BionicPthreadAttr,
    stack_size: *mut usize,
) -> c_int {
    *stack_size = (*attr).stack_size;
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_setstacksize(
    attr: *mut BionicPthreadAttr,
    stack_size: usize,
) -> c_int {
    if stack_size < 16 * 1024 {
        return libc::EINVAL;
    }
    (*attr).stack_size = stack_size;
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_setstack(
    attr: *mut BionicPthreadAttr,
    stack_base: *mut c_void,
    stack_size: usize,
) -> c_int {
    if stack_size < 16 * 1024 || stack_size & 4095 != 0 || stack_base as usize & 4095 != 0 {
        return libc::EINVAL;
    }
    (*attr).stack_base = stack_base;
    (*attr).stack_size = stack_size;
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_getguardsize(
    attr: *const BionicPthreadAttr,
    guard_size: *mut usize,
) -> c_int {
    *guard_size = (*attr).guard_size;
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_setguardsize(
    attr: *mut BionicPthreadAttr,
    guard_size: usize,
) -> c_int {
    (*attr).guard_size = guard_size;
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_getdetachstate(
    attr: *const BionicPthreadAttr,
    state: *mut c_int,
) -> c_int {
    *state = if (*attr).flags & 1 != 0 {
        libc::PTHREAD_CREATE_DETACHED
    } else {
        libc::PTHREAD_CREATE_JOINABLE
    };
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_setdetachstate(
    attr: *mut BionicPthreadAttr,
    state: c_int,
) -> c_int {
    match state {
        libc::PTHREAD_CREATE_DETACHED => (*attr).flags |= 1,
        libc::PTHREAD_CREATE_JOINABLE => (*attr).flags &= !1,
        _ => return libc::EINVAL,
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_getschedpolicy(
    attr: *const BionicPthreadAttr,
    policy: *mut c_int,
) -> c_int {
    *policy = (*attr).sched_policy;
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_setschedpolicy(
    attr: *mut BionicPthreadAttr,
    policy: c_int,
) -> c_int {
    (*attr).sched_policy = policy;
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_getschedparam(
    attr: *const BionicPthreadAttr,
    param: *mut libc::sched_param,
) -> c_int {
    (*param).sched_priority = (*attr).sched_priority;
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_setschedparam(
    attr: *mut BionicPthreadAttr,
    param: *const libc::sched_param,
) -> c_int {
    (*attr).sched_priority = (*param).sched_priority;
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_getinheritsched(
    attr: *const BionicPthreadAttr,
    flag: *mut c_int,
) -> c_int {
    *flag = if (*attr).flags & 4 != 0 {
        libc::PTHREAD_INHERIT_SCHED
    } else if (*attr).flags & 8 != 0 || (*attr).sched_policy != libc::SCHED_OTHER {
        libc::PTHREAD_EXPLICIT_SCHED
    } else {
        libc::PTHREAD_INHERIT_SCHED
    };
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_setinheritsched(
    attr: *mut BionicPthreadAttr,
    flag: c_int,
) -> c_int {
    match flag {
        libc::PTHREAD_EXPLICIT_SCHED => {
            (*attr).flags = ((*attr).flags & !4) | 8;
        }
        libc::PTHREAD_INHERIT_SCHED => {
            (*attr).flags = ((*attr).flags & !8) | 4;
        }
        _ => return libc::EINVAL,
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_getscope(
    _attr: *const BionicPthreadAttr,
    scope: *mut c_int,
) -> c_int {
    *scope = 0; // PTHREAD_SCOPE_SYSTEM
    0
}

#[no_mangle]
pub unsafe extern "C" fn pthread_attr_setscope(
    _attr: *mut BionicPthreadAttr,
    scope: c_int,
) -> c_int {
    match scope {
        0 => 0,             // PTHREAD_SCOPE_SYSTEM
        1 => libc::ENOTSUP, // PTHREAD_SCOPE_PROCESS
        _ => libc::EINVAL,
    }
}

#[no_mangle]
pub unsafe extern "C" fn pthread_setname_np(thread: libc::pthread_t, name: *const c_char) -> c_int {
    type Next = unsafe extern "C" fn(libc::pthread_t, *const c_char) -> c_int;
    static NEXT: OnceLock<Option<Next>> = OnceLock::new();
    let Some(next) = *NEXT.get_or_init(|| dlsym_next(b"pthread_setname_np\0")) else {
        return libc::ENOSYS;
    };
    let result = next(host_pthread_handle(thread), name);
    if std::env::var_os("PENGUDROID_TRACE_SYNC").is_some() {
        eprintln!(
            "[sync] setname thread={} name={} result={result}",
            host_pthread_handle(thread),
            cstr_lossy(name)
        );
    }
    result
}
host_pthread_call!(pthread_getname_np, b"pthread_getname_np\0", (name: *mut c_char, len: usize) -> c_int);
host_pthread_call!(pthread_getschedparam, b"pthread_getschedparam\0", (policy: *mut c_int, param: *mut libc::sched_param) -> c_int);
host_pthread_call!(pthread_setschedparam, b"pthread_setschedparam\0", (policy: c_int, param: *const libc::sched_param) -> c_int);
host_pthread_call!(pthread_setschedprio, b"pthread_setschedprio\0", (priority: c_int) -> c_int);
// Native ARM uses the ABI-compatible LIBC forwarder; only translated
// handles need the wrapper to map back to their host pthread.
#[cfg(not(any(target_arch = "arm", target_arch = "aarch64")))]
host_pthread_call!(pthread_getcpuclockid, b"pthread_getcpuclockid\0", (clock: *mut libc::clockid_t) -> c_int);
host_pthread_call!(pthread_sigqueue, b"pthread_sigqueue\0", (signal: c_int, value: libc::sigval) -> c_int);

/// `pthread_equal(a, b)` — a guest record and its host thread are one thread.
#[no_mangle]
pub extern "C" fn pthread_equal(a: libc::pthread_t, b: libc::pthread_t) -> c_int {
    (host_pthread_handle(a) == host_pthread_handle(b)) as c_int
}

/// Bionic's `__assert`/`__assert2`: report and abort (glibc's are different).
unsafe fn bionic_assert(
    file: *const c_char,
    line: c_int,
    func: *const c_char,
    msg: *const c_char,
) -> ! {
    let file = if file.is_null() {
        String::from("<unknown>")
    } else {
        cstr_lossy(file)
    };
    let msg = if msg.is_null() {
        String::new()
    } else {
        cstr_lossy(msg)
    };
    if func.is_null() {
        eprintln!("assertion failed: {msg} at {file}:{line}");
    } else {
        eprintln!(
            "assertion failed: {msg} at {}(), {file}:{line}",
            cstr_lossy(func)
        );
    }
    libc::abort();
}

#[no_mangle]
pub unsafe extern "C" fn __assert(file: *const c_char, line: c_int, msg: *const c_char) -> ! {
    bionic_assert(file, line, std::ptr::null(), msg)
}

#[no_mangle]
pub unsafe extern "C" fn __assert2(
    file: *const c_char,
    line: c_int,
    func: *const c_char,
    msg: *const c_char,
) -> ! {
    bionic_assert(file, line, func, msg)
}

// ---------------------------------------------------------------------------
// __sF (Bionic stdio streams)
// ---------------------------------------------------------------------------

/// Bionic's standard-stream array, `FILE __sF[3]` (with `stdin`/`stdout`/`stderr`
/// being `&__sF[0..2]`). glibc has no such symbol, so Bionic-built libraries
/// that reference it fail to load.
///
/// Keep Bionic's stride and alignment. These are stream identities, not
/// glibc FILE objects: every supported stdio call must translate them.
#[no_mangle]
pub static mut __sF: [usize; 3 * BIONIC_FILE_SIZE / size_of::<usize>()] =
    [0; 3 * BIONIC_FILE_SIZE / size_of::<usize>()];

#[cfg(target_pointer_width = "32")]
pub const BIONIC_FILE_SIZE: usize = 84;
#[cfg(target_pointer_width = "64")]
pub const BIONIC_FILE_SIZE: usize = 152;

/// Map an address into the Bionic `__sF` array to a standard-stream index
/// (`0` = stdin, `1` = stdout, `2` = stderr). Returns `None` for any address
/// outside the array.
pub fn bionic_stream_index(stream: usize) -> Option<usize> {
    let base = (&raw const __sF) as usize;
    let index = stream.checked_sub(base)? / BIONIC_FILE_SIZE;
    (index < 3).then_some(index)
}

/// `RTLD_NEXT` — search for symbols after this object. Not exported by the
/// `libc` crate for the glibc target, so spell it out.
const RTLD_NEXT: *mut c_void = -1isize as *mut c_void;

/// `RTLD_DEFAULT` — the default global search scope.
const RTLD_DEFAULT: *mut c_void = std::ptr::null_mut();

/// Resolve `name` (NUL-terminated) in the object following this one.
///
/// Returns `None` when the host libc does not export the symbol, letting each
/// wrapper fall back gracefully instead of crashing.
// libandroid's public SurfaceTexture API forwards to route* symbols in
// libnativedisplay. Calls back to public symbols there must bypass global
// interposition or the two libraries tail-call each other forever. ARM32
// needs the same routing override as ARM64. Its API-37 dequeue export was
// checked against the ARM32 ELF too: all ABI arguments are pointers.
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
unsafe fn surface_texture_real<T: Copy>(name: &[u8]) -> Option<T> {
    debug_assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
    let handle = libc::dlopen(
        b"libnativedisplay.so\0".as_ptr() as *const c_char,
        libc::RTLD_NOW | libc::RTLD_NOLOAD,
    );
    if handle.is_null() {
        return None;
    }
    let p = libc::dlsym(handle, name.as_ptr() as *const c_char);
    if p.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy(&p))
    }
}

/// The stock HWUI calls this on its GL RenderThread. The guest BufferQueue
/// provides a newly acquired frame even when Skia will reuse the old EGLImage.
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
#[export_name = "_ZN7android29ASurfaceTexture_dequeueBufferEP15ASurfaceTexturePiP19android_dataspace_tP16AHdrMetadataTypeP25android_cta861_3_metadataP26android_smpte2086_metadataPfPjPbPFibPPvSF_S2_SE_EPFiiSE_ESE_P5ARect"]
pub unsafe extern "C" fn surface_texture_dequeue_buffer(
    surface: *mut c_void, slot: *mut i32, dataspace: *mut i32, hdr_type: *mut i32,
    cta861: *mut c_void, smpte2086: *mut c_void, transform: *mut f32,
    out_transform: *mut u32, new_content: *mut bool, release_fence: *mut c_void,
    fence_wait: *mut c_void, context: *mut c_void, crop: *mut c_void,
) -> *mut c_void {
    type Dequeue = unsafe extern "C" fn(*mut c_void, *mut i32, *mut i32, *mut i32, *mut c_void,
        *mut c_void, *mut f32, *mut u32, *mut bool, *mut c_void, *mut c_void, *mut c_void, *mut c_void) -> *mut c_void;
    type Refresh = unsafe extern "C" fn(*mut c_void);
    static REAL: OnceLock<Option<Dequeue>> = OnceLock::new();
    static REFRESH: OnceLock<Option<Refresh>> = OnceLock::new();
    let Some(real) = *REAL.get_or_init(|| surface_texture_real::<Dequeue>(
        b"_ZN7android29ASurfaceTexture_dequeueBufferEP15ASurfaceTexturePiP19android_dataspace_tP16AHdrMetadataTypeP25android_cta861_3_metadataP26android_smpte2086_metadataPfPjPbPFibPPvSF_S2_SE_EPFiiSE_ESE_P5ARect\0"))
    else { return std::ptr::null_mut() };
    let buffer = real(surface, slot, dataspace, hdr_type, cta861, smpte2086, transform,
        out_transform, new_content, release_fence, fence_wait, context, crop);
    if !buffer.is_null() && std::env::var_os("PENGUDROID_VIDEO_TEXTURES").is_some() {
        if let Some(refresh) = *REFRESH.get_or_init(|| {
            let ptr = libc::dlsym(libc::RTLD_DEFAULT, c"__pengudroid_refresh_acquired_texture".as_ptr());
            (!ptr.is_null()).then(|| std::mem::transmute::<*mut c_void, Refresh>(ptr))
        }) {
            refresh(buffer);
        }
    }
    buffer
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
fn trace_surface_texture(stage: &str, operation: &str, call: u32, started: std::time::Instant) {
    if std::env::var_os("PENGUDROID_TRACE_SURFACE_TEXTURE").is_none() {
        return;
    }
    let elapsed = started.elapsed();
    if call < 64 || elapsed >= std::time::Duration::from_millis(50) {
        eprintln!(
            "[surface-texture] {operation} {stage} call={call} tid={} ms={}",
            unsafe { libc::gettid() },
            elapsed.as_millis(),
        );
    }
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
#[no_mangle]
pub unsafe extern "C" fn _ZN7android39ASurfaceTexture_routeFromSurfaceTextureEP7_JNIEnvP8_jobject(
    env: *mut c_void,
    surface: *mut c_void,
) -> *mut c_void {
    type Real = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
    static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let started = std::time::Instant::now();
    trace_surface_texture("enter", "routeFrom", call, started);
    let Some(real) = surface_texture_real::<Real>(b"ASurfaceTexture_fromSurfaceTexture\0") else {
        return std::ptr::null_mut();
    };
    let result = real(env, surface);
    trace_surface_texture("exit", "routeFrom", call, started);
    result
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
#[no_mangle]
pub unsafe extern "C" fn _ZN7android28ASurfaceTexture_routeReleaseEP15ASurfaceTexture(
    surface: *mut c_void,
) {
    type Real = unsafe extern "C" fn(*mut c_void);
    static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let started = std::time::Instant::now();
    trace_surface_texture("enter", "release", call, started);
    if let Some(real) = surface_texture_real::<Real>(b"ASurfaceTexture_release\0") {
        real(surface);
    }
    trace_surface_texture("exit", "release", call, started);
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
#[no_mangle]
pub unsafe extern "C" fn _ZN7android39ASurfaceTexture_getCurrentTextureTargetEP15ASurfaceTexture(
    surface: *mut c_void,
) -> c_int {
    type Real = unsafe extern "C" fn(*mut c_void) -> c_int;
    static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let started = std::time::Instant::now();
    trace_surface_texture("enter", "getTarget", call, started);
    let Some(real) = surface_texture_real::<Real>(
        b"_ZN7android39ASurfaceTexture_getCurrentTextureTargetEP15ASurfaceTexture\0",
    ) else {
        return 0;
    };
    let result = real(surface);
    trace_surface_texture("exit", "getTarget", call, started);
    result
}

unsafe fn dlsym_next<T: Copy>(name: &[u8]) -> Option<T> {
    debug_assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
    let p = libc::dlsym(RTLD_NEXT, name.as_ptr() as *const c_char);
    if p.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy(&p))
    }
}

// Bionic exports these 64-bit calendar functions by name on ARM32. Glibc
// uses the same struct tm layout but exports its time64 entry points with an
// underscore prefix (GLIBC_2.34). Do not bind to time_t's 32-bit variants.
#[cfg(target_arch = "arm")]
mod calendar_time64 {
    use super::dlsym_next;

    macro_rules! time64 {
        ($name:ident($($arg:ident: $ty:ty),+) -> $ret:ty, $host:expr, $failure:expr) => {
            #[no_mangle]
            pub unsafe extern "C" fn $name($($arg: $ty),+) -> $ret {
                type Host = unsafe extern "C" fn($($ty),+) -> $ret;
                match unsafe { dlsym_next::<Host>($host) } {
                    Some(host) => unsafe { host($($arg),+) },
                    None => {
                        unsafe { *libc::__errno_location() = libc::ENOSYS };
                        $failure
                    }
                }
            }
        };
    }

    time64!(gmtime64_r(time: *const i64, out: *mut libc::tm) -> *mut libc::tm,
            b"__gmtime64_r\0", std::ptr::null_mut());
    time64!(localtime64_r(time: *const i64, out: *mut libc::tm) -> *mut libc::tm,
            b"__localtime64_r\0", std::ptr::null_mut());
    time64!(mktime64(time: *mut libc::tm) -> i64, b"__mktime64\0", -1);
    time64!(timegm64(time: *mut libc::tm) -> i64, b"__timegm64\0", -1);
}

/// `setpriority(which, who, prio)` — a scheduling hint, not a contract.
///
/// Android raises `RLIMIT_NICE` to 40 for app processes, so
/// `Process.setThreadPriority` can lower a thread's nice value (raise its
/// priority) without `CAP_SYS_NICE`. A desktop session normally has
/// `RLIMIT_NICE = 0`, and the hard limit cannot be raised without root, so the
/// same call fails with `EACCES`; the framework turns that into a
/// `SecurityException` and `HandlerThread.run` dies on it (NewPipe's ACRA
/// thread hits exactly this). The guest only ever asks for a hint, so a refused
/// change is reported as success.
#[no_mangle]
pub unsafe extern "C" fn setpriority(which: c_int, who: libc::id_t, prio: c_int) -> c_int {
    type SetPriority = unsafe extern "C" fn(c_int, libc::id_t, c_int) -> c_int;
    let Some(real) = dlsym_next::<SetPriority>(b"setpriority\0") else {
        return -1;
    };
    if real(which, who, prio) == 0 {
        return 0;
    }
    let err = *libc::__errno_location();
    if err == libc::EACCES || err == libc::EPERM {
        return 0;
    }
    -1
}

// ---------------------------------------------------------------------------
// Destructor suppression
// ---------------------------------------------------------------------------

/// Interpret a `PENGUDROID_SUPPRESS_DESTRUCTORS` value: `1`, `true` and `yes`
/// (ASCII case-insensitive, surrounding whitespace ignored) mean "suppress".
pub fn env_flag(v: Option<&str>) -> bool {
    match v {
        Some(v) => {
            let v = v.trim();
            v.eq_ignore_ascii_case("1")
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("yes")
        }
        None => false,
    }
}

/// Whether guest static destructors are suppressed for this process.
///
/// Bionic C++ libraries register destructors that assume Bionic runtime state;
/// running them on glibc after `dlclose`/`atexit` can segfault. The value is
/// read once and cached.
pub fn destructors_suppressed() -> bool {
    static SUPPRESSED: OnceLock<bool> = OnceLock::new();
    *SUPPRESSED.get_or_init(|| {
        let raw = std::env::var("PENGUDROID_SUPPRESS_DESTRUCTORS").ok();
        env_flag(raw.as_deref())
    })
}

// Only Android's unversioned and LIBC imports should reach this entry.
// Host exit@GLIBC_* must keep normal libc teardown.
#[cfg(not(test))]
std::arch::global_asm!(".symver __pengudroid_bionic_exit, exit@@LIBC");

/// glibc's exit handlers also run DT_FINI_ARRAY, even if the guest called
/// exit from a constructor and the DSO never finished initializing. These
/// callbacks bypass __cxa_atexit. Only suppress this path during a load;
/// ordinary exit must still flush stdio and run the loader's finalizers.
#[cfg(not(test))]
#[no_mangle]
unsafe extern "C" fn __pengudroid_bionic_exit(status: c_int) -> ! {
    if !IN_DLOPEN.get() || !destructors_suppressed() {
        type HostExit = unsafe extern "C" fn(c_int) -> !;
        if let Some(real) = dlsym_next::<HostExit>(b"exit\0") {
            real(status);
        }
    }

    // Avoid stdio locks and allocation on the way out of the loader.
    use std::io::Write;
    let mut line = [0u8; 96];
    let mut buf = &mut line[..];
    let _ = writeln!(
        buf,
        "[pengudroid] guest exit({status}) during dlopen; skipping finalizers"
    );
    let remaining = buf.len();
    libc::write(2, line.as_ptr().cast(), line.len() - remaining);
    libc::_exit(status)
}

type CxaAtexit = unsafe extern "C" fn(
    Option<unsafe extern "C" fn(*mut c_void)>,
    *mut c_void,
    *mut c_void,
) -> c_int;
type Atexit = unsafe extern "C" fn(Option<extern "C" fn()>) -> c_int;
type CxaFinalize = unsafe extern "C" fn(*mut c_void);

/// `__cxa_atexit(func, arg, dso_handle)` — register a destructor, unless
/// suppression is enabled (in which case the registration is dropped).
#[no_mangle]
pub unsafe extern "C" fn __cxa_atexit(
    func: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    dso_handle: *mut c_void,
) -> c_int {
    if destructors_suppressed() {
        return 0;
    }
    match dlsym_next::<CxaAtexit>(b"__cxa_atexit\0") {
        Some(real) => real(func, arg, dso_handle),
        None => 0,
    }
}

/// `atexit(func)` — register a destructor, unless suppression is enabled.
#[no_mangle]
pub unsafe extern "C" fn atexit(func: Option<extern "C" fn()>) -> c_int {
    if destructors_suppressed() {
        return 0;
    }
    match dlsym_next::<Atexit>(b"atexit\0") {
        Some(real) => real(func),
        None => 0,
    }
}

/// `__cxa_finalize(dso_handle)` — run pending destructors, unless suppression
/// is enabled (in which case it is a no-op).
#[no_mangle]
pub unsafe extern "C" fn __cxa_finalize(dso_handle: *mut c_void) {
    if destructors_suppressed() {
        return;
    }
    if let Some(real) = dlsym_next::<CxaFinalize>(b"__cxa_finalize\0") {
        real(dso_handle);
    }
}

/// `__cxa_thread_atexit_impl(func, arg, dso_handle)` — thread-exit destructor
/// registration, suppressed like [`__cxa_atexit`].
#[no_mangle]
pub unsafe extern "C" fn __cxa_thread_atexit_impl(
    func: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    dso_handle: *mut c_void,
) -> c_int {
    if destructors_suppressed() {
        return 0;
    }
    match dlsym_next::<CxaAtexit>(b"__cxa_thread_atexit_impl\0") {
        Some(real) => real(func, arg, dso_handle),
        None => 0,
    }
}

// ---------------------------------------------------------------------------
// Bionic stdio on __sF
// ---------------------------------------------------------------------------

/// Resolve glibc's `stdin`/`stdout`/`stderr` `FILE *` values once.
///
/// `dlsym` returns the address of the `FILE *` *variable*, so dereference it.
/// The addresses are stored as `usize` to keep the cache `Sync`.
fn glibc_stream_pointers() -> &'static [usize; 3] {
    static STREAMS: OnceLock<[usize; 3]> = OnceLock::new();
    STREAMS.get_or_init(|| {
        let mut out = [0usize; 3];
        let names: [&[u8]; 3] = [b"stdin\0", b"stdout\0", b"stderr\0"];
        for (i, name) in names.iter().enumerate() {
            unsafe {
                let p = libc::dlsym(RTLD_DEFAULT, name.as_ptr() as *const c_char);
                if !p.is_null() {
                    out[i] = *(p as *mut *mut c_void) as usize;
                }
            }
        }
        out
    })
}

/// Translate a Bionic `FILE *` that points into `__sF` to glibc's matching
/// standard stream. Any other pointer is passed through unchanged.
unsafe fn translate_stream(stream: *mut c_void) -> *mut c_void {
    if stream.is_null() {
        return stream;
    }
    if let Some(idx) = bionic_stream_index(stream as usize) {
        let mapped = glibc_stream_pointers()[idx];
        if mapped != 0 {
            return mapped as *mut c_void;
        }
    }
    stream
}

/// Whether `stream` is (already translated to) one of glibc's standard streams.
fn is_standard_stream(stream: *mut c_void) -> bool {
    glibc_stream_pointers().contains(&(stream as usize))
}

/// File descriptor backing one of glibc's standard streams, used only by the
/// `dlsym` failure fallbacks below.
fn stream_fd(stream: *mut c_void) -> c_int {
    let p = glibc_stream_pointers();
    if (stream as usize) == p[2] {
        2
    } else {
        1
    }
}

type Vfprintf = unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void) -> c_int;
type Fputs = unsafe extern "C" fn(*const c_char, *mut c_void) -> c_int;
type Fwrite = unsafe extern "C" fn(*const c_void, usize, usize, *mut c_void) -> usize;
type Fputc = unsafe extern "C" fn(c_int, *mut c_void) -> c_int;
type Fflush = unsafe extern "C" fn(*mut c_void) -> c_int;
type Fclose = unsafe extern "C" fn(*mut c_void) -> c_int;

// `fprintf(stream, fmt, ...)` is defined in C (`src/vlog.rs`) because stable
// Rust cannot define a C-variadic function. The C shim collects the arguments
// and calls `__pengudroid_fprintf_va`, which forwards the ready `va_list` to the
// host `vfprintf` with the `__sF` stream translated, so `%` expansion is real.
#[cfg(has_variadic_log)]
extern "C" {
    pub fn fprintf(stream: *mut c_void, fmt: *const c_char, ...) -> c_int;
}

/// The `va_list` half of the C `fprintf` shim.
#[cfg(has_variadic_log)]
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_fprintf_va(
    stream: *mut c_void,
    fmt: *const c_char,
    ap: *mut c_void,
) -> c_int {
    vfprintf(stream, fmt, ap)
}

/// Fallback when no C compiler was available at build time: write the format
/// string literally (no `%` expansion) to the translated stream.
#[cfg(not(has_variadic_log))]
#[no_mangle]
pub unsafe extern "C" fn fprintf(stream: *mut c_void, fmt: *const c_char) -> c_int {
    if fmt.is_null() {
        return -1;
    }
    fputs(fmt, translate_stream(stream))
}

/// `vfprintf(stream, fmt, ap)` — fully forwarded with the translated stream.
#[no_mangle]
pub unsafe extern "C" fn vfprintf(
    stream: *mut c_void,
    fmt: *const c_char,
    ap: *mut c_void,
) -> c_int {
    let stream = translate_stream(stream);
    match dlsym_next::<Vfprintf>(b"vfprintf\0") {
        Some(real) => real(stream, fmt, ap),
        None => -1,
    }
}

/// `fputs(s, stream)` with `__sF` stream translation.
#[no_mangle]
pub unsafe extern "C" fn fputs(s: *const c_char, stream: *mut c_void) -> c_int {
    let stream = translate_stream(stream);
    match dlsym_next::<Fputs>(b"fputs\0") {
        Some(real) => real(s, stream),
        None => {
            // No host symbol to forward to (e.g. in a bare test binary): write
            // straight to the descriptor instead of failing.
            if s.is_null() {
                return -1;
            }
            let len = libc::strlen(s);
            if libc::write(stream_fd(stream), s as *const c_void, len) < 0 {
                libc::EOF
            } else {
                0
            }
        }
    }
}

/// `fwrite(ptr, size, nmemb, stream)` with `__sF` stream translation.
#[no_mangle]
pub unsafe extern "C" fn fwrite(
    ptr: *const c_void,
    size: usize,
    nmemb: usize,
    stream: *mut c_void,
) -> usize {
    let stream = translate_stream(stream);
    match dlsym_next::<Fwrite>(b"fwrite\0") {
        Some(real) => real(ptr, size, nmemb, stream),
        None => {
            let total = match size.checked_mul(nmemb) {
                Some(n) => n,
                None => return 0,
            };
            if total == 0 || libc::write(stream_fd(stream), ptr, total) as usize != total {
                0
            } else {
                nmemb
            }
        }
    }
}

/// `fputc(c, stream)` with `__sF` stream translation.
#[no_mangle]
pub unsafe extern "C" fn fputc(c: c_int, stream: *mut c_void) -> c_int {
    let stream = translate_stream(stream);
    match dlsym_next::<Fputc>(b"fputc\0") {
        Some(real) => real(c, stream),
        None => {
            let byte = c as u8;
            if libc::write(stream_fd(stream), &byte as *const u8 as *const c_void, 1) < 0 {
                libc::EOF
            } else {
                c
            }
        }
    }
}

/// Bionic and glibc share the buffering mode values, but not FILE layouts.
/// Streams created by funopen are already glibc cookies and pass through.
#[cfg(all(target_env = "gnu", any(target_arch = "arm", target_arch = "aarch64")))]
#[export_name = "__pengudroid_setvbuf"]
pub unsafe extern "C" fn setvbuf(
    stream: *mut c_void,
    buffer: *mut c_char,
    mode: c_int,
    size: usize,
) -> c_int {
    type Setvbuf = unsafe extern "C" fn(*mut c_void, *mut c_char, c_int, usize) -> c_int;
    match dlsym_next::<Setvbuf>(b"setvbuf\0") {
        Some(real) => real(translate_stream(stream), buffer, mode, size),
        None => -1,
    }
}

/// `fflush(stream)` with `__sF` stream translation. A null `stream` means
/// "flush every stream" and is preserved.
#[no_mangle]
pub unsafe extern "C" fn fflush(stream: *mut c_void) -> c_int {
    let stream = translate_stream(stream);
    match dlsym_next::<Fflush>(b"fflush\0") {
        Some(real) => real(stream),
        None => 0,
    }
}

/// `fclose(stream)` with `__sF` stream translation.
///
/// Guest code sometimes closes `stderr`/`stdout`; doing that to the host's real
/// stream would break the whole process, so closing a standard stream is
/// reported as success without forwarding.
#[no_mangle]
pub unsafe extern "C" fn fclose(stream: *mut c_void) -> c_int {
    let stream = translate_stream(stream);
    if is_standard_stream(stream) {
        return 0;
    }
    match dlsym_next::<Fclose>(b"fclose\0") {
        Some(real) => real(stream),
        None => 0,
    }
}

// ---------------------------------------------------------------------------
// Load-time constructor
// ---------------------------------------------------------------------------

/// Constructor invoked by the dynamic loader via `.init_array`, before `main`.
#[used]
#[link_section = ".init_array"]
static PENGUDROID_CTOR: extern "C" fn() = pengudroid_init;

extern "C" fn pengudroid_init() {
    #[cfg(any(target_arch = "aarch64", target_arch = "arm", test))]
    pthread_sync::preload_host_symbols();
    if std::env::var_os("PENGUDROID_TRACE_EARLY_NATIVE").is_some() {
        unsafe {
            __pengudroid_dump_native_thread(0);
        }
    }
    if std::env::var_os("PENGUDROID_DEBUG_EARLY_FAULTS").is_some() {
        __pengudroid_install_crash_handler();
    }
    #[cfg(target_arch = "x86_64")]
    unsafe {
        __stack_chk_guard.store(host_stack_guard(), Ordering::Relaxed);
    }
    // Android's libc++ (and ART) import the Itanium unwinder (`_Unwind_*`),
    // which lives in libgcc_s on glibc. The host binary may not link it, so load
    // it globally here; otherwise a Bionic C++ library fails with
    // "undefined symbol: _Unwind_RaiseException".
    for soname in ["libgcc_s.so.1", "libstdc++.so.6", "libresolv.so.2"] {
        if let Ok(name) = CString::new(soname) {
            // SAFETY: `name` is a valid NUL-terminated soname; the handle is
            // intentionally kept for the life of the process.
            unsafe {
                libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
            }
        }
    }
    let _ = log_to_stderr(
        ANDROID_LOG_INFO,
        "PenguDroid",
        "Bionic translation shim loaded",
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// OpenSL ES (buffer-queue playback)
// ---------------------------------------------------------------------------
// Real apps `DT_NEEDED` `libOpenSLES.so` even when they only render, so the
// entry points and interface IDs must exist. This implements the small slice of
// OpenSL ES 1.0.1 that a normal Android "buffer queue player" uses:
//
//   slCreateEngine -> Realize -> GetInterface(SL_IID_ENGINE)
//     -> CreateOutputMix / CreateAudioPlayer
//     -> Realize -> GetInterface(SL_IID_PLAY)
//     -> GetInterface(SL_IID_ANDROIDSIMPLEBUFFERQUEUE)
//     -> SetPlayState(PLAYING) -> Enqueue(PCM)
//
// Enqueued PCM is written to a lazily opened PulseAudio sink, with `pw-cat`
// (PipeWire) and `aplay` (ALSA) as fallbacks. The object/interface layering follows the
// canonical Khronos headers exactly: an `SLObjectItf`/`SLEngineItf`/`SLPlayItf`
// /`SLAndroidSimpleBufferQueueItf` is a pointer to a pointer to a vtable, so the
// first field of every structure below is that vtable pointer. Field order is
// load-bearing: the guest indexes the vtable by byte offset.
//
// `SL_IID_*` are opaque interface identifiers; callers only pass them back to
// us, so unique non-null values suffice (they are never dereferenced).
use pengudroid_audio::Backend as AudioBackend;

const SL_RESULT_SUCCESS: u32 = 0;
const SL_RESULT_PARAMETER_INVALID: u32 = 2;
const SL_RESULT_FEATURE_UNSUPPORTED: u32 = 12;

const SL_OBJECT_STATE_UNREALIZED: u32 = 1;
const SL_OBJECT_STATE_REALIZED: u32 = 2;

const SL_PLAYSTATE_STOPPED: u32 = 1;
const SL_PLAYSTATE_PLAYING: u32 = 3;
const SL_DATALOCATOR_BUFFERQUEUE: u32 = 6;

const SL_DATALOCATOR_ANDROIDSIMPLEBUFFERQUEUE: u32 = 0x8000_07BD;
const SL_DATAFORMAT_PCM: u32 = 2;

const DEFAULT_RATE: u32 = 48_000;
const DEFAULT_CHANNELS: u32 = 2;

/// OpenSL's `SLDataSource` / `SLDataSink` layouts (both are `{locator, format}`).
#[repr(C)]
struct SLDataSource {
    p_locator: *mut c_void,
    p_format: *mut c_void,
}

#[repr(C)]
struct SLDataSink {
    p_locator: *mut c_void,
    p_format: *mut c_void,
}

#[repr(C)]
struct SLDataFormatPcm {
    format_type: u32,
    num_channels: u32,
    samples_per_sec: u32,
    bits_per_sample: u32,
    container_size: u32,
    channel_mask: u32,
    endianness: u32,
}

#[repr(C)]
struct SLDataLocatorAndroidSimpleBufferQueue {
    locator_type: u32,
    num_buffers: u32,
}

#[repr(C)]
struct SLAndroidSimpleBufferQueueState {
    count: u32,
    index: u32,
}

// ---------------------------------------------------------------------------
// Vtables
// ---------------------------------------------------------------------------

type SlObjectCallback =
    Option<unsafe extern "C" fn(*mut c_void, *const c_void, u32, u32, u32, *mut c_void)>;
type SlPlayCallback = Option<unsafe extern "C" fn(*mut c_void, *mut c_void, u32)>;
type SlBqCallback = Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>;

#[repr(C)]
#[allow(non_snake_case)]
struct SLObjectItf_ {
    Realize: Option<unsafe extern "C" fn(*mut c_void, u32) -> u32>,
    Resume: Option<unsafe extern "C" fn(*mut c_void, u32) -> u32>,
    GetState: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> u32>,
    GetInterface: Option<unsafe extern "C" fn(*mut c_void, *const c_void, *mut *mut c_void) -> u32>,
    RegisterCallback:
        Option<unsafe extern "C" fn(*mut c_void, SlObjectCallback, *mut c_void) -> u32>,
    AbortAsyncOperation: Option<unsafe extern "C" fn(*mut c_void)>,
    Destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    SetPriority: Option<unsafe extern "C" fn(*mut c_void, i32, u32) -> u32>,
    GetPriority: Option<unsafe extern "C" fn(*mut c_void, *mut i32, *mut u32) -> u32>,
    SetLossOfControlInterfaces:
        Option<unsafe extern "C" fn(*mut c_void, i16, *mut *const c_void, u32) -> u32>,
}

#[repr(C)]
#[allow(non_snake_case)]
struct SLEngineItf_ {
    CreateLEDDevice: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut *mut c_void,
            u32,
            u32,
            *const *const c_void,
            *const u32,
        ) -> u32,
    >,
    CreateVibraDevice: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut *mut c_void,
            u32,
            u32,
            *const *const c_void,
            *const u32,
        ) -> u32,
    >,
    CreateAudioPlayer: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut *mut c_void,
            *mut SLDataSource,
            *mut SLDataSink,
            u32,
            *const *const c_void,
            *const u32,
        ) -> u32,
    >,
    CreateAudioRecorder: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut *mut c_void,
            *mut SLDataSource,
            *mut SLDataSink,
            u32,
            *const *const c_void,
            *const u32,
        ) -> u32,
    >,
    CreateMidiPlayer: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut *mut c_void,
            *mut SLDataSource,
            *mut SLDataSource,
            *mut SLDataSink,
            *mut SLDataSink,
            *mut SLDataSink,
            u32,
            *const *const c_void,
            *const u32,
        ) -> u32,
    >,
    CreateListener: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut *mut c_void,
            u32,
            *const *const c_void,
            *const u32,
        ) -> u32,
    >,
    Create3DGroup: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut *mut c_void,
            u32,
            *const *const c_void,
            *const u32,
        ) -> u32,
    >,
    CreateOutputMix: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut *mut c_void,
            u32,
            *const *const c_void,
            *const u32,
        ) -> u32,
    >,
    CreateMetadataExtractor: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut *mut c_void,
            *mut SLDataSource,
            u32,
            *const *const c_void,
            *const u32,
        ) -> u32,
    >,
    CreateExtensionObject: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut *mut c_void,
            *mut c_void,
            u32,
            u32,
            *const *const c_void,
            *const u32,
        ) -> u32,
    >,
    QueryNumSupportedInterfaces: Option<unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> u32>,
    QuerySupportedInterfaces:
        Option<unsafe extern "C" fn(*mut c_void, u32, u32, *mut *const c_void) -> u32>,
    QueryNumSupportedExtensions: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> u32>,
    QuerySupportedExtension:
        Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_char, *mut i16) -> u32>,
    IsExtensionSupported: Option<unsafe extern "C" fn(*mut c_void, *const c_char, *mut u32) -> u32>,
}

#[repr(C)]
#[allow(non_snake_case)]
struct SLPlayItf_ {
    SetPlayState: Option<unsafe extern "C" fn(*mut c_void, u32) -> u32>,
    GetPlayState: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> u32>,
    GetDuration: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> u32>,
    GetPosition: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> u32>,
    RegisterCallback: Option<unsafe extern "C" fn(*mut c_void, SlPlayCallback, *mut c_void) -> u32>,
    SetCallbackEventsMask: Option<unsafe extern "C" fn(*mut c_void, u32) -> u32>,
    GetCallbackEventsMask: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> u32>,
    SetMarkerPosition: Option<unsafe extern "C" fn(*mut c_void, u32) -> u32>,
    ClearMarkerPosition: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    GetMarkerPosition: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> u32>,
    SetPositionUpdatePeriod: Option<unsafe extern "C" fn(*mut c_void, u32) -> u32>,
    GetPositionUpdatePeriod: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> u32>,
}

#[repr(C)]
#[allow(non_snake_case)]
struct SLAndroidSimpleBufferQueueItf_ {
    Enqueue: Option<unsafe extern "C" fn(*mut c_void, *const c_void, u32) -> u32>,
    Clear: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    GetState:
        Option<unsafe extern "C" fn(*mut c_void, *mut SLAndroidSimpleBufferQueueState) -> u32>,
    RegisterCallback: Option<unsafe extern "C" fn(*mut c_void, SlBqCallback, *mut c_void) -> u32>,
}

// ---------------------------------------------------------------------------
// Objects and interfaces
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum ObjKind {
    Engine = 0,
    OutputMix = 1,
    AudioPlayer = 2,
}

/// An `SLObjectItf` value. The first field *must* stay first: the guest treats
/// the object pointer as a pointer to a vtable pointer.
#[repr(C)]
struct Obj {
    vtable: *const SLObjectItf_,
    kind: ObjKind,
    state: u32,
    queue: opensl::Queue,
    /// Interface blocks handed out by `GetInterface`, freed by `Destroy`.
    interfaces: Vec<*mut c_void>,
}

impl Obj {
    fn new(kind: ObjKind, rate: u32, channels: u32) -> Self {
        Obj {
            vtable: &OBJECT_VTABLE,
            kind,
            state: SL_OBJECT_STATE_UNREALIZED,
            queue: opensl::Queue::new(rate, channels),
            interfaces: Vec::new(),
        }
    }
}

/// An `SLEngineItf` / `SLPlayItf` / `SLAndroidSimpleBufferQueueItf` value. Like
/// `Obj`, the vtable pointer is the first field.
#[repr(C)]
struct Itf {
    vtable: *const c_void,
    owner: *mut Obj,
}

unsafe fn itf_owner(self_: *mut c_void) -> *mut Obj {
    if self_.is_null() {
        return std::ptr::null_mut();
    }
    (*(self_ as *const Itf)).owner
}

unsafe fn alloc_itf(owner: *mut Obj, vtable: *const c_void) -> *mut c_void {
    let p = Box::into_raw(Box::new(Itf { vtable, owner })) as *mut c_void;
    if !owner.is_null() {
        (*owner).interfaces.push(p);
    }
    p
}

fn iid_matches(iid: *const c_void, expected: SlIidPtr) -> bool {
    !iid.is_null() && iid == expected.0.cast()
}

// ---------------------------------------------------------------------------
// Object interface implementation
// ---------------------------------------------------------------------------

// Object-vtable methods receive the `SLObjectItf` itself, which is our `Obj`
// pointer (its first field is the vtable pointer). Interface-vtable methods
// receive an `Itf` instead and use `itf_owner` above.
unsafe fn obj_of(self_: *mut c_void) -> *mut Obj {
    self_ as *mut Obj
}

unsafe extern "C" fn obj_realize(self_: *mut c_void, _async: u32) -> u32 {
    let owner = obj_of(self_);
    if owner.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    (*owner).state = SL_OBJECT_STATE_REALIZED;
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn obj_resume(self_: *mut c_void, _async: u32) -> u32 {
    if obj_of(self_).is_null() {
        SL_RESULT_PARAMETER_INVALID
    } else {
        SL_RESULT_SUCCESS
    }
}

unsafe extern "C" fn obj_get_state(self_: *mut c_void, p_state: *mut u32) -> u32 {
    let owner = obj_of(self_);
    if owner.is_null() || p_state.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    *p_state = (*owner).state;
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn obj_get_interface(
    self_: *mut c_void,
    iid: *const c_void,
    p_interface: *mut *mut c_void,
) -> u32 {
    let owner = obj_of(self_);
    if owner.is_null() || p_interface.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    *p_interface = std::ptr::null_mut();

    // The object interface is the object itself.
    if iid_matches(iid, SL_IID_OBJECT) {
        *p_interface = self_;
        return SL_RESULT_SUCCESS;
    }

    let itf = match (*owner).kind {
        ObjKind::Engine if iid_matches(iid, SL_IID_ENGINE) => alloc_itf(
            owner,
            &ENGINE_VTABLE as *const SLEngineItf_ as *const c_void,
        ),
        ObjKind::AudioPlayer if iid_matches(iid, SL_IID_PLAY) => {
            alloc_itf(owner, &PLAY_VTABLE as *const SLPlayItf_ as *const c_void)
        }
        ObjKind::AudioPlayer if iid_matches(iid, SL_IID_VOLUME) => {
            audio_clock_trace::record("opensl-volume", 0, 0, 0);
            alloc_itf(owner, opensl::volume_vtable())
        }
        ObjKind::AudioPlayer if iid_matches(iid, SL_IID_ANDROIDSIMPLEBUFFERQUEUE)
            || iid_matches(iid, SL_IID_BUFFERQUEUE) => {
            audio_clock_trace::record("opensl-queue", 0, (*owner).queue.capacity.into(), 0);
            alloc_itf(owner, &BQ_VTABLE as *const SLAndroidSimpleBufferQueueItf_ as *const c_void)
        }
        _ => {
            if audio_clock_trace::enabled() {
                let name = if iid_matches(iid, SL_IID_ANDROIDCONFIGURATION) {
                    "unsupported-config"
                } else {
                    "unsupported-interface"
                };
                audio_clock_trace::record(name, 0, (*owner).kind as i64, 0);
            }
            return SL_RESULT_FEATURE_UNSUPPORTED;
        }
    };

    *p_interface = itf;
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn obj_register_callback(
    _self: *mut c_void,
    _callback: SlObjectCallback,
    _context: *mut c_void,
) -> u32 {
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn obj_abort_async(_self: *mut c_void) {}

unsafe extern "C" fn obj_destroy(self_: *mut c_void) {
    if self_.is_null() {
        return;
    }
    // In-flight callbacks can still query or refill the queue. Join before
    // claiming exclusive ownership of the object or freeing its interfaces.
    (*obj_of(self_)).queue.shutdown();
    let obj = Box::from_raw(self_ as *mut Obj);
    for itf in &obj.interfaces {
        if !itf.is_null() {
            drop(Box::from_raw(*itf as *mut Itf));
        }
    }
    drop(obj);
}

unsafe extern "C" fn obj_set_priority(
    _self: *mut c_void,
    _priority: i32,
    _preemptable: u32,
) -> u32 {
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn obj_get_priority(
    _self: *mut c_void,
    p_priority: *mut i32,
    p_preemptable: *mut u32,
) -> u32 {
    if !p_priority.is_null() {
        *p_priority = 0;
    }
    if !p_preemptable.is_null() {
        *p_preemptable = 0;
    }
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn obj_set_loss_of_control_interfaces(
    _self: *mut c_void,
    _num_interfaces: i16,
    _p_interface_ids: *mut *const c_void,
    _enabled: u32,
) -> u32 {
    SL_RESULT_SUCCESS
}

static OBJECT_VTABLE: SLObjectItf_ = SLObjectItf_ {
    Realize: Some(obj_realize),
    Resume: Some(obj_resume),
    GetState: Some(obj_get_state),
    GetInterface: Some(obj_get_interface),
    RegisterCallback: Some(obj_register_callback),
    AbortAsyncOperation: Some(obj_abort_async),
    Destroy: Some(obj_destroy),
    SetPriority: Some(obj_set_priority),
    GetPriority: Some(obj_get_priority),
    SetLossOfControlInterfaces: Some(obj_set_loss_of_control_interfaces),
};

// ---------------------------------------------------------------------------
// Engine interface implementation
// ---------------------------------------------------------------------------

unsafe fn make_object(kind: ObjKind, rate: u32, channels: u32) -> *mut c_void {
    Box::into_raw(Box::new(Obj::new(kind, rate, channels))) as *mut c_void
}

unsafe extern "C" fn engine_create_audio_player(
    _self: *mut c_void,
    p_player: *mut *mut c_void,
    p_audio_src: *mut SLDataSource,
    _p_audio_snk: *mut SLDataSink,
    _num_interfaces: u32,
    _p_interface_ids: *const *const c_void,
    _p_interface_required: *const u32,
) -> u32 {
    if p_player.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    *p_player = std::ptr::null_mut();

    // Both standard and Android simple queue locators carry a buffer count.
    let mut capacity = 2;
    let mut rate = DEFAULT_RATE;
    let mut channels = DEFAULT_CHANNELS;

    if !p_audio_src.is_null() {
        let src = &*p_audio_src;
        if !src.p_locator.is_null() && !src.p_format.is_null() {
            let locator = &*(src.p_locator as *const SLDataLocatorAndroidSimpleBufferQueue);
            let format = &*(src.p_format as *const SLDataFormatPcm);
            if matches!(locator.locator_type, SL_DATALOCATOR_ANDROIDSIMPLEBUFFERQUEUE | SL_DATALOCATOR_BUFFERQUEUE)
                && format.format_type == SL_DATAFORMAT_PCM
            {
                capacity = locator.num_buffers.clamp(1, 255);
                if (1..=32).contains(&format.num_channels) {
                    channels = format.num_channels;
                }
                // samplesPerSec is milliHertz: 48_000_000 -> 48_000 Hz.
                if format.samples_per_sec >= 1_000 {
                    let hz = format.samples_per_sec / 1_000;
                    if (4_000..=384_000).contains(&hz) {
                        rate = hz;
                    }
                }
            }
        }
    }

    *p_player = make_object(ObjKind::AudioPlayer, rate, channels);
    (*obj_of(*p_player)).queue.capacity = capacity;
    audio_clock_trace::record("opensl-player", 0, rate as i64, channels as i64);
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn engine_create_output_mix(
    _self: *mut c_void,
    p_mix: *mut *mut c_void,
    _num_interfaces: u32,
    _p_interface_ids: *const *const c_void,
    _p_interface_required: *const u32,
) -> u32 {
    if p_mix.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    *p_mix = make_object(ObjKind::OutputMix, DEFAULT_RATE, DEFAULT_CHANNELS);
    SL_RESULT_SUCCESS
}

macro_rules! engine_unsupported {
    ($($name:ident($($arg:ident: $ty:ty),*)),* $(,)?) => {
        $(
            unsafe extern "C" fn $name($(_: $ty),*) -> u32 {
                SL_RESULT_FEATURE_UNSUPPORTED
            }
        )*
    };
}

engine_unsupported! {
    engine_create_led_device(
        self_: *mut c_void,
        p_device: *mut *mut c_void,
        device_id: u32,
        num_interfaces: u32,
        p_interface_ids: *const *const c_void,
        p_interface_required: *const u32
    ),
    engine_create_vibra_device(
        self_: *mut c_void,
        p_device: *mut *mut c_void,
        device_id: u32,
        num_interfaces: u32,
        p_interface_ids: *const *const c_void,
        p_interface_required: *const u32
    ),
    engine_create_audio_recorder(
        self_: *mut c_void,
        p_recorder: *mut *mut c_void,
        p_audio_src: *mut SLDataSource,
        p_audio_snk: *mut SLDataSink,
        num_interfaces: u32,
        p_interface_ids: *const *const c_void,
        p_interface_required: *const u32
    ),
    engine_create_midi_player(
        self_: *mut c_void,
        p_player: *mut *mut c_void,
        p_midi_src: *mut SLDataSource,
        p_bank_src: *mut SLDataSource,
        p_audio_output: *mut SLDataSink,
        p_vibra: *mut SLDataSink,
        p_led_array: *mut SLDataSink,
        num_interfaces: u32,
        p_interface_ids: *const *const c_void,
        p_interface_required: *const u32
    ),
    engine_create_listener(
        self_: *mut c_void,
        p_listener: *mut *mut c_void,
        num_interfaces: u32,
        p_interface_ids: *const *const c_void,
        p_interface_required: *const u32
    ),
    engine_create_3d_group(
        self_: *mut c_void,
        p_group: *mut *mut c_void,
        num_interfaces: u32,
        p_interface_ids: *const *const c_void,
        p_interface_required: *const u32
    ),
    engine_create_metadata_extractor(
        self_: *mut c_void,
        p_metadata_extractor: *mut *mut c_void,
        p_data_source: *mut SLDataSource,
        num_interfaces: u32,
        p_interface_ids: *const *const c_void,
        p_interface_required: *const u32
    ),
    engine_create_extension_object(
        self_: *mut c_void,
        p_object: *mut *mut c_void,
        p_parameters: *mut c_void,
        object_id: u32,
        num_interfaces: u32,
        p_interface_ids: *const *const c_void,
        p_interface_required: *const u32
    ),
    engine_query_num_supported_interfaces(
        self_: *mut c_void,
        object_id: u32,
        p_num: *mut u32
    ),
    engine_query_supported_interfaces(
        self_: *mut c_void,
        object_id: u32,
        index: u32,
        p_interface_id: *mut *const c_void
    ),
    engine_query_num_supported_extensions(self_: *mut c_void, p_num_extensions: *mut u32),
    engine_query_supported_extension(
        self_: *mut c_void,
        index: u32,
        p_extension_name: *mut c_char,
        p_name_length: *mut i16
    ),
    engine_is_extension_supported(
        self_: *mut c_void,
        p_extension_name: *const c_char,
        p_supported: *mut u32
    )
}

static ENGINE_VTABLE: SLEngineItf_ = SLEngineItf_ {
    CreateLEDDevice: Some(engine_create_led_device),
    CreateVibraDevice: Some(engine_create_vibra_device),
    CreateAudioPlayer: Some(engine_create_audio_player),
    CreateAudioRecorder: Some(engine_create_audio_recorder),
    CreateMidiPlayer: Some(engine_create_midi_player),
    CreateListener: Some(engine_create_listener),
    Create3DGroup: Some(engine_create_3d_group),
    CreateOutputMix: Some(engine_create_output_mix),
    CreateMetadataExtractor: Some(engine_create_metadata_extractor),
    CreateExtensionObject: Some(engine_create_extension_object),
    QueryNumSupportedInterfaces: Some(engine_query_num_supported_interfaces),
    QuerySupportedInterfaces: Some(engine_query_supported_interfaces),
    QueryNumSupportedExtensions: Some(engine_query_num_supported_extensions),
    QuerySupportedExtension: Some(engine_query_supported_extension),
    IsExtensionSupported: Some(engine_is_extension_supported),
};

// ---------------------------------------------------------------------------
// Play interface implementation
// ---------------------------------------------------------------------------

/// Optional per-app playback clock observer. Forward the actual OpenSL replies.
unsafe fn observe_opensl_clock(op: u32, value: u32, self_: *mut c_void) {
    type Observe = unsafe extern "C" fn(u32, u32, u32);
    static PROBE: OnceLock<Option<Observe>> = OnceLock::new();
    if let Some(probe) = *PROBE.get_or_init(|| {
        if std::env::var_os("PENGUDROID_TRACE_CRI_CLOCK").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return None;
        }
        let ptr = libc::dlsym(libc::RTLD_DEFAULT, c"__pengudroid_probe_opensl_clock".as_ptr());
        (!ptr.is_null()).then(|| std::mem::transmute::<*mut c_void, Observe>(ptr))
    }) {
        let owner = itf_owner(self_);
        let state = if owner.is_null() { 0 } else { (*owner).queue.play() };
        probe(op, value, state);
    }
}

unsafe extern "C" fn play_set_play_state(self_: *mut c_void, state: u32) -> u32 {
    let owner = itf_owner(self_);
    if owner.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    let result = (*owner).queue.set_play(state);
    if result == SL_RESULT_SUCCESS {
        observe_opensl_clock(1, state, self_);
    }
    result
}

unsafe extern "C" fn play_get_play_state(self_: *mut c_void, p_state: *mut u32) -> u32 {
    let owner = itf_owner(self_);
    if owner.is_null() || p_state.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    *p_state = (*owner).queue.play();
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn play_get_duration(_self: *mut c_void, p_msec: *mut u32) -> u32 {
    if p_msec.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    // Unknown/live stream: OpenSL uses 0xFFFFFFFF as "unknown" here.
    *p_msec = 0xFFFF_FFFF;
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn play_get_position(self_: *mut c_void, p_msec: *mut u32) -> u32 {
    let owner = itf_owner(self_);
    if owner.is_null() || p_msec.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    *p_msec = (*owner).queue.position();
    observe_opensl_clock(0, *p_msec, self_);
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn play_register_callback(
    _self: *mut c_void,
    _callback: SlPlayCallback,
    _context: *mut c_void,
) -> u32 {
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn play_set_callback_events_mask(_self: *mut c_void, _flags: u32) -> u32 {
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn play_get_callback_events_mask(_self: *mut c_void, p_flags: *mut u32) -> u32 {
    if !p_flags.is_null() {
        *p_flags = 0;
    }
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn play_set_marker_position(_self: *mut c_void, _msec: u32) -> u32 {
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn play_clear_marker_position(_self: *mut c_void) -> u32 {
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn play_get_marker_position(_self: *mut c_void, p_msec: *mut u32) -> u32 {
    if !p_msec.is_null() {
        *p_msec = 0;
    }
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn play_set_position_update_period(_self: *mut c_void, _msec: u32) -> u32 {
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn play_get_position_update_period(_self: *mut c_void, p_msec: *mut u32) -> u32 {
    if !p_msec.is_null() {
        *p_msec = 0;
    }
    SL_RESULT_SUCCESS
}

static PLAY_VTABLE: SLPlayItf_ = SLPlayItf_ {
    SetPlayState: Some(play_set_play_state),
    GetPlayState: Some(play_get_play_state),
    GetDuration: Some(play_get_duration),
    GetPosition: Some(play_get_position),
    RegisterCallback: Some(play_register_callback),
    SetCallbackEventsMask: Some(play_set_callback_events_mask),
    GetCallbackEventsMask: Some(play_get_callback_events_mask),
    SetMarkerPosition: Some(play_set_marker_position),
    ClearMarkerPosition: Some(play_clear_marker_position),
    GetMarkerPosition: Some(play_get_marker_position),
    SetPositionUpdatePeriod: Some(play_set_position_update_period),
    GetPositionUpdatePeriod: Some(play_get_position_update_period),
};

// ---------------------------------------------------------------------------
// Android simple buffer queue implementation
// ---------------------------------------------------------------------------

/// PCM rounding on the host's float ABI. `f32::round()` can resolve to this
/// DSO's Bionic softfp `roundf` export on ARMv7, even in hosted Rust code.
#[inline]
fn round_pcm16(value: f32) -> i16 {
    if value < 0.0 { (value - 0.5) as i16 } else { (value + 0.5) as i16 }
}

/// Open PulseAudio through libpulse-simple, or a host PCM helper as fallback.
pub(crate) fn spawn_sink(rate: u32, channels: u32) -> Option<Sink> {
    let channels = u16::try_from(channels).ok()?;
    let sink = if cfg!(target_arch = "arm") {
        Sink::spawn_for_preloaded_guest(rate, channels)
    } else {
        Sink::spawn(rate, channels)
    };
    match sink {
        Ok(sink) => {
            static REPORTED_BACKEND: Mutex<Option<AudioBackend>> = Mutex::new(None);
            let mut reported = REPORTED_BACKEND.lock().unwrap_or_else(|e| e.into_inner());
            if *reported != Some(sink.backend()) {
                eprintln!("audio: host sink = {}", sink.backend().name());
                *reported = Some(sink.backend());
            }
            Some(sink)
        }
        Err(error) => {
            eprintln!("audio: {error}");
            None
        }
    }
}

unsafe extern "C" fn bq_enqueue(self_: *mut c_void, p_buffer: *const c_void, size: u32) -> u32 {
    let owner = itf_owner(self_);
    if owner.is_null() || p_buffer.is_null() || size == 0 || size as usize > isize::MAX as usize {
        audio_clock_trace::record("opensl-invalid", 0, size.into(), p_buffer.is_null() as i64);
        return SL_RESULT_PARAMETER_INVALID;
    }
    let bytes = std::slice::from_raw_parts(p_buffer.cast::<u8>(), size as usize);
    let result = (*owner).queue.enqueue(bytes);
    if result != SL_RESULT_SUCCESS {
        audio_clock_trace::record("opensl-rejected", 0, size.into(), result.into());
    }
    result
}

unsafe extern "C" fn bq_clear(self_: *mut c_void) -> u32 {
    let owner = itf_owner(self_);
    if owner.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    audio_clock_trace::record("opensl-clear", 0, 0, 0);
    (*owner).queue.clear();
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn bq_get_state(
    self_: *mut c_void,
    p_state: *mut SLAndroidSimpleBufferQueueState,
) -> u32 {
    let owner = itf_owner(self_);
    if owner.is_null() || p_state.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    ((*p_state).count, (*p_state).index) = (*owner).queue.state();
    if (*p_state).index < 4 {
        audio_clock_trace::record("opensl-state", 0, (*p_state).count.into(), (*p_state).index.into());
    }
    SL_RESULT_SUCCESS
}

unsafe extern "C" fn bq_register_callback(
    self_: *mut c_void,
    callback: SlBqCallback,
    context: *mut c_void,
) -> u32 {
    let owner = itf_owner(self_);
    if owner.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    audio_clock_trace::record("opensl-register", 0, callback.is_some() as i64, 0);
    (*owner).queue.register(self_, callback, context);
    SL_RESULT_SUCCESS
}

static BQ_VTABLE: SLAndroidSimpleBufferQueueItf_ = SLAndroidSimpleBufferQueueItf_ {
    Enqueue: Some(bq_enqueue),
    Clear: Some(bq_clear),
    GetState: Some(bq_get_state),
    RegisterCallback: Some(bq_register_callback),
};

/// Backing storage for an OpenSL ES `SLInterfaceID_` struct. Callers (such as
/// Wwise's `libAkSoundEngine.so` or native-bridge proxies) may dereference or
/// compare the UUID bytes behind `SL_IID_*`, so each exported symbol must point
/// to readable `.rodata` memory rather than an integer sentinel.
#[repr(C)]
pub struct SLInterfaceID_ {
    id: usize,
    _pad: [u64; 7],
}

#[repr(transparent)]
#[derive(Copy, Clone)]
pub struct SlIidPtr(pub *const SLInterfaceID_);

unsafe impl Sync for SlIidPtr {}

/// Export a batch of OpenSL ES interface-ID data symbols pointing to distinct
/// `.rodata` `SLInterfaceID_` structs.
macro_rules! sl_iids {
    ($($name:ident = $value:expr),* $(,)?) => {
        $(
            #[no_mangle]
            pub static $name: SlIidPtr = {
                static DATA: SLInterfaceID_ = SLInterfaceID_ {
                    id: $value,
                    _pad: [0; 7],
                };
                SlIidPtr(&DATA)
            };
        )*
    };
}

sl_iids! {
    SL_IID_ENGINE = 0x5044_0001,
    SL_IID_BUFFERQUEUE = 0x5044_0002,
    SL_IID_VOLUME = 0x5044_0003,
    SL_IID_PLAY = 0x5044_0004,
    SL_IID_RECORD = 0x5044_0005,
    SL_IID_SEEK = 0x5044_0006,
    SL_IID_MUTESOLO = 0x5044_0007,
    SL_IID_PRELOADSTATUS = 0x5044_0008,
    SL_IID_ANDROIDSIMPLEBUFFERQUEUE = 0x5044_0009,
    SL_IID_ANDROIDCONFIGURATION = 0x5044_000a,
    SL_IID_ANDROIDEFFECT = 0x5044_000b,
    SL_IID_ANDROIDEFFECTSEND = 0x5044_000c,
    SL_IID_ANDROIDEFFECTCAPABILITIES = 0x5044_000d,
    SL_IID_EQUALIZER = 0x5044_000e,
    SL_IID_ENVIRONMENTALREVERB = 0x5044_000f,
    SL_IID_PRESETREVERB = 0x5044_0010,
    SL_IID_VIRTUALIZER = 0x5044_0011,
    SL_IID_BASSBOOST = 0x5044_0012,
    SL_IID_OUTPUTMIX = 0x5044_0013,
    SL_IID_AUDIODECODERCAPABILITIES = 0x5044_0014,
    SL_IID_AUDIOENCODERCAPABILITIES = 0x5044_0015,
    SL_IID_AUDIOENCODER = 0x5044_0016,
    SL_IID_AUDIOIODEVICECAPABILITIES = 0x5044_0017,
    SL_IID_DEVICEVOLUME = 0x5044_0018,
    SL_IID_DYNAMICINTERFACEMANAGEMENT = 0x5044_0019,
    SL_IID_EFFECTSEND = 0x5044_001a,
    SL_IID_LED = 0x5044_001b,
    SL_IID_METADATAEXTRACTION = 0x5044_001c,
    SL_IID_METADATATRAVERSAL = 0x5044_001d,
    SL_IID_NULL = 0x5044_001e,
    SL_IID_OBJECT = 0x5044_001f,
    SL_IID_PLAYBACKRATE = 0x5044_0020,
    SL_IID_RATEPITCH = 0x5044_0021,
    SL_IID_STREAMINFORMATION = 0x5044_0022,
    SL_IID_VIBRA = 0x5044_0023,
    SL_IID_VISUALIZATION = 0x5044_0024,
    SL_IID_XAUDIO2EFFECTSEND = 0x5044_0025,
    SL_IID_AUDIOPLAYER = 0x5044_0026,
    SL_IID_AUDIORECORDER = 0x5044_0027,
    SL_IID_3DDOPPLER = 0x5044_0028,
    SL_IID_3DGROUPING = 0x5044_0029,
    SL_IID_3DHEADPHONEREFLECTIONS = 0x5044_002a,
    SL_IID_3DLOCATION = 0x5044_002b,
    SL_IID_3DMACROSCOPIC = 0x5044_002c,
    SL_IID_3DSOURCE = 0x5044_002d,
    SL_IID_3DDISTANCEDAMPING = 0x5044_002e,
    SL_IID_3DDISTANCEATTENUATION = 0x5044_002f,
    // The rest of the OpenSL ES 1.0.1 and Android set: the native-bridge proxy
    // for libOpenSLES binds every interface id the platform library exports,
    // and refuses to load (aborting the guest) if one is missing.
    SL_IID_3DCOMMIT = 0x5044_0030,
    SL_IID_DYNAMICSOURCE = 0x5044_0031,
    SL_IID_ENGINECAPABILITIES = 0x5044_0032,
    SL_IID_MIDIMESSAGE = 0x5044_0033,
    SL_IID_MIDIMUTESOLO = 0x5044_0034,
    SL_IID_MIDITEMPO = 0x5044_0035,
    SL_IID_MIDITIME = 0x5044_0036,
    SL_IID_PITCH = 0x5044_0037,
    SL_IID_PREFETCHSTATUS = 0x5044_0038,
    SL_IID_THREADSYNC = 0x5044_0039,
    SL_IID_ANDROIDBUFFERQUEUESOURCE = 0x5044_003a,
    SL_IID_ANDROIDACOUSTICECHOCANCELLATION = 0x5044_003b,
    SL_IID_ANDROIDAUTOMATICGAINCONTROL = 0x5044_003c,
    SL_IID_ANDROIDNOISESUPPRESSION = 0x5044_003d,
}

/// `SLresult slCreateEngine(SLObjectItf*, ...)` — create a usable engine.
#[no_mangle]
pub unsafe extern "C" fn slCreateEngine(
    engine: *mut *mut c_void,
    _num_options: u32,
    _options: *const c_void,
    _num_interfaces: u32,
    _interface_ids: *const *const c_void,
    _interface_required: *const u8,
) -> u32 {
    if engine.is_null() {
        return SL_RESULT_PARAMETER_INVALID;
    }
    *engine = Box::into_raw(Box::new(Obj::new(
        ObjKind::Engine,
        DEFAULT_RATE,
        DEFAULT_CHANNELS,
    ))) as *mut c_void;
    SL_RESULT_SUCCESS
}

// ---------------------------------------------------------------------------
// Version-node anchors
// ---------------------------------------------------------------------------
// These exist only so the shim can serve as the provider of the Bionic sonames
// `libc.so` / `libm.so` / `libdl.so` (see build.rs, which assigns each of these
// symbols to the version node of the same name: LIBC, LIBM, LD). Android `.so`
// files carry a `VERNEED` requiring those nodes; exporting them from the shim
// lets `pengudroid libpath` satisfy that requirement with no extra stub library.
#[no_mangle]
pub static __pengudroid_ver_libc: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_libc_n: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_libc_o: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_libc_p: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_libc_q: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_liblog: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_liblog_r: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_liblog_m: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_libdl_android: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_libstatssocket: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_libartpalette_1: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_heapprofd_api_s: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_zlib_1_2_2: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_zlib_ndk: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_libm: u8 = 0;
#[no_mangle]
pub static __pengudroid_ver_ld: u8 = 0;

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::io::FromRawFd;

    #[test]
    fn bionic_fgets_chk_keeps_stream_in_the_third_argument() {
        unsafe {
            let stream = libc::tmpfile();
            assert!(!stream.is_null());
            let line = b"cpu\n";
            assert_eq!(
                libc::fwrite(line.as_ptr().cast(), 1, line.len(), stream),
                line.len()
            );
            libc::rewind(stream);
            let mut buf = [0 as c_char; 16];
            let result = __fgets_chk(buf.as_mut_ptr(), buf.len() as c_int, stream, buf.len());
            assert_eq!(result, buf.as_mut_ptr());
            assert_eq!(std::ffi::CStr::from_ptr(buf.as_ptr()).to_bytes(), b"cpu\n");
            libc::fclose(stream);
        }
    }

    #[test]
    fn memset_explicit_returns_destination_and_fills_only_requested_bytes() {
        for value in [0, 0x123, -1, c_int::MIN, c_int::MAX] {
            let mut bytes = [0xa5u8; 19];
            let dst = unsafe { bytes.as_mut_ptr().add(3).cast::<c_void>() };
            assert_eq!(unsafe { memset_explicit(dst, value, 13) }, dst);
            assert_eq!(&bytes[..3], &[0xa5; 3]);
            assert_eq!(&bytes[3..16], &[value as u8; 13]);
            assert_eq!(&bytes[16..], &[0xa5; 3]);
        }
    }

    #[test]
    fn memset_explicit_zero_length_does_not_access_destination() {
        let dst = std::ptr::NonNull::<u8>::dangling()
            .as_ptr()
            .cast::<c_void>();
        assert_eq!(unsafe { memset_explicit(dst, 0x55, 0) }, dst);
        let mut bytes = [0xa5u8; 8];
        let dst = bytes.as_mut_ptr().cast::<c_void>();
        assert_eq!(unsafe { memset_explicit(dst, 0, 0) }, dst);
        assert_eq!(bytes, [0xa5; 8]);
    }

    const PLATFORM_OVERRIDE_REJECTIONS: &[(&str, &str)] = &[
        ("ro.build.version.sdk", "33"),
        ("ro.build.version.release", "16"),
        ("ro.build.version.sdk_full", "36.0"),
        ("ro.build.version.release_or_codename", "16"),
        ("ro.build.version.release_or_preview_display", "16"),
        ("ro.build.version.codename", "OldCodename"),
        ("ro.build.fingerprint", "old-image"),
        ("ro.system.build.fingerprint", "old-image"),
        ("ro.product.cpu.abi", "x86"),
        ("ro.product.cpu.abi2", "x86"),
        ("ro.product.cpu.abilist", "x86_64,x86"),
        ("ro.product.cpu.abilist64", "arm64-v8a"),
        ("ro.product.cpu.abilist32", "x86"),
        ("ro.appcompat_override.ro.build.version.sdk", "33"),
        ("ro.appcompat_override.ro.build.version.release", "16"),
        ("ro.appcompat_override.ro.product.cpu.abilist32", "x86"),
        (
            "ro.appcompat_override.ro.appcompat_override.ro.product.cpu.abi",
            "x86",
        ),
    ];

    #[test]
    fn platform_contract_rejects_environment_overrides_without_mutation() {
        let original = default_props_with_overrides([]);
        for &(name, value) in PLATFORM_OVERRIDE_REJECTIONS {
            let key = format!("PENGUDROID_PROP_{name}");
            let failure = std::panic::catch_unwind(|| {
                default_props_with_overrides([(key.clone(), value.to_string())])
            })
            .expect_err("incompatible environment overrides must fail loudly");
            let message = failure
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| failure.downcast_ref::<&str>().copied())
                .unwrap_or("");
            assert!(message.contains(&key), "{message}");

            let mut props = original.clone();
            assert!(apply_property_override(&mut props, name, value).is_err());
            assert_eq!(props, original, "rejection must precede mutation: {name}");
        }
    }

    #[test]
    fn platform_contract_allows_identical_environment_values_and_unrelated_overrides() {
        let original = default_props_with_overrides([]);
        let mut overrides: Vec<_> = original
            .iter()
            .map(|(key, value)| (format!("PENGUDROID_PROP_{key}"), value.clone()))
            .collect();
        overrides.extend([
            (
                "PENGUDROID_PROP_pengudroid.app.target_sdk".into(),
                "33".into(),
            ),
            (
                "PENGUDROID_PROP_ro.appcompat_override.persist.pengu.compat_probe".into(),
                "override".into(),
            ),
        ]);
        let props = default_props_with_overrides(overrides);
        for (key, value) in original {
            assert_eq!(props.get(&key), Some(&value), "{key}");
        }
        assert_eq!(
            props.get("pengudroid.app.target_sdk").map(String::as_str),
            Some("33")
        );
        assert_eq!(
            props
                .get("ro.appcompat_override.persist.pengu.compat_probe")
                .map(String::as_str),
            Some("override")
        );
    }

    #[test]
    fn platform_contract_guards_writes_without_restricting_app_target_sdk() {
        // Isolate the process-global target SDK, property serial and appcompat
        // view from the rest of the parallel test harness.
        const CHILD: &str = "PENGUDROID_TEST_PLATFORM_CONTRACT_CHILD";
        if std::env::var(CHILD).as_deref() != Ok("1") {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::platform_contract_guards_writes_without_restricting_app_target_sdk",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("BIONIC_APPCOMPAT_OVERRIDE", "1")
                .env_remove("PENGUDROID_ROOT")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let setters: [unsafe extern "C" fn(*const c_char, *const c_char) -> c_int; 2] =
            [__system_property_set, property_set];
        for &(name, value) in PLATFORM_OVERRIDE_REJECTIONS {
            let before = get_prop(name);
            let serial = prop_serial();
            assert!(
                std::panic::catch_unwind(|| set_prop(name, value)).is_err(),
                "{name}"
            );
            assert_eq!(get_prop(name), before, "{name}");
            assert_eq!(
                prop_serial(),
                serial,
                "rejected Rust write changed serial: {name}"
            );
            let cname = CString::new(name).unwrap();
            let cvalue = CString::new(value).unwrap();
            for setter in setters {
                unsafe {
                    *libc::__errno_location() = 0;
                    assert_eq!(setter(cname.as_ptr(), cvalue.as_ptr()), -1, "{name}");
                    assert_eq!(*libc::__errno_location(), libc::EPERM, "{name}");
                }
                assert_eq!(get_prop(name), before, "{name}");
                assert_eq!(
                    prop_serial(),
                    serial,
                    "rejected C write changed serial: {name}"
                );
            }
        }

        for name in [
            "ro.build.version.sdk",
            "ro.build.version.release",
            "ro.product.cpu.abilist32",
        ] {
            let value = get_prop(name).unwrap();
            set_prop(name, &value);
            let cname = CString::new(name).unwrap();
            let cvalue = CString::new(value).unwrap();
            for setter in setters {
                assert_eq!(
                    unsafe { setter(cname.as_ptr(), cvalue.as_ptr()) },
                    0,
                    "{name}"
                );
            }
        }
        for target in [23, 33, 36, 37, 38, 10_000] {
            assert!(unsafe { android_set_application_target_sdk_version(target) });
            assert_eq!(
                unsafe { android_get_application_target_sdk_version() },
                target as c_int
            );
            assert_eq!(
                unsafe { __loader_android_get_application_target_sdk_version() },
                target as c_int
            );
            assert_eq!(unsafe { android_get_device_api_level() }, ANDROID_API_LEVEL);
            assert_eq!(
                get_prop("ro.build.version.sdk"),
                Some(ANDROID_API_LEVEL.to_string())
            );
        }
        assert!(unsafe { __loader_android_set_application_target_sdk_version(0) });
        assert_eq!(
            unsafe { android_get_application_target_sdk_version() },
            ANDROID_API_LEVEL
        );

        for (name, expected) in [
            ("ro.build.version.sdk", ANDROID_API_LEVEL.to_string()),
            ("ro.product.cpu.abilist", "x86_64".into()),
            ("ro.product.cpu.abilist32", "".into()),
        ] {
            let cname = CString::new(name).unwrap();
            let mut value = [0 as c_char; PROP_VALUE_MAX];
            let pi = unsafe { __system_property_find(cname.as_ptr()) };
            assert!(!pi.is_null(), "{name}");
            unsafe {
                __system_property_read(pi, std::ptr::null_mut(), value.as_mut_ptr());
            }
            assert_eq!(
                unsafe { CStr::from_ptr(value.as_ptr()) }.to_str().unwrap(),
                expected
            );
        }
        set_prop("persist.pengu.compat_probe", "base");
        set_prop(
            "ro.appcompat_override.persist.pengu.compat_probe",
            "override",
        );
        assert_eq!(
            get_prop("persist.pengu.compat_probe").as_deref(),
            Some("override")
        );
    }

    #[test]
    fn image_version_identity_includes_full_sdk_and_preserves_host_device() {
        let mut props = default_props();
        let text = format!(
            "# image identity\n ro.build.version.sdk = {ANDROID_API_LEVEL}\nro.build.version.sdk_full={ANDROID_API_LEVEL}.0\nro.build.version.release={ANDROID_RELEASE}\nro.build.version.all_codenames=REL\nro.build.version.incremental=image-build\nro.product.model=Image Device\nro.product.cpu.abilist=arm64-v8a\nro.product.cpu.abilist32=armeabi-v7a\n"
        );
        overlay_version_properties(&mut props, &text).expect("supported image identity");
        assert_eq!(
            props.get("ro.build.version.sdk_full"),
            Some(&format!("{ANDROID_API_LEVEL}.0"))
        );
        assert_eq!(
            props.get("ro.build.version.sdk"),
            Some(&ANDROID_API_LEVEL.to_string())
        );
        assert_eq!(
            props.get("ro.build.version.release").map(String::as_str),
            Some(ANDROID_RELEASE)
        );
        assert_eq!(
            props
                .get("ro.build.version.incremental")
                .map(String::as_str),
            Some("image-build")
        );
        // The Pixel 11 compatibility profile is applied after the image's version
        // metadata, and it owns the product identity, not the runtime ABI.
        assert_eq!(
            props.get("ro.product.model").map(String::as_str),
            Some("Pixel 11")
        );
        assert_eq!(
            props.get("ro.product.cpu.abilist").map(String::as_str),
            Some("x86_64")
        );
        assert_eq!(
            props.get("ro.product.cpu.abilist32").map(String::as_str),
            Some("")
        );
    }

    #[test]
    fn image_version_identity_rejects_other_platforms_before_mutation() {
        let original = default_props();
        for (sdk, release) in [
            (33, "13"),
            (36, "16"),
            (38, "18"),
            (ANDROID_API_LEVEL, "16"),
        ] {
            let mut props = original.clone();
            let text = format!("ro.build.version.sdk={sdk}\nro.build.version.release={release}\n");
            let error = overlay_version_properties(&mut props, &text).unwrap_err();
            assert!(error.contains("x86_64 only"), "{error}");
            assert!(error.contains("ro.build.version."), "{error}");
            assert_eq!(
                props, original,
                "a rejected image must not partially change properties"
            );
        }
    }

    #[test]
    fn image_version_identity_requires_explicit_sdk_and_release() {
        let original = default_props();
        for text in [
            String::new(),
            format!("# ro.build.version.sdk={ANDROID_API_LEVEL}\nro.build.version.release={ANDROID_RELEASE}\n"),
            format!("ro.build.version.sdk={ANDROID_API_LEVEL}\n"),
            format!("ro.build.version.sdk=\nro.build.version.release={ANDROID_RELEASE}\n"),
        ] {
            let mut props = original.clone();
            let error = overlay_version_properties(&mut props, &text).unwrap_err();
            assert!(error.contains("ro.build.version."), "{error}");
            assert_eq!(props, original, "defaults must not conceal missing image identity");
        }
    }

    #[test]
    fn image_version_identity_rejects_inconsistent_full_sdk() {
        let original = default_props();
        for value in ["33.0", "36.0", "", "37", "37.x", "37.0.1"] {
            let mut props = original.clone();
            let text = format!(
                "ro.build.version.sdk={ANDROID_API_LEVEL}\nro.build.version.release={ANDROID_RELEASE}\nro.build.version.sdk_full={value}\n"
            );
            let error = overlay_version_properties(&mut props, &text).unwrap_err();
            assert!(error.contains("ro.build.version.sdk_full"), "{error}");
            assert_eq!(props, original);
        }
    }

    #[test]
    fn log_line_format() {
        assert_eq!(
            format_log_line(ANDROID_LOG_INFO, "MyTag", "hello"),
            "[pengudroid:log] INFO MyTag: hello"
        );
        assert_eq!(
            format_log_line(ANDROID_LOG_ERROR, "T", "boom"),
            "[pengudroid:log] ERROR T: boom"
        );
        // Unknown priorities degrade to "UNKNOWN" rather than panicking.
        assert_eq!(
            format_log_line(42, "T", "x"),
            "[pengudroid:log] UNKNOWN T: x"
        );
    }

    #[test]
    fn verbose_and_debug_logging_are_opt_in() {
        assert!(!log_priority_enabled(ANDROID_LOG_VERBOSE, false));
        assert!(!log_priority_enabled(ANDROID_LOG_DEBUG, false));
        assert!(log_priority_enabled(ANDROID_LOG_VERBOSE, true));
        assert!(log_priority_enabled(ANDROID_LOG_DEBUG, true));
        for prio in [
            ANDROID_LOG_INFO,
            ANDROID_LOG_WARN,
            ANDROID_LOG_ERROR,
            ANDROID_LOG_FATAL,
        ] {
            assert!(log_priority_enabled(prio, false));
        }
        assert!(!log_tag_priority_enabled(
            ANDROID_LOG_INFO,
            "VelocityTracker",
            false
        ));
        assert!(log_tag_priority_enabled(
            ANDROID_LOG_ERROR,
            "VelocityTracker",
            false
        ));
        assert!(log_tag_priority_enabled(
            ANDROID_LOG_INFO,
            "VelocityTracker",
            true
        ));
    }

    #[test]
    fn troika_card_payload_logger_is_never_forwarded() {
        assert!(!log_tag_priority_enabled(ANDROID_LOG_INFO, "MfcReadWriterImpl", false));
        assert!(!log_tag_priority_enabled(ANDROID_LOG_ERROR, "MfcReadWriterImpl", true));
    }

    #[test]
    fn ctype_table_matches_bionic_flags() {
        // Android callers load the exported pointer before indexing it.
        let table = unsafe { _ctype_ };
        assert_eq!(table, BIONIC_CTYPE.as_ptr());
        assert_eq!(unsafe { *table }, 0); // EOF
        let at = |c: u8| unsafe { *table.add(c as usize + 1) };
        assert_eq!(at(b'A'), CTYPE_U | CTYPE_X);
        assert_eq!(at(b'f'), CTYPE_L | CTYPE_X);
        assert_eq!(at(b'0'), CTYPE_N | CTYPE_X);
        assert_eq!(at(b'g'), CTYPE_L);
        assert_eq!(at(b' '), CTYPE_S | CTYPE_B);
        assert_eq!(at(b'\t'), CTYPE_C | CTYPE_S | CTYPE_B);
        assert_eq!(at(b'!'), CTYPE_P);
        assert_eq!(at(0x7f), CTYPE_C);
    }

    #[test]
    fn sysconf_translates_bionic_names() {
        // Bionic's `_SC_PAGESIZE` (0x27) and `_SC_PAGE_SIZE` (0x28) must reach
        // glibc's `_SC_PAGESIZE` (30).
        assert_eq!(translate_sysconf_name(0x27), 30);
        assert_eq!(translate_sysconf_name(0x28), 30);
        // glibc's own `_SC_PAGESIZE` (30) is not a Bionic name this table
        // translates, so a glibc caller's value passes through unchanged.
        assert_eq!(translate_sysconf_name(30), 30);
        // Unknown names pass through.
        assert_eq!(translate_sysconf_name(12345), 12345);
    }

    #[test]
    fn sysconf_answers_the_page_size() {
        // The translation must reach the real `sysconf`, not recurse into the
        // shim's own definition.
        assert_eq!(unsafe { sysconf(0x27) }, 4096);
    }

    #[test]
    fn defaults_contain_sdk() {
        let props = default_props();
        let sdk = ANDROID_API_LEVEL.to_string();
        assert_eq!(
            props.get("ro.build.version.sdk").map(String::as_str),
            Some(sdk.as_str())
        );
        assert_eq!(
            props.get("ro.build.version.sdk_full"),
            Some(&format!("{ANDROID_API_LEVEL}.0"))
        );
        for key in [
            "ro.build.version.release",
            "ro.build.version.release_or_codename",
            "ro.build.version.release_or_preview_display",
        ] {
            assert_eq!(
                props.get(key).map(String::as_str),
                Some(ANDROID_RELEASE),
                "{key}"
            );
        }
        let fingerprint = format!("google/pixel11/pixel11:{ANDROID_RELEASE}/CP2A.260605.012/eng.pengudroid:user/release-keys");
        for key in ["ro.build.fingerprint", "ro.system.build.fingerprint"] {
            assert_eq!(props.get(key), Some(&fingerprint), "{key}");
        }
        assert_eq!(
            props.get("ro.product.model").map(String::as_str),
            Some("Pixel 11")
        );
        assert_eq!(
            props.get("ro.product.manufacturer").map(String::as_str),
            Some("Google")
        );
        assert_eq!(props.get("ro.build.type").map(String::as_str), Some("user"));
        assert_eq!(
            props.get("ro.build.tags").map(String::as_str),
            Some("release-keys")
        );
        assert_eq!(props.get("ro.debuggable").map(String::as_str), Some("0"));
        assert_eq!(props.get("ro.secure").map(String::as_str), Some("1"));
        for key in [
            "ro.product.cpu.abilist",
            "ro.product.cpu.abilist64",
            "ro.product.cpu.abi",
        ] {
            assert_eq!(props.get(key).map(String::as_str), Some("x86_64"), "{key}");
        }
        assert_eq!(
            props.get("ro.product.cpu.abilist32").map(String::as_str),
            Some("")
        );
        assert_eq!(
            props.get("ro.hardware").map(String::as_str),
            Some("pengudroid")
        );
    }

    #[test]
    fn prop_get_set_roundtrip() {
        // An existing default is readable.
        assert_eq!(
            get_prop("ro.build.version.sdk"),
            Some(ANDROID_API_LEVEL.to_string())
        );

        // A brand-new key round-trips.
        set_prop("pengudroid.test.key", "value-42");
        assert_eq!(get_prop("pengudroid.test.key").as_deref(), Some("value-42"));

        // Overwriting works too.
        set_prop("pengudroid.test.key", "value-43");
        assert_eq!(get_prop("pengudroid.test.key").as_deref(), Some("value-43"));

        // Unknown keys are absent.
        assert_eq!(get_prop("pengudroid.test.does-not-exist"), None);
    }

    #[test]
    fn ashmem_create_and_size() {
        let fd = create_ashmem("test", 4096).expect("create_ashmem");
        assert!(fd >= 0);

        // Own the fd so it is closed at end of scope, but query it first.
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        assert_eq!(file.metadata().expect("metadata").len(), 4096);

        // The C entry point agrees about the size.
        assert_eq!(unsafe { ashmem_get_size_region(fd) }, 4096);
    }

    #[test]
    fn ashmem_rejects_zero_size() {
        assert!(create_ashmem("test", 0).is_err());
        assert_eq!(unsafe { ashmem_create_region(std::ptr::null(), 0) }, -1);
    }

    #[test]
    fn ashmem_read_only_protection_seals_future_writers() {
        let fd = unsafe { ashmem_create_region(c"readonly-test".as_ptr(), 4096) };
        assert!(fd >= 0);
        let legacy = ashmem_legacy::matches(fd);
        let _file = unsafe { std::fs::File::from_raw_fd(fd) };
        unsafe {
            let writer = libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            );
            assert_ne!(writer, libc::MAP_FAILED);
            assert_eq!(ashmem_set_prot_region(fd, libc::PROT_READ), 0);
            if !legacy {
                let seals = libc::fcntl(fd, libc::F_GET_SEALS);
                assert!(seals >= 0 && seals & libc::F_SEAL_FUTURE_WRITE != 0);
            }
            // A producer may retain its original writable mapping, while
            // consumers and duplicated descriptors cannot acquire a new one.
            *(writer as *mut u8) = 42;
            let duplicate = libc::dup(fd);
            assert!(duplicate >= 0);
            let denied = libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                duplicate,
                0,
            );
            assert_eq!(denied, libc::MAP_FAILED);
            assert_eq!(*libc::__errno_location(), libc::EPERM);
            let reader = libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ,
                libc::MAP_SHARED,
                duplicate,
                0,
            );
            assert_ne!(reader, libc::MAP_FAILED);
            assert_eq!(*(reader as *const u8), 42);
            assert_eq!(
                ashmem_set_prot_region(duplicate, libc::PROT_READ | libc::PROT_WRITE),
                -1
            );
            if !legacy {
                assert_eq!(*libc::__errno_location(), libc::EINVAL);
            }
            libc::munmap(reader, 4096);
            libc::munmap(writer, 4096);
            libc::close(duplicate);
            assert_eq!(ashmem_set_prot_region(-1, libc::PROT_READ), -1);
            assert_eq!(*libc::__errno_location(), libc::EBADF);
        }
    }

    #[test]
    fn ashmem_pin_and_unpin() {
        let fd = create_ashmem("pin-test", 128).expect("create_ashmem");
        assert_eq!(unsafe { ashmem_pin_region(fd, 0, 128) }, 0);
        // Unpin is a no-op that reports success.
        assert_eq!(unsafe { ashmem_unpin_region(fd, 0, 128) }, 0);
        // Region is still readable/sized.
        assert_eq!(unsafe { ashmem_get_size_region(fd) }, 128);
        unsafe { libc::close(fd) };
    }

    #[test]
    fn c_property_get_copies_value() {
        let name = CString::new("ro.build.version.sdk").unwrap();
        let mut buf = [0 as c_char; PROP_VALUE_MAX];

        let n = unsafe { __system_property_get(name.as_ptr(), buf.as_mut_ptr()) };
        assert_eq!(n as usize, ANDROID_API_LEVEL.to_string().len());

        let got = unsafe { CStr::from_ptr(buf.as_ptr()) };
        assert_eq!(got.to_str().unwrap(), ANDROID_API_LEVEL.to_string());
    }

    #[test]
    fn c_property_get_unknown_is_empty() {
        let name = CString::new("pengudroid.absent.prop").unwrap();
        let mut buf = [0x7f as c_char; PROP_VALUE_MAX];

        let n = unsafe { __system_property_get(name.as_ptr(), buf.as_mut_ptr()) };
        assert_eq!(n, 0);
        assert_eq!(buf[0], 0, "value buffer is NUL-terminated");
    }

    #[test]
    fn c_property_set_then_get() {
        let name = CString::new("pengudroid.c.set").unwrap();
        let value = CString::new("from-c").unwrap();
        assert_eq!(
            unsafe { __system_property_set(name.as_ptr(), value.as_ptr()) },
            0
        );

        let mut buf = [0 as c_char; PROP_VALUE_MAX];
        let n = unsafe { __system_property_get(name.as_ptr(), buf.as_mut_ptr()) };
        assert_eq!(n, 6);
        assert_eq!(
            unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap(),
            "from-c"
        );
    }

    #[test]
    fn c_property_get_truncates_to_prop_value_max() {
        let name = CString::new("pengudroid.c.long").unwrap();
        let long = "x".repeat(PROP_VALUE_MAX * 2);
        set_prop("pengudroid.c.long", &long);

        let mut buf = [0 as c_char; PROP_VALUE_MAX];
        let n = unsafe { __system_property_get(name.as_ptr(), buf.as_mut_ptr()) };
        assert_eq!(n as usize, PROP_VALUE_MAX - 1);
        assert_eq!(buf[PROP_VALUE_MAX - 1], 0, "always NUL-terminated");
    }

    #[test]
    fn identity_reports_api_37() {
        assert_eq!(unsafe { android_get_device_api_level() }, ANDROID_API_LEVEL);
        assert_eq!(
            unsafe { android_get_application_target_sdk_version() },
            ANDROID_API_LEVEL
        );
        assert_eq!(
            get_prop("ro.build.version.sdk"),
            Some(ANDROID_API_LEVEL.to_string())
        );
        assert_eq!(
            get_prop("ro.build.version.release").as_deref(),
            Some(ANDROID_RELEASE)
        );
    }

    #[test]
    fn null_pointers_are_handled_gracefully() {
        let mut buf = [0 as c_char; PROP_VALUE_MAX];
        // Null name -> 0, no crash.
        assert_eq!(
            unsafe { __system_property_get(std::ptr::null(), buf.as_mut_ptr()) },
            0
        );
        // Null value pointer -> 0, no crash.
        let name = CString::new("ro.hardware").unwrap();
        assert_eq!(
            unsafe { __system_property_get(name.as_ptr(), std::ptr::null_mut()) },
            0
        );
        // Null name for set -> -1.
        assert_eq!(
            unsafe { __system_property_set(std::ptr::null(), std::ptr::null()) },
            -1
        );
        // Null fmt for log -> negative, no crash.
        #[cfg(has_variadic_log)]
        assert!(
            unsafe { __android_log_print(ANDROID_LOG_INFO, std::ptr::null(), std::ptr::null()) }
                < 0
        );
    }

    #[cfg(has_variadic_log)]
    #[test]
    fn log_print_expands_format() {
        let tag = CString::new("Fmt").unwrap();
        let fmt = CString::new("x=%d s=%s").unwrap();
        let word = CString::new("ok").unwrap();
        let n = unsafe {
            __android_log_print(
                ANDROID_LOG_INFO,
                tag.as_ptr(),
                fmt.as_ptr(),
                42 as c_int,
                word.as_ptr(),
            )
        };
        assert_eq!(n, "x=42 s=ok".len() as c_int);
    }

    #[cfg(has_variadic_log)]
    #[test]
    fn log_print_handles_long_formats() {
        // Longer than the C shim's stack buffer: exercises the heap path.
        let tag = CString::new("Long").unwrap();
        let fmt = CString::new("padding: %s").unwrap();
        let payload = CString::new("p".repeat(4096)).unwrap();
        let n = unsafe {
            __android_log_print(
                ANDROID_LOG_INFO,
                tag.as_ptr(),
                fmt.as_ptr(),
                payload.as_ptr(),
            )
        };
        assert_eq!(n as usize, "padding: ".len() + 4096);
    }

    #[test]
    fn errno_pointer_matches_glibc() {
        let p = unsafe { __errno() };
        assert!(!p.is_null());
        assert_eq!(p, unsafe { libc::__errno_location() });

        // A write through the returned pointer is visible via glibc's accessor.
        unsafe { *p = 42 };
        assert_eq!(unsafe { *libc::__errno_location() }, 42);
    }

    #[test]
    fn property_get_uses_default_for_unknown() {
        let name = CString::new("pengudroid.property_get.absent").unwrap();
        let default = CString::new("fallback").unwrap();
        let mut buf = [0 as c_char; PROP_VALUE_MAX];

        let n = unsafe { property_get(name.as_ptr(), buf.as_mut_ptr(), default.as_ptr()) };
        assert_eq!(n, "fallback".len() as c_int);
        assert_eq!(
            unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap(),
            "fallback"
        );
    }

    #[test]
    fn property_get_reads_known_value() {
        let name = CString::new("ro.build.version.sdk").unwrap();
        let default = CString::new("ignored").unwrap();
        let mut buf = [0 as c_char; PROP_VALUE_MAX];

        let n = unsafe { property_get(name.as_ptr(), buf.as_mut_ptr(), default.as_ptr()) };
        assert_eq!(n as usize, ANDROID_API_LEVEL.to_string().len());
        assert_eq!(
            unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap(),
            ANDROID_API_LEVEL.to_string()
        );
    }

    #[test]
    fn ashmem_set_size_resizes_region() {
        let fd = create_ashmem("resize-test", 64).expect("create_ashmem");

        assert_eq!(unsafe { ashmem_set_size(fd, 4096) }, 0);
        assert_eq!(unsafe { libc::lseek(fd, 0, libc::SEEK_END) }, 4096);

        // A zero size is rejected.
        assert_eq!(unsafe { ashmem_set_size(fd, 0) }, -1);

        unsafe { libc::close(fd) };
    }

    #[test]
    fn property_serial_increases_on_set() {
        let before = prop_serial();
        set_prop("pengudroid.serial.test", "one");
        let after_safe = prop_serial();
        assert!(after_safe > before, "safe set_prop must bump the serial");

        let name = CString::new("pengudroid.serial.test").unwrap();
        let value = CString::new("two").unwrap();
        assert_eq!(
            unsafe { __system_property_set(name.as_ptr(), value.as_ptr()) },
            0
        );
        let after_c = prop_serial();
        assert!(
            after_c > after_safe,
            "C __system_property_set must bump the serial"
        );

        // `__system_property_serial` reports the same counter.
        assert_eq!(
            unsafe { __system_property_serial(std::ptr::null()) },
            after_c
        );
    }

    #[test]
    fn loggable_queries_report_one() {
        let tag = CString::new("PenguDroid").unwrap();
        assert_eq!(
            unsafe { __android_log_is_loggable(ANDROID_LOG_INFO, tag.as_ptr(), ANDROID_LOG_INFO) },
            1
        );
        assert_eq!(
            unsafe {
                __android_log_is_loggable_len(ANDROID_LOG_INFO, tag.as_ptr(), 9, ANDROID_LOG_INFO)
            },
            1
        );
    }

    #[test]
    fn asset_manager_from_java_is_non_null() {
        let mgr = unsafe {
            crate::android_native::AAssetManager_fromJava(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert!(!mgr.is_null());
    }

    #[test]
    fn strlen_chk_returns_length() {
        let s = CString::new("hello").unwrap();
        // Plenty of headroom: the length is reported directly.
        assert_eq!(unsafe { __strlen_chk(s.as_ptr(), 16) }, 5);
        // Bionic fails when `strlen(s) >= s_len`, so the bound has to be at
        // least one more than the length (the NUL has to fit).
        assert_eq!(unsafe { __strlen_chk(s.as_ptr(), 6) }, 5);

        // NOTE: the abort path (`slen` <= the length) is intentionally not
        // exercised here — `libc::abort()` would tear down the test runner.
    }

    #[test]
    fn strchr_chk_finds_char_and_nul() {
        let s = CString::new("hello").unwrap();

        // A present character resolves to a pointer into the buffer.
        let found = unsafe { __strchr_chk(s.as_ptr(), 'l' as c_int, 16) };
        assert_eq!(found, unsafe { s.as_ptr().add(2) } as *mut c_char);

        // Searching for an absent character while a NUL is in range is null.
        assert!(unsafe { __strchr_chk(s.as_ptr(), 'z' as c_int, 16) }.is_null());

        // `c == 0` yields the terminating NUL itself.
        assert_eq!(
            unsafe { __strchr_chk(s.as_ptr(), 0, 16) },
            unsafe { s.as_ptr().add(5) } as *mut c_char
        );
    }

    #[test]
    fn strrchr_chk_returns_last_occurrence() {
        let s = CString::new("hello").unwrap();
        let last = unsafe { __strrchr_chk(s.as_ptr(), 'l' as c_int, 16) };
        assert_eq!(last, unsafe { s.as_ptr().add(3) } as *mut c_char);
        assert!(unsafe { __strrchr_chk(s.as_ptr(), 'z' as c_int, 16) }.is_null());
    }

    #[test]
    fn memchr_chk_finds_byte_within_bound() {
        let s = CString::new("hello").unwrap();
        let found = unsafe { __memchr_chk(s.as_ptr() as *const c_void, 'l' as c_int, 4, 16) };
        assert_eq!(found, unsafe { s.as_ptr().add(2) } as *mut c_void);

        // A byte past the searched range (`n`) is not found.
        assert!(
            unsafe { __memchr_chk(s.as_ptr() as *const c_void, 'o' as c_int, 4, 16) }.is_null()
        );
    }

    #[test]
    fn sf_array_matches_bionic_abi() {
        fn storage_size<T>(_: *const T) -> usize {
            std::mem::size_of::<T>()
        }
        let expected = if cfg!(target_pointer_width = "32") { 252 } else { 456 };
        assert_eq!(storage_size(&raw const __sF), expected);
    }

    #[test]
    fn only_enabled_art_jit_cache_requests_are_probed() {
        unsafe {
            assert!(is_art_jit_cache(c"jit-cache".as_ptr(), Some("1")));
            assert!(!is_art_jit_cache(c"jit-cache".as_ptr(), Some("0")));
            assert!(!is_art_jit_cache(c"jit-cache".as_ptr(), None));
            assert!(!is_art_jit_cache(c"other".as_ptr(), Some("1")));
            assert!(!is_art_jit_cache(std::ptr::null(), Some("1")));
        }
    }

    #[cfg(not(target_arch = "arm"))]
    #[test]
    fn jit_cache_probe_leaves_size_and_fd_untouched() {
        unsafe {
            let fd = libc::memfd_create(c"probe-test".as_ptr(), libc::MFD_CLOEXEC);
            assert!(fd >= 0);
            let file = std::fs::File::from_raw_fd(fd);
            let result = probe_jit_cache_rx(fd);
            assert!(matches!(result, Ok(()) | Err(libc::EACCES | libc::EPERM)));
            assert_eq!(file.metadata().unwrap().len(), 0);
            assert_eq!(checked_jit_cache_fd(fd, Ok(())), fd);
            assert_eq!(checked_jit_cache_fd(fd, Err(libc::ENOMEM)), fd);
            file.set_len(4096).unwrap();
        }
    }

    #[cfg(not(target_arch = "arm"))]
    #[test]
    fn jit_cache_permission_denial_closes_fd_and_reports_errno() {
        for error in [libc::EACCES, libc::EPERM] {
            unsafe {
                let mut pipe = [-1; 2];
                assert_eq!(libc::pipe2(pipe.as_mut_ptr(), libc::O_NONBLOCK), 0);
                let mut reader = std::fs::File::from_raw_fd(pipe[0]);
                assert_eq!(checked_jit_cache_fd(pipe[1], Err(error)), -1);
                assert_eq!(*libc::__errno_location(), error);
                // EOF proves the write end was closed, even if its number is reused.
                assert_eq!(std::io::Read::read(&mut reader, &mut [0]).unwrap(), 0);
            }
        }
    }

    #[test]
    fn env_flag_parses_truthy_and_falsy() {
        for v in [Some("1"), Some("true"), Some("YES")] {
            assert!(env_flag(v), "{v:?} must be truthy");
        }
        for v in [None, Some("0"), Some("no"), Some("maybe")] {
            assert!(!env_flag(v), "{v:?} must be falsy");
        }
    }

    #[test]
    fn bionic_stream_index_maps_standard_streams() {
        let base = (&raw const __sF) as usize;
        assert_eq!(bionic_stream_index(base), Some(0));
        assert_eq!(bionic_stream_index(base + BIONIC_FILE_SIZE), Some(1));
        assert_eq!(bionic_stream_index(base + 2 * BIONIC_FILE_SIZE), Some(2));
        assert_eq!(bionic_stream_index(base + 3 * BIONIC_FILE_SIZE), None);
        assert_eq!(bionic_stream_index(base - 1), None);
        assert_eq!(bionic_stream_index(base + 1024), None);
    }

    #[test]
    fn cxa_atexit_is_noop_when_suppressed() {
        const KEY: &str = "PENGUDROID_SUPPRESS_DESTRUCTORS";

        /// Restores the variable on drop, even on panic.
        struct EnvGuard(Option<std::ffi::OsString>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(v) => std::env::set_var(KEY, v),
                    None => std::env::remove_var(KEY),
                }
            }
        }

        let _guard = EnvGuard(std::env::var_os(KEY));
        std::env::set_var(KEY, "1");

        unsafe extern "C" fn cb(_: *mut c_void) {}
        let rc = unsafe { __cxa_atexit(Some(cb), std::ptr::null_mut(), std::ptr::null_mut()) };
        assert_eq!(rc, 0, "suppressed __cxa_atexit must report success");
    }

    #[test]
    fn fputs_accepts_bionic_stdout_pointer() {
        let base = (&raw const __sF) as usize;
        let stdout = (base + BIONIC_FILE_SIZE) as *mut c_void;
        let s = CString::new("x").unwrap();
        let rc = unsafe { fputs(s.as_ptr(), stdout) };
        assert!(rc >= 0, "fputs via __sF stdout failed: {rc}");
    }

    /// Drive the same call chain the C fixture uses, through the vtable
    /// pointers, without enqueuing (which would spawn an audio process).
    #[test]
    fn opensl_object_model() {
        unsafe {
            let mut engine: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                slCreateEngine(
                    &mut engine,
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                ),
                SL_RESULT_SUCCESS
            );
            assert!(!engine.is_null());

            // An SLObjectItf is a pointer to a vtable pointer.
            let object_vt = &*(*(engine as *const *const SLObjectItf_));
            assert_eq!((object_vt.Realize.unwrap())(engine, 0), SL_RESULT_SUCCESS);

            let mut state = 0u32;
            assert_eq!(
                (object_vt.GetState.unwrap())(engine, &mut state),
                SL_RESULT_SUCCESS
            );
            assert_eq!(state, SL_OBJECT_STATE_REALIZED);

            let mut engine_itf: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (object_vt.GetInterface.unwrap())(engine, SL_IID_ENGINE.0.cast(), &mut engine_itf,),
                SL_RESULT_SUCCESS
            );
            assert!(!engine_itf.is_null());
            let engine_vt = &*(*(engine_itf as *const *const SLEngineItf_));

            let mut mix: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (engine_vt.CreateOutputMix.unwrap())(
                    engine_itf,
                    &mut mix,
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                ),
                SL_RESULT_SUCCESS
            );
            assert!(!mix.is_null());

            // 48 kHz stereo, Android simple buffer queue source.
            let mut locator = SLDataLocatorAndroidSimpleBufferQueue {
                locator_type: SL_DATALOCATOR_ANDROIDSIMPLEBUFFERQUEUE,
                num_buffers: 2,
            };
            let mut format = SLDataFormatPcm {
                format_type: SL_DATAFORMAT_PCM,
                num_channels: 2,
                samples_per_sec: 48_000_000,
                bits_per_sample: 16,
                container_size: 16,
                channel_mask: 3,
                endianness: 2,
            };
            let mut source = SLDataSource {
                p_locator: &mut locator as *mut _ as *mut c_void,
                p_format: &mut format as *mut _ as *mut c_void,
            };
            let mut sink = SLDataSink {
                p_locator: std::ptr::null_mut(),
                p_format: std::ptr::null_mut(),
            };

            let mut player: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (engine_vt.CreateAudioPlayer.unwrap())(
                    engine_itf,
                    &mut player,
                    &mut source,
                    &mut sink,
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                ),
                SL_RESULT_SUCCESS
            );
            assert!(!player.is_null());

            let player_vt = &*(*(player as *const *const SLObjectItf_));
            assert_eq!((player_vt.Realize.unwrap())(player, 0), SL_RESULT_SUCCESS);

            let mut play_itf: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (player_vt.GetInterface.unwrap())(player, SL_IID_PLAY.0.cast(), &mut play_itf,),
                SL_RESULT_SUCCESS
            );
            let play_vt = &*(*(play_itf as *const *const SLPlayItf_));
            assert_eq!(
                (play_vt.SetPlayState.unwrap())(play_itf, SL_PLAYSTATE_PLAYING),
                SL_RESULT_SUCCESS
            );
            let mut play_state = 0u32;
            assert_eq!(
                (play_vt.GetPlayState.unwrap())(play_itf, &mut play_state),
                SL_RESULT_SUCCESS
            );
            assert_eq!(play_state, SL_PLAYSTATE_PLAYING);

            let mut bq_itf: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (player_vt.GetInterface.unwrap())(
                    player,
                    SL_IID_ANDROIDSIMPLEBUFFERQUEUE.0.cast(),
                    &mut bq_itf,
                ),
                SL_RESULT_SUCCESS
            );
            let bq_vt = &*(*(bq_itf as *const *const SLAndroidSimpleBufferQueueItf_));
            // Invalid arguments must be rejected before any sink is spawned.
            assert_eq!(
                (bq_vt.Enqueue.unwrap())(bq_itf, std::ptr::null(), 0),
                SL_RESULT_PARAMETER_INVALID
            );

            // Unknown interfaces are refused rather than returning garbage.
            let mut unsupported: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (player_vt.GetInterface.unwrap())(player, SL_IID_RECORD.0.cast(), &mut unsupported,),
                SL_RESULT_FEATURE_UNSUPPORTED
            );

            (player_vt.Destroy.unwrap())(player);
            (object_vt.Destroy.unwrap())(mix);
            (object_vt.Destroy.unwrap())(engine);
        }
    }

    #[test]
    fn bionic_sigset_roundtrips_through_glibc() {
        // Signal n is bit n-1 in both libcs, so the widening must be lossless.
        let mask: BionicSigset = 0b1011;
        let g = sigset_to_glibc(mask);
        assert_eq!(sigset_from_glibc(&g), mask);

        // Every one of the 64 signals survives the round trip.
        let all = BionicSigset::MAX;
        assert_eq!(sigset_from_glibc(&sigset_to_glibc(all)), all);
    }

    #[test]
    fn bionic_sigset_set_operations() {
        let mut set: BionicSigset = 0;
        unsafe {
            assert_eq!(sigaddset(&mut set, 9), 0); // SIGKILL
            assert_eq!(sigismember(&set, 9), 1);
            assert_eq!(sigismember(&set, 8), 0);
            assert_eq!(sigdelset(&mut set, 9), 0);
            assert_eq!(sigismember(&set, 9), 0);
            assert_eq!(sigaddset(&mut set, 0), -1);
            assert_eq!(sigaddset(&mut set, 65), -1);
            assert_eq!(sigfillset(&mut set), 0);
            assert_eq!(set, BionicSigset::MAX);
            assert_eq!(sigemptyset(&mut set), 0);
            assert_eq!(set, 0);
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn bionic_sigaction_layout_is_32_bytes() {
        // Bionic's `struct sigaction` is 32 bytes on LP64. If this ever changes,
        // glibc's 152-byte version starts scribbling over guest memory again.
        assert_eq!(std::mem::size_of::<BionicSigAction>(), 32);
        assert_eq!(std::mem::align_of::<BionicSigAction>(), 8);

        let act = BionicSigAction {
            sa_handler: 0x1234,
            sa_mask: 0b10,
            sa_flags: 0x0400_0004,
            _pad: 0,
            sa_restorer: 0,
        };
        let g = sigaction_to_glibc(&act);
        assert_eq!(g.sa_sigaction, 0x1234);
        assert_eq!(g.sa_flags, 0x0400_0004);
        let back = sigaction_from_glibc(&g);
        assert_eq!(back.sa_handler, act.sa_handler);
        assert_eq!(back.sa_mask, act.sa_mask);
        assert_eq!(back.sa_flags, act.sa_flags);
    }
}
