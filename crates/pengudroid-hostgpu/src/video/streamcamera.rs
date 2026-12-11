//! Aurora host-side decoder. The stable C compatibility library delegates to
//! libstreamcamera and its droid plugin. No Android libraries are loaded here
//! through the guest's linker namespace.
use super::Library;
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::os::fd::{BorrowedFd, OwnedFd};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

mod source_probe;
pub use source_probe::SourceProbe;

const MAX_IN_FLIGHT: usize = 32;
const MAX_EDGE: usize = 8192;
const MAX_PIXELS: usize = 4096 * 2160;
const MAX_PACKET_BYTES: usize = 4 * 1024 * 1024;
type Handle = *mut c_void;
type Release = unsafe extern "C" fn(Handle);

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub enum Codec {
    Vp8 = 1,
    Vp9 = 2,
    H264 = 3,
    H265 = 4,
}

#[repr(C)]
struct Metadata {
    codec: Codec,
    width: c_int,
    height: c_int,
    framerate: c_int,
    extra: *const u8,
    extra_size: usize,
}

#[repr(C)]
struct Planes {
    y: *const u8,
    cb: *const u8,
    cr: *const u8,
    y_stride: u16,
    c_stride: u16,
    chroma_step: u16,
    width: u16,
    height: u16,
    timestamp_us: u64,
}

#[repr(C)]
struct Listener {
    ycbcr: unsafe extern "C" fn(*const Planes, Handle),
    graphic: unsafe extern "C" fn(Handle, Handle),
    changed: Option<unsafe extern "C" fn(c_int, *const c_char, Handle)>,
    error: unsafe extern "C" fn(*const c_char, Handle),
    eos: unsafe extern "C" fn(Handle),
}

macro_rules! api {
    ($($field:ident: $name:literal => $sig:ty),+ $(,)?) => {
        struct Api { $($field: $sig,)+ }
        impl Api {
            fn load() -> Result<Self, String> {
                let lib = Library::open(c"libstreamcamera-compat.so.0")?;
                let api = unsafe { Self { $($field: lib.symbol(CStr::from_bytes_with_nul(concat!($name, "\0").as_bytes()).unwrap())?,)+ } };
                // The codec manager is a process singleton and owns the loaded
                // plugins. Keep its library resident for its worker threads.
                std::mem::forget(lib);
                Ok(api)
            }
        }
    }
}
api! {
    manager: "sc_codec_manager_get" => unsafe extern "C" fn() -> Handle,
    manager_init: "sc_codec_manager_init" => unsafe extern "C" fn(Handle) -> bool,
    available: "sc_codec_manager_video_decoder_available" => unsafe extern "C" fn(Handle, Codec, bool) -> bool,
    create: "sc_codec_manager_create_video_decoder" => unsafe extern "C" fn(Handle, Codec, bool) -> Handle,
    listener_alloc: "sc_video_decoder_listener_alloc" => unsafe extern "C" fn(*const Listener, Handle) -> Handle,
    listener_free: "sc_video_decoder_listener_free" => Release,
    set_listener: "sc_video_decoder_set_listener" => unsafe extern "C" fn(Handle, Handle),
    init: "sc_video_decoder_init" => unsafe extern "C" fn(Handle, *const Metadata) -> bool,
    decode: "sc_video_decoder_decode" => unsafe extern "C" fn(Handle, *const u8, usize, u64, c_int, Release, Handle) -> bool,
    drain: "sc_video_decoder_drain" => Release,
    stop: "sc_video_decoder_stop" => Release,
    unref: "sc_video_decoder_unref" => Release,
    map: "sc_graphic_buffer_map_ycbcr" => unsafe extern "C" fn(Handle) -> Handle,
    graphic_unref: "sc_graphic_buffer_unref" => Release,
    graphic_data: "sc_graphic_buffer_get_data" => unsafe extern "C" fn(Handle, *mut GraphicData),
    frame_data: "sc_ycbcr_frame_get_data" => unsafe extern "C" fn(Handle, *mut Planes),
    frame_unref: "sc_ycbcr_frame_unref" => Release,
}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(Api::load).as_ref().map_err(Clone::clone)
}

