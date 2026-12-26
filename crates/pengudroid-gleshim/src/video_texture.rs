//! Texture snapshots for hosted YUV GraphicBuffers. Those buffers use the
//! guest shim's mapper, not the host EGL driver's native buffer allocator.
use super::AhbDesc;
use libc::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Plane {
    data: *const u8,
    pixel_stride: u32,
    row_stride: u32,
}

#[derive(Default)]
#[repr(C)]
struct Planes {
    count: u32,
    planes: [Plane; 4],
}

pub(super) struct Source {
    addr: usize,
    len: usize,
    desc: AhbDesc,
    identity: (u64, u64),
    fd: OwnedFd,
}

impl Source {
    pub(super) unsafe fn open(buffer: *mut c_void) -> Option<Self> {
        Self::map(buffer, libc::PROT_READ)
    }

    unsafe fn map(buffer: *mut c_void, protections: i32) -> Option<Self> {
        type Export = unsafe extern "C" fn(*mut c_void, *mut AhbDesc) -> i32;
        let export = libc::dlsym(
            libc::RTLD_DEFAULT,
            c"__pengudroid_native_buffer_memfd".as_ptr(),
        );
        if export.is_null() {
            return None;
        }
        let export: Export = std::mem::transmute(export);
        let mut desc = AhbDesc::default();
        let fd = export(buffer, &mut desc);
        if fd < 0 {
            return None;
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let (w, h, stride) = (
            desc.width as usize,
            desc.height as usize,
            desc.stride as usize,
        );
        if !(1..=8192).contains(&w)
            || !(1..=8192).contains(&h)
            || w * h > 4096 * 4096
            || !(w..=16384).contains(&stride)
        {
            return None;
        }
        let len = match desc.format {
            1 | 2 => stride * h * 4,
            0x3231_5659 | 0x23 | 0x21 if h % 2 == 0 && stride % 2 == 0 => stride * h * 3 / 2,
            _ => return None,
        };
        let mut stat: libc::stat = std::mem::zeroed();
        if !super::native_stat::fstat(fd.as_raw_fd(), &mut stat)
            || stat.st_size < len as libc::off_t
        {
            return None;
        }
        let addr = libc::mmap(
            ptr::null_mut(),
            len,
            protections,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        );
        if addr == libc::MAP_FAILED {
            return None;
        }
        Some(Self {
            addr: addr as usize,
            len,
            desc,
            identity: (stat.st_dev as u64, stat.st_ino as u64),
            fd,
        })
    }

    pub(super) fn identity(&self) -> (u64, u64) {
        self.identity
    }

    pub(super) fn desc(&self) -> &AhbDesc {
        &self.desc
    }

    /// The caller must own the acquired frame through the synchronous GL
    /// upload. Do not retain borrowed memory after releasing the queue slot.
    pub(super) unsafe fn upload_pixels(&self) -> Option<std::borrow::Cow<'_, [u8]>> {
        let (w, h, s) = (
            self.desc.width as usize,
            self.desc.height as usize,
            self.desc.stride as usize,
        );
        let y = self.addr as *const u8;
        if matches!(self.desc.format, 1 | 2) {
            // A tight Camera2 buffer is already in GL_RGBA order. Avoid a
            // 1.2 MiB staging allocation and row copy per VGA frame.
            if s == w {
                return Some(std::borrow::Cow::Borrowed(unsafe {
                    std::slice::from_raw_parts(y, self.len)
                }));
            }
            let mut out = Vec::with_capacity(w * h * 4);
            for row in 0..h {
                out.extend_from_slice(unsafe {
                    std::slice::from_raw_parts(y.add(row * s * 4), w * 4)
                });
            }
            return Some(std::borrow::Cow::Owned(out));
        }
        let (u, v, cs, step) = match self.desc.format {
            0x3231_5659 => (s * h + s * h / 4, s * h, s / 2, 1),
            0x23 => (s * h, s * h + 1, s, 2),
            0x21 => (s * h + 1, s * h, s, 2),
            _ => return None,
        };
        let plane = |offset, stride, step| Plane {
            data: unsafe { y.add(offset) },
            pixel_stride: step,
            row_stride: stride as u32,
        };
        let planes = Planes {
            count: 3,
            planes: [
                plane(0, s, 1),
                plane(u, cs, step),
                plane(v, cs, step),
                Plane::default(),
            ],
        };
        unsafe { to_rgba(&planes, w, h) }.map(std::borrow::Cow::Owned)
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.addr as *mut c_void, self.len);
        }
    }
}

