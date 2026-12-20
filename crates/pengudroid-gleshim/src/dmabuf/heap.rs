//! Qt snapshot for native EGL drivers with import but no dma-buf export.
//! Allocate a new Linux dma-buf, import it into the current context and
//! GPU-blit into it. Never reuse storage that Qt might still be sampling.
use super::{
    host_error, host_get_integer, DmabufExport, Host, EGL_NONE, GL_LINEAR, GL_TEXTURE_2D,
    GL_TEXTURE_MIN_FILTER,
};
use crate::{HostCallGuard, GL_COLOR_ATTACHMENT0, GL_FRAMEBUFFER_COMPLETE, GL_SCISSOR_TEST};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::fs::FileTypeExt;
use std::sync::OnceLock;

const DRM_FORMAT_ABGR8888: u32 = 0x3432_4241; // RGBA bytes on little endian
const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
const GL_DRAW_FRAMEBUFFER: u32 = 0x8ca9;
const DMA_HEAP_IOCTL_ALLOC: libc::c_ulong = 0xc018_4800;

#[repr(C)]
struct Allocation {
    length: u64,
    fd: u32,
    fd_flags: u32,
    heap_flags: u64,
}

fn layout(w: u32, h: u32) -> Option<(u32, u64)> {
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return None;
    }
    let stride = (w * 4 + 63) & !63;
    let length = u64::from(stride) * u64::from(h);
    (length <= 128 << 20).then_some((stride, length))
}

fn heap() -> Option<&'static std::fs::File> {
    static HEAP: OnceLock<Option<std::fs::File>> = OnceLock::new();
    HEAP.get_or_init(|| {
        // The guest codec allocator emulates this path with memfd. Only the
        // host GL path needs the actual device, under the app's own permissions.
        let _host = HostCallGuard::enter();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/dma_heap/system")
            .ok()?;
        file.metadata()
            .ok()?
            .file_type()
            .is_char_device()
            .then_some(file)
    })
    .as_ref()
}

pub(crate) unsafe fn supported(host: &Host) -> bool {
    if host.create_image_khr.is_none()
        || host.destroy_image_khr.is_none()
        || host.gl_egl_image_target_texture_2d.is_none()
        || host.gl_blit_framebuffer.is_none()
    {
        return false;
    }
    let Some(current) = host.get_current_display else {
        return false;
    };
    supports_import(host, current())
}

unsafe fn supports_import(host: &Host, display: crate::EGLDisplay) -> bool {
    if display.is_null() {
        return false;
    }
    let extensions = (host.query_string)(display, 0x3055);
    !extensions.is_null()
        && std::ffi::CStr::from_ptr(extensions)
            .to_bytes()
            .split(|&b| b == b' ')
            .any(|ext| ext == b"EGL_EXT_image_dma_buf_import")
        && heap().is_some()
}