/// Packed I420 (Y then U then V), with no dependencies on the lifetime of the
/// decoder or the vendor's buffer pool. The timestamp is the input PTS in µs.
#[derive(Debug)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub pts_us: u64,
    pub i420: Vec<u8>,
}

impl Planes {
    // The compat API owns these pointers for the duration of the callback/map.
    unsafe fn copy(&self) -> Result<Frame, String> {
        let (width, height) = (self.width as usize, self.height as usize);
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let step = self.chroma_step as usize;
        if !(1..=MAX_EDGE).contains(&width)
            || !(1..=MAX_EDGE).contains(&height)
            || width * height > MAX_PIXELS
            || !matches!(step, 1 | 2)
            || (self.y_stride as usize) < width
            || (self.c_stride as usize) < (cw - 1) * step + 1
            || [self.y, self.cb, self.cr].iter().any(|p| p.is_null())
        {
            return Err("StreamCamera returned invalid YCbCr planes".into());
        }
        let mut i420 = Vec::with_capacity(width * height + 2 * cw * ch);
        for (src, w, h, stride, step) in [
            (self.y, width, height, self.y_stride as usize, 1),
            (self.cb, cw, ch, self.c_stride as usize, step),
            (self.cr, cw, ch, self.c_stride as usize, step),
        ] {
            for row in 0..h {
                let ptr = unsafe { src.add(row * stride) };
                if step == 1 {
                    i420.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr, w) });
                } else {
                    i420.extend((0..w).map(|col| unsafe { *ptr.add(col * step) }));
                }
            }
        }
        Ok(Frame {
            width,
            height,
            pts_us: self.timestamp_us,
            i420,
        })
    }
}

#[repr(C)]
struct GraphicData {
    width: u16,
    height: u16,
    pts_us: u64,
    format: c_int,
    handle: *const c_void,
    kind: c_int,
}

// Layout used by Aurora's LP64 Hybris EGL backend. Data after the handle
// differs among vendor builds; use the known handle offset and 64-bit usage,
// never copy reserved fields or pointers to another process.
#[repr(C)]
struct NativeBuffer {
    magic: i32,
    version: i32,
    common_ptrs: [*const c_void; 6],
    width: i32,
    height: i32,
    stride: i32,
    format: i32,
    reserved: [usize; 3],
    handle: *const i32,
    usage: u64,
}

/// Holds a decoded slot out of the vendor's reuse pool. Duplicating the FDs
/// alone preserves the allocation, not the contents of a recycled slot.
pub struct NativeFrame {
    pub width: u16,
    pub height: u16,
    pub pts_us: u64,
    pub stride: i32,
    pub format: i32,
    pub usage: u64,
    pub ints: Vec<i32>,
    fds: Vec<OwnedFd>,
    // This address is valid only while _graphic holds the decoder slot.
    client_buffer: usize,
    acquired_at: Instant,
    _graphic: GraphicRef,
}

struct GraphicRef(Handle);
// StreamCamera's graphic-buffer refs outlive the callback; the receiver of
// that callback already owns one reference and may unref on another thread.
unsafe impl Send for GraphicRef {}
impl Drop for GraphicRef {
    fn drop(&mut self) {
        unsafe { (api().expect("loaded API").graphic_unref)(self.0) }
    }
}

impl NativeFrame {
    pub fn dup_fds(&self) -> std::io::Result<Vec<OwnedFd>> {
        self.fds.iter().map(OwnedFd::try_clone).collect()
    }