unsafe fn to_rgba(planes: &Planes, w: usize, h: usize) -> Option<Vec<u8>> {
    if planes.count != 3 || w == 0 || h == 0 {
        return None;
    }
    let [y, u, v, _] = planes.planes;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (y, u, v) = (view(y, w, h)?, view(u, cw, ch)?, view(v, cw, ch)?);
    let mut out = vec![0; w * h * 4];
    for (row, dst) in out.chunks_exact_mut(w * 4).enumerate() {
        let (yrow, urow, vrow) = (y.row(row), u.row(row / 2), v.row(row / 2));
        for (x, pixel) in dst.chunks_exact_mut(4).enumerate() {
            // BT.601 limited range, the default for untagged SD YUV.
            let y = 298 * (i32::from(yrow[x * y.step]) - 16).max(0);
            let u = i32::from(urow[(x / 2) * u.step]) - 128;
            let v = i32::from(vrow[(x / 2) * v.step]) - 128;
            let byte = |v: i32| ((v + 128) >> 8).clamp(0, 255) as u8;
            pixel.copy_from_slice(&[
                byte(y + 409 * v),
                byte(y - 100 * u - 208 * v),
                byte(y + 516 * u),
                255,
            ]);
        }
    }
    Some(out)
}

struct View<'a> {
    data: &'a [u8],
    stride: usize,
    row_bytes: usize,
    step: usize,
}
impl View<'_> {
    fn row(&self, n: usize) -> &[u8] {
        let offset = n * self.stride;
        &self.data[offset..offset + self.row_bytes]
    }
}

unsafe fn view<'a>(p: Plane, w: usize, h: usize) -> Option<View<'a>> {
    let (stride, step) = (p.row_stride as usize, p.pixel_stride as usize);
    if p.data.is_null() || !matches!(step, 1 | 2) || stride > 32768 {
        return None;
    }
    let row_bytes = (w - 1) * step + 1;
    if row_bytes > stride {
        return None;
    }
    Some(View {
        data: std::slice::from_raw_parts(p.data, (h - 1) * stride + row_bytes),
        stride,
        row_bytes,
        step,
    })
}

