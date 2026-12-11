//! Texture snapshots for hosted YUV GraphicBuffers. Those buffers use the
//! guest shim's mapper, not the host EGL driver's native buffer allocator.
use super::AhbDesc;
use libc::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr;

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
        if libc::fstat(fd.as_raw_fd(), &mut stat) != 0 || stat.st_size < len as libc::off_t {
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
        })
    }

    pub(super) fn identity(&self) -> (u64, u64) {
        self.identity
    }

    pub(super) fn desc(&self) -> &AhbDesc {
        &self.desc
    }

    pub(super) fn snapshot(&self) -> Option<Vec<u8>> {
        let (w, h, s) = (
            self.desc.width as usize,
            self.desc.height as usize,
            self.desc.stride as usize,
        );
        let y = self.addr as *const u8;
        if matches!(self.desc.format, 1 | 2) {
            let mut out = Vec::with_capacity(w * h * 4);
            for row in 0..h {
                out.extend_from_slice(unsafe {
                    std::slice::from_raw_parts(y.add(row * s * 4), w * 4)
                });
            }
            return Some(out);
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
        unsafe { to_rgba(&planes, w, h) }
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

#[cfg(target_arch = "aarch64")]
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
    // Native Surface is the container of the ANativeWindow base (+16 on LP64).
    // `String8` is a single pointer, with an indirect AArch64 C++ return.
    let mut result: *const libc::c_char = ptr::null();
    std::arch::asm!("blr {call}", call = in(reg) name,
        in("x0") window.cast::<u8>().sub(16), in("x8") &mut result, clobber_abi("C"));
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

#[cfg(not(target_arch = "aarch64"))]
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
    if rec.texture_connected {
        if let Some(api) = window_api() {
            (api.disconnect)(
                (rec.native_window as *mut u8).sub(16).cast(),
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

pub(super) unsafe fn present_window(
    rec: &mut super::SurfaceRec,
    host: &super::Host,
) -> Result<(), i32> {
    let api = window_api().ok_or(-libc::ENOSYS)?;
    let read = host.gl_read_pixels.ok_or(-libc::ENOSYS)?;
    let (w, h) = (rec.w as usize, rec.h as usize);
    if w == 0 || h == 0 || w > 8192 || h > 8192 || w * h > 4096 * 4096 {
        return Err(-libc::EINVAL);
    }
    let mut rgba = vec![0_u8; w * h * 4];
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
    let window = rec.native_window as *mut c_void;
    if !rec.texture_connected {
        let status = (api.connect)(window.cast::<u8>().sub(16).cast(), NATIVE_WINDOW_API_CPU);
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
    let status = (api.dequeue)(window, &mut buffer, &mut fence);
    if status != 0 {
        return Err(status);
    }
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
    let copy = (|| {
        let dst = Source::map(buffer, libc::PROT_READ | libc::PROT_WRITE).ok_or(-libc::EINVAL)?;
        let desc = dst.desc();
        if !matches!(desc.format, 1 | 2) {
            return Err(-libc::EINVAL);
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
    let status = (api.queue)(window, buffer, -1);
    if status == 0 && std::env::var_os("PENGUDROID_TRACE_VIDEO").is_some() {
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