fn allocate(length: u64) -> Result<OwnedFd, String> {
    let heap = heap().ok_or("no system dma-heap")?;
    let mut request = Allocation {
        length,
        fd: 0,
        fd_flags: (libc::O_RDWR | libc::O_CLOEXEC) as u32,
        heap_flags: 0,
    };
    // SAFETY: Linux dma-heap returns a new dma-buf descriptor on success.
    if unsafe { libc::ioctl(heap.as_raw_fd(), DMA_HEAP_IOCTL_ALLOC, &mut request) } != 0 {
        return Err(format!(
            "DMA_HEAP_IOCTL_ALLOC: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(request.fd as i32) })
}

/// Return an owned fd and pixel stride to the guest AHardwareBuffer allocator.
/// A decoder thread has no current EGL context; use the initialized display.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_allocate_bitmap_dma(
    width: u32,
    height: u32,
    stride: *mut u32,
) -> i32 {
    let Some((pitch, length)) = layout(width, height) else {
        return -1;
    };
    let Some(Ok(host)) = crate::HOST.get() else {
        return -1;
    };
    if stride.is_null()
        || host.create_image_khr.is_none()
        || host.destroy_image_khr.is_none()
        || host.gl_egl_image_target_texture_2d.is_none()
        || crate::hybris_host()
        || !supports_import(host, crate::resolve_display(std::ptr::null_mut()))
    {
        return -1;
    }
    let Ok(fd) = allocate(length) else { return -1 };
    stride.write(pitch / 4);
    fd.into_raw_fd()
}

fn rgba_import_attrs(width: u32, height: u32, fd: i32, pitch: u32) -> [i32; 13] {
    [
        0x3057,
        width as i32,
        0x3056,
        height as i32, // EGL_WIDTH, EGL_HEIGHT
        0x3271,
        DRM_FORMAT_ABGR8888 as i32,
        0x3272,
        fd,
        0x3273,
        0,
        0x3274,
        pitch as i32, // plane 0
        EGL_NONE,
    ]
}

/// HWUI creates an image on its decoder thread before posting the upload to
/// GrallocUploadThread. Re-import the same AHB fd on RenderThread afterwards.
pub(crate) unsafe fn import_bitmap(
    host: &Host,
    display: crate::EGLDisplay,
    buffer: crate::EGLClientBuffer,
) -> Option<crate::EGLImageKHR> {
    type Bitmap = unsafe extern "C" fn(*mut libc::c_void, *mut crate::AhbDesc) -> i32;
    static BITMAP: OnceLock<Option<Bitmap>> = OnceLock::new();
    let bitmap = BITMAP
        .get_or_init(|| {
            crate::sym_ptr(libc::RTLD_DEFAULT, "__pengudroid_bitmap_dma").and_then(crate::cast_fn)
        })
        .as_ref()?;
    let mut desc = crate::AhbDesc::default();
    let fd = bitmap(buffer, &mut desc);
    if fd < 0 {
        return None;
    }
    let attrs = rgba_import_attrs(desc.width, desc.height, fd, desc.stride * 4);
    let image = (host.create_image_khr?)(
        display,
        std::ptr::null_mut(),
        EGL_LINUX_DMA_BUF_EXT,
        std::ptr::null_mut(),
        attrs.as_ptr(),
    );
    if image.is_null() {
        crate::log_once(format_args!(
            "bitmap dma-buf import failed: {}",
            host_error(host)
        ));
    }
    Some(image)
}

#[derive(Clone, Copy, Default)]
pub(crate) struct SnapshotTiming {
    pub alloc_us: u128,
    pub setup_us: u128,
    pub finish_us: u128,
}

/// None means the worker owns a fenced snapshot. Otherwise this thread
/// has already synchronized the returned frame for immediate presentation.
pub(crate) unsafe fn snapshot(
    host: &Host,
    width: u32,
    height: u32,
    mut timing: Option<&mut SnapshotTiming>,
    presenter: Option<&mut super::presenter::Presenter>,
) -> Result<Option<DmabufExport>, String> {
    let (stride, length) = layout(width, height).ok_or("invalid dma-heap dimensions")?;
    let current = host.get_current_display.ok_or("no EGL display query")?;
    let display = current();
    if display.is_null() {
        return Err("no EGL display".into());
    }
    let create = host.create_image_khr.ok_or("no EGL image import")?;
    let destroy = host.destroy_image_khr.ok_or("no EGL image release")?;
    let target = host
        .gl_egl_image_target_texture_2d
        .ok_or("no EGL image texture")?;
    let gen = host.gl_gen_textures.ok_or("no texture allocation")?;
    let bind = host.gl_bind_texture.ok_or("no texture binding")?;
    let parameter = host.gl_tex_parameter_i.ok_or("no texture parameters")?;
    let delete = host.gl_delete_textures.ok_or("no texture release")?;
    let gen_fb = host
        .gl_gen_framebuffers
        .ok_or("no framebuffer allocation")?;
    let bind_fb = host.gl_bind_framebuffer.ok_or("no framebuffer binding")?;
    let attach = host
        .gl_framebuffer_texture_2d
        .ok_or("no framebuffer attachment")?;
    let check = host
        .gl_check_framebuffer_status
        .ok_or("no framebuffer status")?;
    let delete_fb = host
        .gl_delete_framebuffers
        .ok_or("no framebuffer release")?;
    let blit = host.gl_blit_framebuffer.ok_or("no framebuffer blit")?;
    let enabled = host.gl_is_enabled.ok_or("no scissor query")?;
    let disable = host.gl_disable.ok_or("no scissor disable")?;
    let enable = host.gl_enable.ok_or("no scissor enable")?;
    let finish = host.gl_finish.ok_or("no GL completion")?;
    let started = timing.as_ref().map(|_| std::time::Instant::now());
    let fd = allocate(length)?;
    if let (Some(t), Some(start)) = (timing.as_mut(), started) {
        t.alloc_us = start.elapsed().as_micros();
    }
    let frame = DmabufExport {
        fd: fd.as_raw_fd(),
        width,
        height,
        stride,
        fourcc: DRM_FORMAT_ABGR8888,
        modifier: 0,
        offset: 0,
    };
    let attrs = rgba_import_attrs(width, height, fd.as_raw_fd(), stride);
    let image = create(
        display,
        std::ptr::null_mut(),
        EGL_LINUX_DMA_BUF_EXT,
        std::ptr::null_mut(),
        attrs.as_ptr(),
    );
    if image.is_null() {
        return Err(format!("dma-heap EGL import: {}", host_error(host)));
    }
    let old_texture = host_get_integer(host, 0x8069) as u32;
    let old_draw = host_get_integer(host, 0x8ca6) as u32;
    let (mut texture, mut fbo) = (0, 0);
    gen(1, &mut texture);
    gen_fb(1, &mut fbo);
    let result = (|| {
        if texture == 0 || fbo == 0 {
            return Err("dma-heap GL allocation failed".to_owned());
        }
        bind(GL_TEXTURE_2D, texture);
        target(GL_TEXTURE_2D, image);
        parameter(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        // Keep the source FBO bound to READ. Qt handles GL row orientation.
        bind_fb(GL_DRAW_FRAMEBUFFER, fbo);
        attach(
            GL_DRAW_FRAMEBUFFER,
            GL_COLOR_ATTACHMENT0,
            GL_TEXTURE_2D,
            texture,
            0,
        );
        let status = check(GL_DRAW_FRAMEBUFFER);
        if status != GL_FRAMEBUFFER_COMPLETE {
            return Err(format!("dma-heap framebuffer status {status:#x}"));
        }
        let scissor = enabled(GL_SCISSOR_TEST) != 0;
        if scissor {
            disable(GL_SCISSOR_TEST);
        }
        let (w, h) = (width as i32, height as i32);
        blit(0, 0, w, h, 0, 0, w, h, 0x4000, 0x2600); // COLOR_BUFFER_BIT, NEAREST
        if scissor {
            enable(GL_SCISSOR_TEST);
        }
        if let (Some(t), Some(start)) = (timing.as_mut(), started) {
            t.setup_us = start.elapsed().as_micros() - t.alloc_us;
        }
        if let Some(worker) = presenter {
            if worker.submit(host, display, &fd, frame, timing.as_deref().copied()) {
                return Ok(true);
            }
        }
        finish();
        if let (Some(t), Some(start)) = (timing, started) {
            t.finish_us = start.elapsed().as_micros() - t.alloc_us - t.setup_us;
        }
        Ok(false)
    })();
    bind_fb(GL_DRAW_FRAMEBUFFER, old_draw);
    bind(GL_TEXTURE_2D, old_texture);
    delete_fb(1, &fbo);
    delete(1, &texture);
    destroy(display, image);
    if result? {
        return Ok(None);
    }
    Ok(Some(DmabufExport { fd: fd.into_raw_fd(), ..frame }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bitmap_import_uses_visible_size_and_aligned_byte_pitch() {
        for (w, h, stride) in [(92, 92, 96), (575, 431, 576)] {
            let (pitch, length) = layout(w, h).unwrap();
            assert_eq!(pitch, stride * 4);
            assert_eq!(length, u64::from(h * pitch));
            assert_eq!(
                rgba_import_attrs(w, h, 17, pitch),
                [
                    0x3057,
                    w as i32,
                    0x3056,
                    h as i32,
                    0x3271,
                    0x3432_4241,
                    0x3272,
                    17,
                    0x3273,
                    0,
                    0x3274,
                    pitch as i32,
                    EGL_NONE,
                ]
            );
        }
    }

    #[test]
    fn heap_layout_has_aligned_pitch_and_bounded_allocation() {
        assert_eq!(std::mem::size_of::<Allocation>(), 24);
        assert_eq!(layout(720, 1280), Some((2880, 3686400)));
        assert_eq!(layout(721, 2), Some((2944, 5888)));
        assert_eq!(layout(0, 100), None);
        assert_eq!(layout(u32::MAX, 1), None);
        assert_eq!(layout(8192, 8192), None);
    }
}