    unsafe fn from_graphic(graphic: GraphicRef) -> Result<Self, String> {
        let acquired_at = Instant::now();
        if !cfg!(target_arch = "aarch64") {
            return Err("StreamCamera native export requires ARM64 Hybris".into());
        }
        let mut data: GraphicData = unsafe { std::mem::zeroed() };
        unsafe { (api()?.graphic_data)(graphic.0, &mut data) };
        if data.kind != 1 || data.handle.is_null() || data.width == 0 || data.height == 0 {
            return Err("StreamCamera did not provide an EGL native buffer".into());
        }
        let native = unsafe { &*data.handle.cast::<NativeBuffer>() };
        if native.magic != i32::from_be_bytes(*b"_bfr")
            || native.version != 168
            || native.width != i32::from(data.width)
            || native.height != i32::from(data.height)
            || native.stride < native.width
            || native.stride > 32768
            || native.handle.is_null()
        {
            return Err("unsupported StreamCamera native buffer layout".into());
        }
        let header = unsafe { std::slice::from_raw_parts(native.handle, 3) };
        let [version, nfds, nints] = <[i32; 3]>::try_from(header).unwrap();
        if version != 12 || !(1..=16).contains(&nfds) || !(0..=256).contains(&nints) {
            return Err("invalid StreamCamera native handle header".into());
        }
        let words =
            unsafe { std::slice::from_raw_parts(native.handle.add(3), (nfds + nints) as usize) };
        let (raw_fds, ints) = words.split_at(nfds as usize);
        let fds = raw_fds
            .iter()
            .map(|&fd| {
                if fd < 0 {
                    return Err("invalid StreamCamera descriptor".to_owned());
                }
                unsafe { BorrowedFd::borrow_raw(fd) }
                    .try_clone_to_owned()
                    .map_err(|e| e.to_string())
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            width: data.width,
            height: data.height,
            pts_us: data.pts_us,
            stride: native.stride,
            format: native.format,
            usage: native.usage,
            ints: ints.to_vec(),
            fds,
            client_buffer: data.handle as usize,
            acquired_at,
            _graphic: graphic,
        })
    }
}

enum Decoded {
    Pixels(Frame),
    Native(NativeFrame),
}

#[derive(Default)]
struct Output {
    frames: VecDeque<Decoded>,
    error: Option<String>,
    eos: bool,
}

#[derive(Default)]
struct Callbacks {
    native: bool,
    output: Mutex<Output>,
    ready: Condvar,
}

impl Callbacks {
    fn frame(&self, frame: Result<Decoded, String>) {
        let mut output = self.output.lock().unwrap();
        match frame {
            // The vendor may return its entire reordered batch while Codec2
            // is between work items. It still has at most 32 pending inputs.
            Ok(frame)
                if output.frames.len() < if self.native { 8 } else { 32 }
                    && output
                        .frames
                        .iter()
                        .chain(std::iter::once(&frame))
                        .map(|f| match f {
                            Decoded::Pixels(f) => f.i420.len(),
                            Decoded::Native(_) => 0,
                        })
                        .sum::<usize>()
                        <= 128 * 1024 * 1024 =>
            {
                output.frames.push_back(frame)
            }
            Ok(_) => output.error = Some("StreamCamera output queue overflow".into()),
            Err(err) => output.error = Some(err),
        }
        self.ready.notify_one();
    }
}

unsafe extern "C" fn on_ycbcr(planes: *const Planes, context: Handle) {
    let callbacks = unsafe { &*context.cast::<Callbacks>() };
    if callbacks.native {
        callbacks.frame(Err("StreamCamera supplied CPU planes in native mode".into()));
        return;
    }
    callbacks.frame(match unsafe { planes.as_ref() } {
        Some(planes) => unsafe { planes.copy() }.map(Decoded::Pixels),
        None => Err("StreamCamera returned a null frame".into()),
    });
}

unsafe extern "C" fn on_graphic(buffer: Handle, context: Handle) {
    let callbacks = unsafe { &*context.cast::<Callbacks>() };
    let api = api().expect("API is loaded before allocating listeners");
    if buffer.is_null() {
        callbacks.frame(Err("StreamCamera returned a null graphic buffer".into()));
        return;
    }
    if callbacks.native {
        callbacks
            .frame(unsafe { NativeFrame::from_graphic(GraphicRef(buffer)) }.map(Decoded::Native));
        return;
    }
    let frame = unsafe { (api.map)(buffer) };
    let result = if frame.is_null() {
        Err("cannot map StreamCamera graphic buffer to YCbCr".into())
    } else {
        let mut planes = Planes {
            y: null(),
            cb: null(),
            cr: null(),
            y_stride: 0,
            c_stride: 0,
            chroma_step: 0,
            width: 0,
            height: 0,
            timestamp_us: 0,
        };
        unsafe { (api.frame_data)(frame, &mut planes) };
        let copied = unsafe { planes.copy() };
        unsafe { (api.frame_unref)(frame) };
        copied
    };
    unsafe { (api.graphic_unref)(buffer) };
    callbacks.frame(result.map(Decoded::Pixels));
}