/// The app's intermediate EGL window is itself the producer for another
/// Android TextureView. Do not send its swaps to the top-level Qt surface.
pub(super) unsafe fn is_native_window(window: *mut c_void) -> bool {
    !window.is_null() && window.cast::<u32>().read() == u32::from_be_bytes(*b"_wnd")
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
pub(super) unsafe fn is_texture_window(window: *mut c_void) -> bool {
    if !is_native_window(window) {
        return false;
    }
    let from_loaded = |lib: &std::ffi::CStr, symbol: &std::ffi::CStr| {
        let handle = libc::dlopen(lib.as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD);
        if handle.is_null() {
            return libc::dlsym(libc::RTLD_DEFAULT, symbol.as_ptr());
        }
        let function = libc::dlsym(handle, symbol.as_ptr());
        libc::dlclose(handle);
        function
    };
    let name = from_loaded(c"libgui.so", c"_ZNK7android7Surface15getConsumerNameEv");
    let destroy = from_loaded(c"libutils.so", c"_ZN7android7String8D1Ev");
    if name.is_null() || destroy.is_null() {
        return false;
    }
    // RefBase precedes the native-window base: +16 LP64, +8 ILP32.
    // String8 is a nontrivial single-pointer return: x8 on AArch64, r0 on ARM.
    let surface = window.cast::<u8>().sub(2 * std::mem::size_of::<usize>());
    let mut result: *const libc::c_char = ptr::null();
    #[cfg(target_arch = "aarch64")]
    std::arch::asm!("blr {call}", call = in(reg) name,
        in("x0") surface, in("x8") &mut result, clobber_abi("C"));
    #[cfg(target_arch = "arm")]
    {
        let get: unsafe extern "C" fn(*mut *const libc::c_char, *mut u8) =
            std::mem::transmute(name);
        get(&mut result, surface);
    }
    let name = (!result.is_null())
        .then(|| std::ffi::CStr::from_ptr(result).to_bytes())
        .unwrap_or_default();
    if std::env::var_os("PENGUDROID_TRACE_VIDEO").is_some() {
        eprintln!(
            "[gleshim] native window {window:p} consumer {}",
            String::from_utf8_lossy(name)
        );
    }
    let texture = name.starts_with(b"SurfaceTexture-");
    let destroy: unsafe extern "C" fn(*mut *const libc::c_char) = std::mem::transmute(destroy);
    destroy(&mut result);
    texture
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
pub(super) unsafe fn is_texture_window(_window: *mut c_void) -> bool {
    false
}

type ReturnBuffer = unsafe extern "C" fn(*mut c_void, *mut c_void, i32) -> i32;
const NATIVE_WINDOW_API_CPU: i32 = 2;

struct WindowApi {
    width: unsafe extern "C" fn(*mut c_void) -> i32,
    height: unsafe extern "C" fn(*mut c_void) -> i32,
    acquire: unsafe extern "C" fn(*mut c_void),
    release: unsafe extern "C" fn(*mut c_void),
    connect: unsafe extern "C" fn(*mut c_void, i32) -> i32,
    disconnect: unsafe extern "C" fn(*mut c_void, i32, i32) -> i32,
    usage: unsafe extern "C" fn(*mut c_void, u64) -> i32,
    consumer_usage: Option<unsafe extern "C" fn(*mut c_void, *mut u64) -> i32>,
    timestamp: Option<unsafe extern "C" fn(*mut c_void, i64) -> i32>,
    format: unsafe extern "C" fn(*mut c_void, i32) -> i32,
    dequeue: unsafe extern "C" fn(*mut c_void, *mut *mut c_void, *mut i32) -> i32,
    queue: ReturnBuffer,
    cancel: ReturnBuffer,
}

fn window_api() -> Option<&'static WindowApi> {
    static API: std::sync::OnceLock<Option<WindowApi>> = std::sync::OnceLock::new();
    API.get_or_init(|| unsafe {
        // Resolve real functions from the framework DSO, not our NDK stubs.
        let handle = libc::dlopen(
            c"libnativewindow.so".as_ptr(),
            libc::RTLD_NOW | libc::RTLD_NOLOAD,
        );
        if handle.is_null() {
            return None;
        }
        let gui = libc::dlopen(c"libgui.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD);
        let api = (|| {
            if gui.is_null() { return None; }
            Some(WindowApi {
                width: super::cast_fn(libc::dlsym(handle, c"ANativeWindow_getWidth".as_ptr()))?,
                height: super::cast_fn(libc::dlsym(handle, c"ANativeWindow_getHeight".as_ptr()))?,
                acquire: super::cast_fn(libc::dlsym(handle, c"ANativeWindow_acquire".as_ptr()))?,
                release: super::cast_fn(libc::dlsym(handle, c"ANativeWindow_release".as_ptr()))?,
                connect: super::cast_fn(libc::dlsym(gui, c"_ZN7android7Surface7connectEi".as_ptr()))?,
                disconnect: super::cast_fn(libc::dlsym(gui, c"_ZN7android7Surface10disconnectEiNS_22IGraphicBufferProducer14DisconnectModeE".as_ptr()))?,
                usage: super::cast_fn(libc::dlsym(handle, c"ANativeWindow_setUsage".as_ptr()))?,
                // uint64_t is unsigned long long on ARM32, unsigned long on LP64.
                consumer_usage: super::cast_fn(libc::dlsym(gui, if cfg!(target_arch = "arm") {
                    c"_ZNK7android7Surface16getConsumerUsageEPy".as_ptr()
                } else {
                    c"_ZNK7android7Surface16getConsumerUsageEPm".as_ptr()
                })),
                timestamp: super::cast_fn(libc::dlsym(handle, c"ANativeWindow_setBuffersTimestamp".as_ptr())),
                format: super::cast_fn(libc::dlsym(handle, c"ANativeWindow_setBuffersFormat".as_ptr()))?,
                dequeue: super::cast_fn(libc::dlsym(handle, c"ANativeWindow_dequeueBuffer".as_ptr()))?,
                queue: super::cast_fn(libc::dlsym(handle, c"ANativeWindow_queueBuffer".as_ptr()))?,
                cancel: super::cast_fn(libc::dlsym(handle, c"ANativeWindow_cancelBuffer".as_ptr()))?,
            })
        })();
        if api.is_none() {
            libc::dlclose(handle);
            if !gui.is_null() { libc::dlclose(gui); }
        }
        api
    })
    .as_ref()
}

const VIDEO_ENCODER: u64 = 1 << 16;

unsafe fn consumer_usage(window: *mut c_void) -> Option<u64> {
    if !cfg!(any(target_arch = "aarch64", target_arch = "arm")) || !is_native_window(window) {
        return None;
    }
    let usage = window_api()?.consumer_usage?;
    let surface = window.cast::<u8>().sub(2 * std::mem::size_of::<usize>()).cast();
    let mut bits = 0;
    (usage(surface, &mut bits) == 0).then_some(bits)
}

pub(super) unsafe fn is_encoder_window(window: *mut c_void) -> bool {
    consumer_usage(window).is_some_and(|bits| bits & VIDEO_ENCODER != 0)
}

// Surface::getConsumerName can be empty until the producer connects. An
// offscreen GPU consumer need not be smaller than the activity. Do not copy
// protected buffers or divert composer/encoder targets into a TextureView.
fn sampled_consumer(bits: u64) -> bool {
    const GPU_SAMPLED_IMAGE: u64 = 0x100;
    const COMPOSER_OVERLAY: u64 = 0x800;
    const PROTECTED_CONTENT: u64 = 0x4000;
    bits & GPU_SAMPLED_IMAGE != 0
        && bits & (COMPOSER_OVERLAY | VIDEO_ENCODER | PROTECTED_CONTENT) == 0
}

pub(super) unsafe fn is_sampled_window(window: *mut c_void) -> bool {
    consumer_usage(window).is_some_and(sampled_consumer)
}

#[test]
fn sampled_consumer_excludes_display_encoder_and_protected_queues() {
    assert!(sampled_consumer(0x100));
    assert!(sampled_consumer(0x133));
    for bits in [0, 0x900, 0x4100, 0x10100] {
        assert!(!sampled_consumer(bits));
    }
}

pub(super) unsafe fn window_dimensions(window: *mut c_void) -> Option<(u32, u32)> {
    let api = window_api()?;
    let w = (api.width)(window);
    let h = (api.height)(window);
    if (1..=8192).contains(&w)
        && (1..=8192).contains(&h)
        && i64::from(w) * i64::from(h) <= 4096 * 4096
    {
        Some((w as u32, h as u32))
    } else {
        None
    }
}

pub(super) unsafe fn retain_window(window: *mut c_void) -> bool {
    if is_native_window(window) {
        if let Some(api) = window_api() {
            (api.acquire)(window);
            return true;
        }
    }
    false
}

pub(super) unsafe fn release_window(rec: &super::SurfaceRec) {
    if rec.texture_window_retained {
        if let Some(api) = window_api() {
            (api.release)(rec.native_window as *mut c_void);
        }
    }
}

pub(super) unsafe fn disconnect_window(rec: &mut super::SurfaceRec) {
    if gpu_post_enabled() {
        slots()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, (window, _)| *window != rec.native_window);
    }
    if rec.texture_connected {
        if let Some(api) = window_api() {
            (api.disconnect)(
                (rec.native_window as *mut u8)
                    .sub(2 * std::mem::size_of::<usize>())
                    .cast(),
                NATIVE_WINDOW_API_CPU,
                0,
            );
        }
        rec.texture_connected = false;
    }
}

pub(super) fn fingerprint(bytes: &[u8]) -> u32 {
    bytes
        .chunks_exact(4)
        .step_by(101)
        .fold(0x811c9dc5u32, |hash, pixel| {
            (hash ^ u32::from_le_bytes(pixel.try_into().unwrap())).wrapping_mul(0x01000193)
        })
}

type SlotKey = (u64, u64);
type SlotMap = std::collections::HashMap<SlotKey, (usize, Arc<GpuSlot>)>;

fn slots() -> &'static Mutex<SlotMap> {
    static SLOTS: OnceLock<Mutex<SlotMap>> = OnceLock::new();
    SLOTS.get_or_init(Default::default)
}

