//! A bounded PulseAudio PCM input stream. Unlike pa_simple_read, the mainloop
//! wait is bounded, so stopping a recorder can interrupt a blocked guest read.
use super::{dl_error, load_symbol, PaSampleSpec, PA_SAMPLE_S16LE};
use std::ffi::{c_int, c_void, CStr};
use std::io;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

type Ptr = *mut c_void;
const PA_READY_CONTEXT: c_int = 4;
const PA_READY_STREAM: c_int = 2;
const PA_STREAM_ADJUST_LATENCY: u32 = 0x2000;
const POLL_US: c_int = 10_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureFormat {
    U8,
    S16,
    F32,
}
impl CaptureFormat {
    pub fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::S16 => 2,
            Self::F32 => 4,
        }
    }

    fn pulse_format(self) -> c_int {
        match self {
            Self::U8 => 0,
            Self::S16 => PA_SAMPLE_S16LE,
            Self::F32 => 5, // PA_SAMPLE_FLOAT32LE
        }
    }

    fn silence(self) -> u8 {
        if self == Self::U8 {
            128
        } else {
            0
        }
    }
}

#[repr(C)]
struct BufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

macro_rules! pulse_api {
    ($($name:ident: $signature:ty),+ $(,)?) => {
        struct Api { handle: Ptr, $($name: $signature),+ }
        impl Api {
            fn open() -> Result<Self, String> {
                let flags = libc::RTLD_NOW | libc::RTLD_LOCAL;
                // See PulseApi: on Aurora ARMv7, keep all Pulse pthread calls
                // in the host ABI instead of the guest's Bionic interpositions.
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                let flags = flags | libc::RTLD_DEEPBIND;
                let handle = unsafe { libc::dlopen(c"libpulse.so.0".as_ptr(), flags) };
                if handle.is_null() { return Err(dl_error()); }
                let result = (|| unsafe {
                    Ok(Self { handle, $($name: load_symbol(handle, stringify!($name))?),+ })
                })();
                if result.is_err() { unsafe { libc::dlclose(handle); } }
                result
            }
        }
        impl Drop for Api {
            fn drop(&mut self) { unsafe { libc::dlclose(self.handle); } }
        }
    };
}

pulse_api! {
    pa_mainloop_new: unsafe extern "C" fn() -> Ptr,
    pa_mainloop_free: unsafe extern "C" fn(Ptr),
    pa_mainloop_get_api: unsafe extern "C" fn(Ptr) -> Ptr,
    pa_mainloop_prepare: unsafe extern "C" fn(Ptr, c_int) -> c_int,
    pa_mainloop_poll: unsafe extern "C" fn(Ptr) -> c_int,
    pa_mainloop_dispatch: unsafe extern "C" fn(Ptr) -> c_int,
    pa_context_new: unsafe extern "C" fn(Ptr, *const libc::c_char) -> Ptr,
    pa_context_unref: unsafe extern "C" fn(Ptr),
    pa_context_disconnect: unsafe extern "C" fn(Ptr),
    pa_context_connect: unsafe extern "C" fn(Ptr, *const libc::c_char, u32, Ptr) -> c_int,
    pa_context_get_state: unsafe extern "C" fn(Ptr) -> c_int,
    pa_context_errno: unsafe extern "C" fn(Ptr) -> c_int,
    pa_strerror: unsafe extern "C" fn(c_int) -> *const libc::c_char,
    pa_proplist_new: unsafe extern "C" fn() -> Ptr,
    pa_proplist_free: unsafe extern "C" fn(Ptr),
    pa_proplist_sets: unsafe extern "C" fn(Ptr, *const libc::c_char, *const libc::c_char) -> c_int,
    pa_stream_new_with_proplist: unsafe extern "C" fn(Ptr, *const libc::c_char, *const PaSampleSpec, Ptr, Ptr) -> Ptr,
    pa_stream_connect_record: unsafe extern "C" fn(Ptr, *const libc::c_char, *const BufferAttr, u32) -> c_int,
    pa_stream_get_state: unsafe extern "C" fn(Ptr) -> c_int,
    pa_stream_get_device_name: unsafe extern "C" fn(Ptr) -> *const libc::c_char,
    pa_stream_readable_size: unsafe extern "C" fn(Ptr) -> usize,
    pa_stream_peek: unsafe extern "C" fn(Ptr, *mut *const u8, *mut usize) -> c_int,
    pa_stream_drop: unsafe extern "C" fn(Ptr) -> c_int,
    pa_stream_disconnect: unsafe extern "C" fn(Ptr) -> c_int,
    pa_stream_unref: unsafe extern "C" fn(Ptr),
}