unsafe extern "C" fn on_error(error: *const c_char, context: Handle) {
    let callbacks = unsafe { &*context.cast::<Callbacks>() };
    let description = if error.is_null() {
        "StreamCamera decoder error".into()
    } else {
        unsafe { CStr::from_ptr(error) }
            .to_string_lossy()
            .into_owned()
    };
    callbacks.frame(Err(description));
}

unsafe extern "C" fn on_eos(context: Handle) {
    let callbacks = unsafe { &*context.cast::<Callbacks>() };
    callbacks.output.lock().unwrap().eos = true;
    callbacks.ready.notify_one();
}

static LISTENER: Listener = Listener {
    ycbcr: on_ycbcr,
    graphic: on_graphic,
    changed: None,
    error: on_error,
    eos: on_eos,
};

struct Packet {
    bytes: Box<[u8]>,
    released: AtomicBool,
}

unsafe extern "C" fn release_packet(packet: Handle) {
    unsafe { &*packet.cast::<Packet>() }
        .released
        .store(true, Ordering::Release);
}

pub struct Decoder {
    api: &'static Api,
    decoder: Handle,
    listener: Handle,
    callbacks: Box<Callbacks>,
    // Box addresses passed to native code must remain stable as the vec grows.
    #[allow(clippy::vec_box)]
    packets: Vec<Box<Packet>>,
    extra: Box<[u8]>,
    failed: bool,
    draining: bool,
}

impl Decoder {
    pub fn open(
        codec: Codec,
        width: u16,
        height: u16,
        fps: u16,
        extra: &[u8],
    ) -> Result<Self, String> {
        Self::open_mode(codec, width, height, fps, extra, false)
    }

    pub fn open_native(
        codec: Codec,
        width: u16,
        height: u16,
        fps: u16,
        extra: &[u8],
    ) -> Result<Self, String> {
        if !cfg!(target_arch = "aarch64") {
            return Err("StreamCamera native export requires ARM64 Hybris".into());
        }
        Self::open_mode(codec, width, height, fps, extra, true)
    }

    fn open_mode(
        codec: Codec,
        width: u16,
        height: u16,
        fps: u16,
        extra: &[u8],
        native: bool,
    ) -> Result<Self, String> {
        if width == 0
            || height == 0
            || width as usize > MAX_EDGE
            || height as usize > MAX_EDGE
            || width as usize * height as usize > MAX_PIXELS
            || fps == 0
            || extra.len() > MAX_PACKET_BYTES
        {
            return Err("invalid StreamCamera decoder dimensions or frame rate".into());
        }
        let api = api()?;
        // Serialize initialization of the process-wide plugin manager.
        static INIT: OnceLock<Result<(), String>> = OnceLock::new();
        let manager = unsafe { (api.manager)() };
        if manager.is_null() {
            return Err("StreamCamera codec manager is missing".into());
        }
        INIT.get_or_init(|| {
            unsafe { (api.manager_init)(manager) }
                .then_some(())
                .ok_or_else(|| "StreamCamera codec manager failed to initialize".into())
        })
        .clone()?;
        if !unsafe { (api.available)(manager, codec, true) } {
            return Err(format!("no StreamCamera hardware decoder for {codec:?}"));
        }
        let decoder = unsafe { (api.create)(manager, codec, true) };
        if decoder.is_null() {
            return Err(format!(
                "could not create StreamCamera decoder for {codec:?}"
            ));
        }
        let mut session = Self {
            api,
            decoder,
            listener: null_mut(),
            callbacks: Box::new(Callbacks {
                native,
                ..Callbacks::default()
            }),
            packets: Vec::new(),
            extra: extra.into(),
            failed: false,
            draining: false,
        };
        session.listener = unsafe {
            (api.listener_alloc)(
                &LISTENER,
                (&mut *session.callbacks as *mut Callbacks).cast(),
            )
        };
        if session.listener.is_null() {
            return Err("could not allocate StreamCamera decoder listener".into());
        }
        unsafe { (api.set_listener)(decoder, session.listener) };
        let metadata = Metadata {
            codec,
            width: width.into(),
            height: height.into(),
            framerate: fps.into(),
            extra: if session.extra.is_empty() {
                null()
            } else {
                session.extra.as_ptr()
            },
            extra_size: session.extra.len(),
        };
        if !unsafe { (api.init)(decoder, &metadata) } {
            return Err(format!(
                "StreamCamera failed to initialize {codec:?} ({width}x{height})"
            ));
        }
        Ok(session)
    }