fn gpu_post_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| super::env_truthy("PENGUDROID_VIDEO_GPU_POST"))
}

// The memfd still identifies the Android BufferQueue slot, but no pixel
// is written to it. An EGLImage on the same host display is the real storage
// for both MAX's EGL producer and the HWUI consumer, even across GL contexts.
pub(super) struct GpuSlot {
    image: usize,
    display: usize,
    // Keep the inode identity reserved even if BufferQueue reallocates.
    _fd: OwnedFd,
}

impl GpuSlot {
    /// Copy on HWUI's context into the texture backing its cached SkImage.
    /// Sharing the EGLImage directly left stale/black frames on Mali; this
    /// keeps writes and later Skia sampling ordered on the consumer context.
    pub(super) unsafe fn copy_to(
        &self,
        host: &super::Host,
        dst: u32,
        desc: &AhbDesc,
    ) -> Result<(), i32> {
        type CopyTex = unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, i32, i32);
        let copy: CopyTex = host
            .get_proc_address
            .and_then(|get| super::cast_fn(get(c"glCopyTexSubImage2D".as_ptr())))
            .ok_or(-libc::ENOSYS)?;
        let gen = host.gl_gen_textures.ok_or(-libc::ENOSYS)?;
        let bind = host.gl_bind_texture.ok_or(-libc::ENOSYS)?;
        let delete = host.gl_delete_textures.ok_or(-libc::ENOSYS)?;
        let attach = host.gl_egl_image_target_texture_2d.ok_or(-libc::ENOSYS)?;
        let gen_fbo = host.gl_gen_framebuffers.ok_or(-libc::ENOSYS)?;
        let bind_fbo = host.gl_bind_framebuffer.ok_or(-libc::ENOSYS)?;
        let attach_fbo = host.gl_framebuffer_texture_2d.ok_or(-libc::ENOSYS)?;
        let check_fbo = host.gl_check_framebuffer_status.ok_or(-libc::ENOSYS)?;
        let delete_fbo = host.gl_delete_framebuffers.ok_or(-libc::ENOSYS)?;
        const READ_FRAMEBUFFER: u32 = 0x8CA8;
        let display = super::eglGetCurrentDisplay();
        if display as usize != self.display {
            return Err(-libc::EINVAL);
        }
        let previous = super::host_get_integer(host, 0x8069) as u32;
        let previous_read = super::host_get_integer(host, 0x8CAA) as u32;
        let mut tex = 0;
        let mut fbo = 0;
        gen(1, &mut tex);
        gen_fbo(1, &mut fbo);
        let result = if tex == 0 || fbo == 0 {
            Err(-libc::ENOMEM)
        } else {
            bind(super::GL_TEXTURE_2D, tex);
            attach(super::GL_TEXTURE_2D, self.image as _);
            bind_fbo(READ_FRAMEBUFFER, fbo);
            attach_fbo(
                READ_FRAMEBUFFER,
                super::GL_COLOR_ATTACHMENT0,
                super::GL_TEXTURE_2D,
                tex,
                0,
            );
            if check_fbo(READ_FRAMEBUFFER) == super::GL_FRAMEBUFFER_COMPLETE {
                bind(super::GL_TEXTURE_2D, dst);
                copy(
                    super::GL_TEXTURE_2D,
                    0,
                    0,
                    0,
                    0,
                    0,
                    desc.width as i32,
                    desc.height as i32,
                );
                Ok(())
            } else {
                Err(-libc::EIO)
            }
        };
        bind_fbo(READ_FRAMEBUFFER, previous_read);
        bind(super::GL_TEXTURE_2D, previous);
        if fbo != 0 {
            delete_fbo(1, &fbo);
        }
        if tex != 0 {
            delete(1, &tex);
        }
        result
    }
}

