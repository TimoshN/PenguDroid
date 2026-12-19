//! Opt-in timing diagnostics for movie playback. Never inspect PCM data,
//! change the audio clock or print guest addresses. Only resolve callback
//! ownership when the app creates a stream, not on the audio thread.
use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::OnceLock;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("PENGUDROID_TRACE_CRI_CLOCK").as_deref() == Some(std::ffi::OsStr::new("1"))
    })
}

fn owner(callback: *const c_void) -> &'static str {
    if callback.is_null() {
        return "none";
    }
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(callback, &mut info) == 0 || info.dli_fname.is_null() {
            return "unknown";
        }
        match CStr::from_ptr(info.dli_fname)
            .to_bytes()
            .rsplit(|&b| b == b'/')
            .next()
        {
            Some(b"libcri_ware_unity.so") => "cri",
            Some(b"libyuanshen.so") => "unity",
            Some(b"libAkSoundEngine.so") => "wwise",
            _ => "other",
        }
    }
}

pub(crate) fn opened(callback: *const c_void, rate: i32, burst: i32) -> u32 {
    if !enabled() {
        return 0;
    }
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let id = NEXT.fetch_add(1, Relaxed);
    if id <= 32 {
        record(owner(callback), id, rate as i64, burst as i64);
    }
    id
}

pub(crate) fn record(event: &str, id: u32, a: i64, b: i64) {
    if !enabled() {
        return;
    }
    static LINES: AtomicU32 = AtomicU32::new(0);
    if LINES.fetch_add(1, Relaxed) >= 420 {
        return;
    }
    unsafe {
        let errno = libc::__errno_location();
        let previous = *errno;
        let mut t: libc::timespec = std::mem::zeroed();
        if libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) == 0 {
            let ms = t.tv_sec as i64 * 1000 + t.tv_nsec as i64 / 1_000_000;
            eprintln!("[pd-audio] ms={ms} event={event} id={id} a={a} b={b}");
        }
        *errno = previous;
    }
}

pub(crate) fn progress(id: u32, written: i64, frames: i32, rate: i32) {
    if id == 0 || rate <= 0 {
        return;
    }
    let step = i64::from(rate) * 2;
    if written == 0 || written / step != (written + i64::from(frames)) / step {
        record("written", id, written + i64::from(frames), i64::from(rate));
    }
}