    /// Submit one complete access unit (Annex B for H.264). May block if the
    /// vendor's input queue is full. Do not call from a decoder callback.
    pub fn send(&mut self, data: &[u8], pts_us: u64, keyframe: bool) -> Result<(), String> {
        if self.failed || self.draining || data.is_empty() || data.len() > MAX_PACKET_BYTES {
            return Err("invalid StreamCamera input or decoder state".into());
        }
        self.packets.retain(|p| !p.released.load(Ordering::Acquire));
        if self.packets.len() >= MAX_IN_FLIGHT {
            return Err("too many pending StreamCamera packets".into());
        }
        let packet = Box::new(Packet {
            bytes: data.into(),
            released: AtomicBool::new(false),
        });
        let ptr = (&*packet as *const Packet).cast_mut().cast();
        let (bytes, len) = (packet.bytes.as_ptr(), packet.bytes.len());
        self.packets.push(packet);
        if !unsafe {
            (self.api.decode)(
                self.decoder,
                bytes,
                len,
                pts_us,
                c_int::from(!keyframe),
                release_packet,
                ptr,
            )
        } {
            self.failed = true;
            return Err("StreamCamera rejected access unit".into());
        }
        Ok(())
    }

    /// Signal end of stream. The droid plugin emits any reordered frames,
    /// then the EOS callback. To resume, open a fresh decoder.
    pub fn end_of_stream(&mut self) -> Result<(), String> {
        if self.failed || self.draining {
            return Err("invalid StreamCamera decoder state for EOS".into());
        }
        self.draining = true;
        unsafe { (self.api.drain)(self.decoder) };
        Ok(())
    }

    pub fn is_drained(&self) -> bool {
        let output = self.callbacks.output.lock().unwrap();
        output.eos && output.frames.is_empty()
    }

    pub fn receive(&self, timeout: Duration) -> Result<Option<Frame>, String> {
        match self.receive_inner(timeout)? {
            Some(Decoded::Pixels(frame)) => Ok(Some(frame)),
            Some(Decoded::Native(_)) => Err("native frame on pixel decoder".into()),
            None => Ok(None),
        }
    }

    pub fn receive_native(&self, timeout: Duration) -> Result<Option<NativeFrame>, String> {
        match self.receive_inner(timeout)? {
            Some(Decoded::Native(frame)) => Ok(Some(frame)),
            Some(Decoded::Pixels(_)) => Err("pixel frame on native decoder".into()),
            None => Ok(None),
        }
    }

    fn receive_inner(&self, timeout: Duration) -> Result<Option<Decoded>, String> {
        let (mut output, _) = self
            .callbacks
            .ready
            .wait_timeout_while(self.callbacks.output.lock().unwrap(), timeout, |o| {
                o.frames.is_empty() && o.error.is_none() && !o.eos
            })
            .unwrap();
        if let Some(error) = &output.error {
            return Err(error.clone());
        }
        Ok(output.frames.pop_front())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            // Stop the worker and detach before freeing callbacks or packet data.
            (self.api.stop)(self.decoder);
            (self.api.set_listener)(self.decoder, null_mut());
            (self.api.unref)(self.decoder);
            if !self.listener.is_null() {
                (self.api.listener_free)(self.listener);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_padded_nv12_to_packed_i420() {
        let y = [1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0];
        let uv = [10, 20, 11, 21, 0, 0, 12, 22, 13, 23, 0, 0];
        let mut planes = Planes {
            y: y.as_ptr(),
            cb: uv.as_ptr(),
            cr: unsafe { uv.as_ptr().add(1) },
            y_stride: 4,
            c_stride: 6,
            chroma_step: 2,
            width: 3,
            height: 3,
            timestamp_us: 42,
        };
        let frame = unsafe { planes.copy() }.unwrap();
        assert_eq!(frame.pts_us, 42);
        assert_eq!(
            frame.i420,
            [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 20, 21, 22, 23]
        );
        planes.c_stride = 2;
        assert!(unsafe { planes.copy() }.is_err());
    }
}