impl Drop for GpuSlot {
    fn drop(&mut self) {
        if let Ok(host) = super::host() {
            if let Some(destroy) = host.destroy_image_khr {
                unsafe {
                    destroy(self.display as _, self.image as _);
                }
            }
        }
    }
}

/// A host gralloc allocation behind an `ANativeWindowBuffer`, for zero-copy
/// YUV: the shim resolves the buffer's handle to the allocation the graphics
/// shim made (see `gralloc_buffer.rs` there). Same layout on both sides.
#[derive(Clone, Copy, Debug)]
pub(super) struct GrallocView {
    pub cookie: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: i32,
    pub usage: u32,
}

pub(super) unsafe fn gralloc(buffer: *const c_void) -> Option<GrallocView> {
    type Export = unsafe extern "C" fn(*const c_void, *mut GrallocView) -> i32;
    static EXPORT: OnceLock<Option<Export>> = OnceLock::new();
    // SAFETY: the shim exports the symbol from the default scope; a missing
    // one leaves zero-copy unavailable.
    let export: Option<Export> = *EXPORT.get_or_init(|| unsafe {
        let ptr = libc::dlsym(
            libc::RTLD_DEFAULT,
            c"__pengudroid_native_buffer_gralloc".as_ptr(),
        );
        (!ptr.is_null()).then(|| std::mem::transmute::<*mut c_void, Export>(ptr))
    });
    let export = export?;
    let mut view: GrallocView = std::mem::zeroed();
    // SAFETY: `buffer` is the client buffer of the pending eglCreateImageKHR.
    (unsafe { export(buffer, &mut view) } == 0).then_some(view)
}

pub(super) fn gpu_slot_for_source(source: &Source) -> Option<Arc<GpuSlot>> {
    if !gpu_post_enabled() {
        return None;
    }
    if !matches!(source.desc.format, 1 | 2) {
        return None;
    }
    slots()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&source.identity())
        .map(|(_, slot)| Arc::clone(slot))
}