pub struct Capture {
    api: Api,
    mainloop: Ptr,
    context: Ptr,
    stream: Ptr,
    fragment_offset: usize,
    format: CaptureFormat,
}
// There are no callbacks into Rust and no threaded mainloop. The owner must
// serialize all calls; a plain Pulse mainloop may move between calling threads.
unsafe impl Send for Capture {}

impl Capture {
    pub fn open(
        rate: u32,
        channels: u8,
        format: CaptureFormat,
        source: Option<&CStr>,
        voice: bool,
    ) -> io::Result<Self> {
        if !(4_000..=192_000).contains(&rate) || !(1..=2).contains(&channels) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let api = Api::open().map_err(io::Error::other)?;
        let mainloop = unsafe { (api.pa_mainloop_new)() };
        if mainloop.is_null() {
            return Err(io::Error::other("pa_mainloop_new failed"));
        }
        let mut capture = Self {
            api,
            mainloop,
            context: null_mut(),
            stream: null_mut(),
            fragment_offset: 0,
            format,
        };
        let a = &capture.api;
        let deadline = Instant::now() + Duration::from_secs(2);
        unsafe {
            capture.context =
                (a.pa_context_new)((a.pa_mainloop_get_api)(mainloop), c"PenguDroid".as_ptr());
            if capture.context.is_null()
                || (a.pa_context_connect)(capture.context, null(), 1, null_mut()) < 0
            {
                return Err(capture.error("connect PulseAudio context"));
            }
            capture.wait_ready(deadline, false)?;
            let spec = PaSampleSpec {
                format: format.pulse_format(),
                rate,
                channels,
            };
            let props = (a.pa_proplist_new)();
            if props.is_null() {
                return Err(io::Error::other("pa_proplist_new failed"));
            }
            if voice {
                (a.pa_proplist_sets)(props, c"media.role".as_ptr(), c"phone".as_ptr());
            }
            capture.stream = (a.pa_stream_new_with_proplist)(
                capture.context,
                c"Android microphone".as_ptr(),
                &spec,
                null_mut(),
                props,
            );
            (a.pa_proplist_free)(props);
            let frame = u32::from(channels) * format.bytes() as u32;
            let attrs = BufferAttr {
                // Permit short scheduling stalls while a software video
                // encoder is busy. This is a ceiling, not the fragment size
                // or an initial fill target. Keep the call latency bound.
                maxlength: rate.div_ceil(if voice { 10 } else { 2 }) * frame,
                tlength: u32::MAX,
                prebuf: u32::MAX,
                minreq: u32::MAX,
                fragsize: rate.div_ceil(100) * frame,
            };
            if capture.stream.is_null()
                || (a.pa_stream_connect_record)(
                    capture.stream,
                    source.map_or(null(), CStr::as_ptr),
                    &attrs,
                    PA_STREAM_ADJUST_LATENCY,
                ) < 0
            {
                return Err(capture.error("connect PulseAudio source"));
            }
        }
        capture.wait_ready(deadline, true)?;
        Ok(capture)
    }

    pub fn source_name(&self) -> Option<&CStr> {
        let name = unsafe { (self.api.pa_stream_get_device_name)(self.stream) };
        if name.is_null() {
            None
        } else {
            Some(unsafe { CStr::from_ptr(name) })
        }
    }