unsafe fn gpu_blit(
    rec: &super::SurfaceRec,
    host: &super::Host,
    dst: &Source,
    finish_elapsed: &mut std::time::Duration,
) -> Result<(), i32> {
    use super::{GL_RGBA, GL_TEXTURE_2D, GL_UNSIGNED_BYTE};
    let gen = host.gl_gen_textures.ok_or(-libc::ENOSYS)?;
    let bind = host.gl_bind_texture.ok_or(-libc::ENOSYS)?;
    let delete = host.gl_delete_textures.ok_or(-libc::ENOSYS)?;
    let param = host.gl_tex_parameter_i.ok_or(-libc::ENOSYS)?;
    let alloc = host.gl_tex_image_2d.ok_or(-libc::ENOSYS)?;
    let attach_image = host.gl_egl_image_target_texture_2d.ok_or(-libc::ENOSYS)?;
    let create = host.create_image_khr.ok_or(-libc::ENOSYS)?;
    let gen_fbo = host.gl_gen_framebuffers.ok_or(-libc::ENOSYS)?;
    let bind_fbo = host.gl_bind_framebuffer.ok_or(-libc::ENOSYS)?;
    let attach_fbo = host.gl_framebuffer_texture_2d.ok_or(-libc::ENOSYS)?;
    let check_fbo = host.gl_check_framebuffer_status.ok_or(-libc::ENOSYS)?;
    let delete_fbo = host.gl_delete_framebuffers.ok_or(-libc::ENOSYS)?;
    let blit = host.gl_blit_framebuffer.ok_or(-libc::ENOSYS)?;
    let finish = host.gl_finish.ok_or(-libc::ENOSYS)?;
    let is_enabled = host.gl_is_enabled.ok_or(-libc::ENOSYS)?;
    let enable = host.gl_enable.ok_or(-libc::ENOSYS)?;
    let disable = host.gl_disable.ok_or(-libc::ENOSYS)?;
    let display = super::eglGetCurrentDisplay();
    let context = super::eglGetCurrentContext();
    if display.is_null() || context.is_null() {
        super::log_once(format_args!(
            "GPU SurfaceTexture missing EGL display/context: {display:p}/{context:p}"
        ));
        return Err(-libc::EINVAL);
    }

    const DRAW_FRAMEBUFFER: u32 = 0x8CA9;
    let prev_tex = super::host_get_integer(host, 0x8069) as u32;
    let prev_draw = super::host_get_integer(host, 0x8CA6) as u32;
    let existing = slots()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&dst.identity())
        .map(|(_, slot)| Arc::clone(slot));
    let mut tex = 0;
    let mut fbo = 0;
    gen(1, &mut tex);
    gen_fbo(1, &mut fbo);
    let result = (|| {
        if tex == 0 || fbo == 0 {
            return Err(-libc::ENOMEM);
        }
        bind(GL_TEXTURE_2D, tex);
        param(
            GL_TEXTURE_2D,
            super::GL_TEXTURE_MIN_FILTER,
            super::GL_LINEAR,
        );
        param(
            GL_TEXTURE_2D,
            super::GL_TEXTURE_MAG_FILTER,
            super::GL_LINEAR,
        );
        let slot = if let Some(slot) = existing {
            if slot.display != display as usize {
                return Err(-libc::EINVAL);
            }
            attach_image(GL_TEXTURE_2D, slot.image as _);
            slot
        } else {
            alloc(
                GL_TEXTURE_2D,
                0,
                super::GL_RGBA8,
                dst.desc.width as i32,
                dst.desc.height as i32,
                0,
                GL_RGBA as u32,
                GL_UNSIGNED_BYTE,
                ptr::null(),
            );
            let attributes = [0x30D2, 1, super::EGL_NONE as i32]; // EGL_IMAGE_PRESERVED_KHR
            let image = create(
                display,
                context,
                super::EGL_GL_TEXTURE_2D_KHR_TARGET,
                tex as usize as _,
                attributes.as_ptr(),
            );
            if image.is_null() {
                super::log_once(format_args!(
                    "GPU SurfaceTexture create image: {}",
                    super::host_error(host)
                ));
                return Err(-libc::EIO);
            }
            let slot = Arc::new(GpuSlot {
                image: image as usize,
                display: display as usize,
                _fd: dst.fd.try_clone().map_err(|_| {
                    if let Some(destroy) = host.destroy_image_khr {
                        destroy(display, image);
                    }
                    -libc::EMFILE
                })?,
            });
            slot
        };
        bind_fbo(DRAW_FRAMEBUFFER, fbo);
        attach_fbo(
            DRAW_FRAMEBUFFER,
            super::GL_COLOR_ATTACHMENT0,
            GL_TEXTURE_2D,
            tex,
            0,
        );
        let status = check_fbo(DRAW_FRAMEBUFFER);
        if status != super::GL_FRAMEBUFFER_COMPLETE {
            super::log_once(format_args!(
                "GPU SurfaceTexture incomplete draw framebuffer: {status:#x}"
            ));
            return Err(-libc::EIO);
        }
        let scissor = is_enabled(super::GL_SCISSOR_TEST) != 0;
        if scissor {
            disable(super::GL_SCISSOR_TEST);
        }
        blit(
            0,
            0,
            rec.w as i32,
            rec.h as i32,
            0,
            dst.desc.height as i32,
            dst.desc.width as i32,
            0,
            super::GL_COLOR_BUFFER_BIT,
            super::GL_NEAREST as u32,
        );
        if scissor {
            enable(super::GL_SCISSOR_TEST);
        }
        // Synchronous GPU completion until we can queue a native fence fd.
        let finish_started = super::video_profile::start();
        finish();
        *finish_elapsed = super::video_profile::elapsed(finish_started);
        let mut map = slots().lock().unwrap_or_else(|e| e.into_inner());
        if !map.contains_key(&dst.identity()) {
            if map.len() >= 64 {
                return Err(-libc::ENOSPC);
            }
            eprintln!(
                "[gleshim] GPU SurfaceTexture slot {}x{}",
                dst.desc.width, dst.desc.height
            );
            map.insert(dst.identity(), (rec.native_window, slot));
        }
        Ok(())
    })();
    bind_fbo(DRAW_FRAMEBUFFER, prev_draw);
    bind(GL_TEXTURE_2D, prev_tex);
    if fbo != 0 {
        delete_fbo(1, &fbo);
    }
    if tex != 0 {
        delete(1, &tex);
    }
    result
}