    fn error(&self, operation: &str) -> io::Error {
        let detail = if self.context.is_null() {
            null()
        } else {
            unsafe { (self.api.pa_strerror)((self.api.pa_context_errno)(self.context)) }
        };
        if detail.is_null() {
            io::Error::other(operation.to_owned())
        } else {
            io::Error::other(format!(
                "{operation}: {}",
                unsafe { CStr::from_ptr(detail) }.to_string_lossy()
            ))
        }
    }

    fn step(&self, wait: bool) -> io::Result<()> {
        let a = &self.api;
        let result = unsafe {
            (a.pa_mainloop_prepare)(self.mainloop, if wait { POLL_US } else { 0 }) < 0
                || (a.pa_mainloop_poll)(self.mainloop) < 0
                || (a.pa_mainloop_dispatch)(self.mainloop) < 0
        };
        if result {
            Err(self.error("PulseAudio mainloop"))
        } else {
            Ok(())
        }
    }

    fn wait_ready(&self, deadline: Instant, stream: bool) -> io::Result<()> {
        loop {
            let state = unsafe {
                if stream {
                    (self.api.pa_stream_get_state)(self.stream)
                } else {
                    (self.api.pa_context_get_state)(self.context)
                }
            };
            let ready = if stream {
                PA_READY_STREAM
            } else {
                PA_READY_CONTEXT
            };
            if state == ready {
                return Ok(());
            }
            if state > ready {
                return Err(self.error("PulseAudio initialization"));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "PulseAudio initialization",
                ));
            }
            self.step(true)?;
        }
    }

    /// Read whole frames. In nonblocking mode pump pending Pulse events once
    /// and return only what's immediately available. Pulse holes are silence.
    pub fn read(
        &mut self,
        out: &mut [u8],
        blocking: bool,
        active: &AtomicBool,
    ) -> io::Result<usize> {
        let mut used = 0;
        let mut pumped = false;
        while used < out.len() && active.load(Ordering::Acquire) {
            let fragment = (|| unsafe {
                let a = &self.api;
                if (a.pa_stream_get_state)(self.stream) != PA_READY_STREAM {
                    return Err(self.error("PulseAudio source disconnected"));
                }
                let available = (a.pa_stream_readable_size)(self.stream);
                if available == usize::MAX {
                    return Err(self.error("get readable PCM"));
                }
                if available == 0 {
                    return Ok(0);
                }
                let mut data = null();
                let mut size = 0;
                if (a.pa_stream_peek)(self.stream, &mut data, &mut size) < 0 {
                    return Err(self.error("peek PCM"));
                }
                if size == 0 {
                    return Ok(0);
                }
                let remaining = size
                    .checked_sub(self.fragment_offset)
                    .filter(|&n| n > 0)
                    .ok_or_else(|| io::Error::other("invalid PulseAudio fragment"))?;
                let n = (out.len() - used).min(remaining);
                if data.is_null() {
                    out[used..used + n].fill(self.format.silence());
                } else {
                    std::ptr::copy_nonoverlapping(
                        data.add(self.fragment_offset),
                        out[used..].as_mut_ptr(),
                        n,
                    );
                }
                self.fragment_offset += n;
                used += n;
                if self.fragment_offset == size {
                    self.fragment_offset = 0;
                    if (a.pa_stream_drop)(self.stream) < 0 {
                        return Err(self.error("drop PCM fragment"));
                    }
                }
                Ok(n)
            })();
            let n = match fragment {
                Ok(n) => n,
                Err(error) if used == 0 => return Err(error),
                Err(_) => break, // report the data already transferred before EOF
            };
            if n == 0 {
                if !blocking && pumped {
                    break;
                }
                if let Err(error) = self.step(blocking) {
                    if used == 0 {
                        return Err(error);
                    }
                    break;
                }
                pumped = true;
            }
        }
        Ok(used)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            if !self.stream.is_null() {
                (self.api.pa_stream_disconnect)(self.stream);
                (self.api.pa_stream_unref)(self.stream);
            }
            if !self.context.is_null() {
                (self.api.pa_context_disconnect)(self.context);
                (self.api.pa_context_unref)(self.context);
            }
            (self.api.pa_mainloop_free)(self.mainloop);
        }
    }
}