pub(super) unsafe fn present_window(
    rec: &mut super::SurfaceRec,
    host: &super::Host,
) -> Result<(), i32> {
    use super::video_profile::{elapsed, record, start};
    // For camera recording collect only aggregate timings, never frame data.
    let encoder = rec.encoder_window;
    let start = || if encoder { Some(std::time::Instant::now()) } else { start() };
    let started = start();
    let api = window_api().ok_or(-libc::ENOSYS)?;
    // A CPU codec reads the mapped GraphicBuffer bytes, not our host-only
    // EGLImage cache used when the consumer is another TextureView.
    let gpu_post = !rec.encoder_window && gpu_post_enabled();
    let (w, h) = (rec.w as usize, rec.h as usize);
    if w == 0 || h == 0 || w > 8192 || h > 8192 || w * h > 4096 * 4096 {
        return Err(-libc::EINVAL);
    }
    let mut rgba = Vec::new();
    let read_started = start();
    if !gpu_post {
        let read = host.gl_read_pixels.ok_or(-libc::ENOSYS)?;
        rgba.resize(w * h * 4, 0_u8);
        let format = if rec.targets.iter().any(|target| target.gralloc.is_some()) {
            0x80e1
        } else {
            super::GL_RGBA as u32
        };
        read(
            0,
            0,
            w as i32,
            h as i32,
            format,
            super::GL_UNSIGNED_BYTE,
            rgba.as_mut_ptr().cast(),
        );
    }
    let read_elapsed = elapsed(read_started);
    let window = rec.native_window as *mut c_void;
    if !rec.texture_connected {
        let status = (api.connect)(
            window
                .cast::<u8>()
                .sub(2 * std::mem::size_of::<usize>())
                .cast(),
            NATIVE_WINDOW_API_CPU,
        );
        if status != 0 {
            return Err(status);
        }
        rec.texture_connected = true;
        let status = (api.usage)(window, 0x133); // CPU read/write often + GPU texture
        let status = if status == 0 {
            (api.format)(window, 1)
        } else {
            status
        }; // RGBA8888
        if status != 0 {
            disconnect_window(rec);
            return Err(status);
        }
    }
    let mut buffer = ptr::null_mut();
    let mut fence = -1;
    let dequeue_started = start();
    let status = (api.dequeue)(window, &mut buffer, &mut fence);
    if status != 0 {
        return Err(status);
    }
    let dequeue_elapsed = elapsed(dequeue_started);
    let fence_started = start();
    if fence >= 0 {
        let mut p = libc::pollfd {
            fd: fence,
            events: libc::POLLIN,
            revents: 0,
        };
        if libc::poll(&mut p, 1, 1000) <= 0 || p.revents & libc::POLLIN == 0 {
            (api.cancel)(window, buffer, fence); // cancel takes ownership of the fence
            return Err(-libc::EIO);
        }
        libc::close(fence);
    }
    let fence_elapsed = elapsed(fence_started);
    let copy_started = start();
    let mut finish_elapsed = std::time::Duration::ZERO;
    let copy = (|| {
        let dst = if gpu_post {
            Source::open(buffer)
        } else {
            Source::map(buffer, libc::PROT_READ | libc::PROT_WRITE)
        }
        .ok_or_else(|| {
            if gpu_post {
                super::log_once(format_args!("GPU SurfaceTexture has no hosted buffer"));
            }
            -libc::EINVAL
        })?;
        let desc = dst.desc();
        if !matches!(desc.format, 1 | 2) {
            return Err(-libc::EINVAL);
        }
        if gpu_post {
            return gpu_blit(rec, host, &dst, &mut finish_elapsed);
        }
        let (dw, dh, ds) = (
            desc.width as usize,
            desc.height as usize,
            desc.stride as usize,
        );
        for row in 0..dh {
            let src = rgba.as_ptr().add((h - 1 - row * h / dh) * w * 4);
            let out = (dst.addr as *mut u8).add(row * ds * 4);
            if w == dw {
                ptr::copy_nonoverlapping(src, out, w * 4);
            } else {
                for x in 0..dw {
                    ptr::copy_nonoverlapping(src.add((x * w / dw) * 4), out.add(x * 4), 4);
                }
            }
        }
        Ok(())
    })();
    if let Err(status) = copy {
        (api.cancel)(window, buffer, -1);
        return Err(status);
    }
    let transfer_elapsed = elapsed(copy_started).saturating_sub(finish_elapsed);
    let queue_started = start();
    if rec.encoder_window {
        if let Some(time) = rec.presentation_ns.take() {
            let status = api.timestamp.map_or(-libc::ENOSYS, |set| set(window, time));
            if status != 0 {
                (api.cancel)(window, buffer, -1);
                return Err(status);
            }
        }
    }
    let status = (api.queue)(window, buffer, -1);
    if status == 0 {
        record(
            if rec.encoder_window { "encoder-post" } else if gpu_post { "gpu-post" } else { "cpu-post" },
            (w as u32, h as u32),
            started,
            Some([
                read_elapsed,
                dequeue_elapsed,
                fence_elapsed,
                transfer_elapsed,
                finish_elapsed,
                elapsed(queue_started),
            ]),
        );
    }
    if status == 0 && gpu_post && std::env::var_os("PENGUDROID_TRACE_VIDEO").is_some() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static GPU_SWAPS: AtomicU32 = AtomicU32::new(0);
        let n = GPU_SWAPS.fetch_add(1, Ordering::Relaxed);
        if n < 8 || n % 120 == 0 {
            eprintln!("[gleshim] posted GPU SurfaceTexture frame {n} ({w}x{h})");
        }
    }
    if !gpu_post && status == 0 && std::env::var_os("PENGUDROID_TRACE_VIDEO").is_some() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static SWAPS: AtomicU32 = AtomicU32::new(0);
        let n = SWAPS.fetch_add(1, Ordering::Relaxed);
        if n < 8 || n % 120 == 0 {
            let lit_samples = rgba
                .chunks_exact(4)
                .step_by(101)
                .filter(|p| p[0] | p[1] | p[2] != 0)
                .count();
            let hash = fingerprint(&rgba);
            eprintln!("[gleshim] posted nested SurfaceTexture frame {n} ({w}x{h}, nonblack samples: {lit_samples}, hash={hash:08x})");
        }
    }
    if status != 0 {
        return Err(status);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tight_rgba_borrows_the_acquired_buffer_but_padding_is_removed() {
        use std::borrow::Cow;
        for stride in [2u32, 3] {
            let len = stride as usize * 8;
            let file = std::fs::File::open("/dev/zero").unwrap();
            let addr = unsafe {
                libc::mmap(ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE,
                           libc::MAP_PRIVATE, file.as_raw_fd(), 0)
            };
            assert_ne!(addr, libc::MAP_FAILED);
            let source = Source {
                addr: addr as usize, len, fd: file.into(), identity: (0, 0),
                desc: AhbDesc { width: 2, height: 2, stride, format: 1, ..Default::default() },
            };
            unsafe {
                ptr::write_bytes(addr, 1, 8);
                ptr::write_bytes(addr.cast::<u8>().add(stride as usize * 4), 2, 8);
                let rgba = source.upload_pixels().unwrap();
                assert_eq!(matches!(rgba, Cow::Borrowed(_)), stride == 2);
                assert_eq!(&rgba[..8], &[1; 8]);
                assert_eq!(&rgba[8..], &[2; 8]);
            }
        }
    }

    #[test]
    fn handles_padding_and_interleaved_chroma() {
        let y = [16_u8, 235, 0, 0, 81, 81, 0, 0, 81, 81];
        let uv = [128_u8, 128, 0, 0, 90, 240];
        let planes = Planes {
            count: 3,
            planes: [
                Plane {
                    data: y.as_ptr(),
                    pixel_stride: 1,
                    row_stride: 4,
                },
                Plane {
                    data: uv.as_ptr(),
                    pixel_stride: 2,
                    row_stride: 4,
                },
                Plane {
                    data: unsafe { uv.as_ptr().add(1) },
                    pixel_stride: 2,
                    row_stride: 4,
                },
                Plane::default(),
            ],
        };
        let out = unsafe { to_rgba(&planes, 2, 3).unwrap() };
        assert_eq!(&out[..8], &[0, 0, 0, 255, 255, 255, 255, 255]);
        assert_eq!(&out[16..], &[255, 0, 0, 255, 255, 0, 0, 255]);
        assert!(unsafe { to_rgba(&planes, 5, 3) }.is_none());
    }
}
