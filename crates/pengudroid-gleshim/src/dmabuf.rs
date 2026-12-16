//! EGL dma-buf export, import-only Linux dma-heap snapshots and daemon presentation.
//!
//! This backend does not call Hybris gralloc or its TLS workaround.

use std::ffi::{c_int, CStr};
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};

use pengudroid_proto::Message;

use super::{
    close_fds, ensure_fbo, ensure_host_context, ensure_surface_id, host, host_error,
    host_get_integer, lock_state, EGLClientBuffer, EGLContext, EGLDisplay, EGLImageKHR, EGLSurface,
    EglExportDMABUFImageMESA, EglExportDMABUFImageQueryMESA, Host, SurfaceRec, CURRENT_CONTEXT,
    EGL_GL_TEXTURE_2D_KHR, EGL_NONE, EGL_TRUE, GL_LINEAR, GL_RGBA, GL_TEXTURE_2D,
    GL_TEXTURE_MIN_FILTER,
};

pub(super) mod heap;
pub(super) mod presenter;

static QT_IMPORT_REJECTED: AtomicBool = AtomicBool::new(false);

pub(super) fn qt_import_rejected() -> bool {
    QT_IMPORT_REJECTED.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// dma-buf export
// ---------------------------------------------------------------------------

/// Whether the active host EGL has the complete image/dma-buf export API.
/// This is a runtime property of the loaded driver, not of the CPU architecture.
pub(super) fn is_supported(host: &Host) -> bool {
    host.create_image_khr.is_some()
        && host.destroy_image_khr.is_some()
        && host.export_dmabuf_query.is_some()
        && host.export_dmabuf_export.is_some()
}

/// EGL may return a function pointer even when the initialized display does
/// not support the extension. Calling that stub can crash instead of failing.
pub(super) unsafe fn display_supports_export(host: &Host) -> bool {
    if !is_supported(host) {
        return false;
    }
    let Some(current_display) = host.get_current_display else {
        return false;
    };
    let display = current_display();
    if display.is_null() {
        return false;
    }
    let extensions = (host.query_string)(display, 0x3055); // EGL_EXTENSIONS
    !extensions.is_null()
        && CStr::from_ptr(extensions)
            .to_bytes()
            .split(|&b| b == b' ')
            .any(|ext| {
                ext == b"EGL_MESA_image_dma_buf_export" || ext == b"EGL_EXT_image_dma_buf_export"
            })
}

/// Plane 0 of an exported EGLImage. The caller owns `fd`.
#[derive(Debug, Clone, Copy)]
pub struct DmabufExport {
    pub fd: RawFd,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub offset: u32,
}

/// Export the texture of `surface` as a dma-buf.
///
/// The host context must be current. The internal EGL context value is passed
/// to `eglCreateImageKHR` — Mesa's Iris driver dereferences it and segfaults if
/// `EGL_NO_CONTEXT` is used.
pub fn export_surface_dmabuf(surface: EGLSurface) -> Result<DmabufExport, String> {
    if surface.is_null() {
        return Err("export: null EGLSurface".into());
    }
    let host = host()?;

    unsafe {
        // Direct callers of this helper may not have made the context current
        // even though they set one up earlier.
        ensure_host_context(host)?;
    }
    let (texture, _) = unsafe { ensure_fbo(surface, host)? };
    let rec = unsafe { &*(surface as *const SurfaceRec) };
    if let Some(target) = rec
        .targets
        .iter()
        .find(|target| target.tex == texture)
        .and_then(|target| {
            target
                .flip
                .as_ref()
                .map(|flip| &flip.buffers[flip.last].target)
                .or(target.gralloc.as_ref())
        })
    {
        let fd = unsafe { libc::dup(target.fd) };
        if fd < 0 {
            return Err(format!(
                "cannot duplicate gralloc fd: {}",
                std::io::Error::last_os_error()
            ));
        }
        return Ok(DmabufExport {
            fd,
            width: rec.w,
            height: rec.h,
            stride: target.stride * 4,
            // HAL_BGRA_8888 bytes correspond to DRM RGBA8888 on AArch64 LE.
            fourcc: 0x3432_4152,
            modifier: 0, // DRM_FORMAT_MOD_LINEAR
            offset: 0,
        });
    }
    if !unsafe { display_supports_export(host) } {
        return Err("active EGL display does not advertise dma-buf export".into());
    }
    export_texture(host, texture, rec.w, rec.h)
}

/// The ordinary surface FBO is reused immediately after swap. Qt samples on
/// another thread/process and can retain the latest image indefinitely; the
/// fd alone does not stop that FBO from being overwritten. Export a separate
/// GPU snapshot and leave its storage alive via the dma-buf reference.
pub(super) unsafe fn export_qt_snapshot(
    surface: EGLSurface,
    host: &Host,
) -> Result<DmabufExport, String> {
    let copy = host
        .gl_copy_tex_image_2d
        .ok_or("glCopyTexImage2D unavailable")?;
    let parameter = host.gl_tex_parameter_i.ok_or("glTexParameteri unavailable")?;
    let finish = host.gl_finish.ok_or("glFinish unavailable")?;
    let bind = host.gl_bind_texture.ok_or("glBindTexture unavailable")?;
    let gen = host.gl_gen_textures.ok_or("glGenTextures unavailable")?;
    let delete = host.gl_delete_textures.ok_or("glDeleteTextures unavailable")?;
    let rec = &*(surface as *const SurfaceRec);
    let (width, height) = (rec.w, rec.h);
    // eglSwapBuffers has already bound the surface's framebuffer for reading.
    let previous = host_get_integer(host, 0x8069) as u32; // GL_TEXTURE_BINDING_2D
    let mut texture = 0;
    gen(1, &mut texture);
    if texture == 0 {
        return Err("glGenTextures failed for Qt snapshot".into());
    }
    bind(GL_TEXTURE_2D, texture);
    // The exported texture must be complete without a mipmap chain.
    parameter(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
    copy(
        GL_TEXTURE_2D,
        0,
        GL_RGBA as u32,
        0,
        0,
        width as i32,
        height as i32,
        0,
    );
    bind(GL_TEXTURE_2D, previous);
    let result = export_texture(host, texture, width, height);
    if result.is_ok() {
        finish(); // Publish the fd only after the GPU copy has completed.
    }
    delete(1, &texture);
    result
}

fn export_texture(host: &Host, texture: u32, width: u32, height: u32) -> Result<DmabufExport, String> {
    let create_image = host
        .create_image_khr
        .ok_or("eglCreateImageKHR unavailable")?;
    let destroy_image = host
        .destroy_image_khr
        .ok_or("eglDestroyImageKHR unavailable")?;
    let query_image = host
        .export_dmabuf_query
        .ok_or_else(|| "EGL_MESA/EXT_image_dma_buf_export is unavailable".to_string())?;
    let export_image = host
        .export_dmabuf_export
        .ok_or_else(|| "EGL_MESA/EXT_image_dma_buf_export is unavailable".to_string())?;

    // The display and current context. Never pass `EGL_NO_CONTEXT`.
    let (cached_display, cached_context) = {
        let st = lock_state();
        let own = CURRENT_CONTEXT.with(|c| c.get());
        (st.display, if own != 0 { own } else { st.context })
    };
    let current_context = host
        .get_current_context
        .map(|f| unsafe { f() })
        .unwrap_or(std::ptr::null_mut());
    let context = if current_context.is_null() {
        if cached_context == 0 {
            return Err("export: no current EGLContext".into());
        }
        cached_context as EGLContext
    } else {
        current_context
    };
    // Prefer the display this process actually initialized: every image this
    // module creates is created against that one, and Mesa's dma-buf entry
    // points validate the display before anything else.
    let display = if cached_display != 0 {
        cached_display as EGLDisplay
    } else {
        host.get_current_display
            .map(|f| unsafe { f() })
            .unwrap_or(std::ptr::null_mut())
    };
    if display.is_null() {
        return Err("export: display is not initialized".into());
    }

    // SAFETY: the texture belongs to the current context and `image` is
    // destroyed below on every path.
    let preserve = [0x30D2, EGL_TRUE as c_int, EGL_NONE]; // EGL_IMAGE_PRESERVED_KHR
    let image = unsafe {
        create_image(
            display,
            context,
            EGL_GL_TEXTURE_2D_KHR,
            texture as usize as EGLClientBuffer,
            preserve.as_ptr(),
        )
    };
    if image.is_null() {
        return Err(format!("eglCreateImageKHR failed: {}", host_error(host)));
    }

    let result = export_plane0(
        host,
        display,
        image,
        query_image,
        export_image,
        width,
        height,
    );
    // SAFETY: `image` was created above and is not used afterwards.
    unsafe { destroy_image(display, image) };
    result
}

fn export_plane0(
    host: &Host,
    display: EGLDisplay,
    image: EGLImageKHR,
    query_image: EglExportDMABUFImageQueryMESA,
    export_image: EglExportDMABUFImageMESA,
    width: u32,
    height: u32,
) -> Result<DmabufExport, String> {
    let mut fourcc: c_int = 0;
    let mut num_planes: c_int = 0;
    let mut modifiers = [0u64; 4];

    // SAFETY: `image` is live, the out-pointers are valid, and `modifiers` has
    // room for the number of planes the extension reports.
    let ok = unsafe {
        query_image(
            display,
            image,
            &mut fourcc,
            &mut num_planes,
            modifiers.as_mut_ptr(),
        )
    };
    if ok != EGL_TRUE {
        return Err(format!(
            "eglExportDMABUFImageQueryMESA failed: {}",
            host_error(host)
        ));
    }
    if num_planes != 1 {
        return Err(format!("single-plane dma-buf required, got {num_planes} planes"));
    }

    let mut fds = [-1i32; 4];
    let mut strides = [0i32; 4];
    let mut offsets = [0i32; 4];
    // SAFETY: three arrays of at least one `int`, as required.
    let ok = unsafe {
        export_image(
            display,
            image,
            fds.as_mut_ptr(),
            strides.as_mut_ptr(),
            offsets.as_mut_ptr(),
        )
    };
    if ok != EGL_TRUE {
        close_exported_fds(&fds);
        return Err(format!(
            "eglExportDMABUFImageMESA failed: {}",
            host_error(host)
        ));
    }
    if fds[0] < 0 || strides[0] <= 0 || offsets[0] < 0 {
        close_exported_fds(&fds);
        return Err("dma-buf export returned invalid plane metadata".into());
    }

    Ok(DmabufExport {
        fd: fds[0],
        width,
        height,
        stride: strides[0] as u32,
        fourcc: fourcc as u32,
        modifier: modifiers[0],
        offset: offsets[0] as u32,
    })
}

fn close_exported_fds(fds: &[RawFd]) {
    for (i, &fd) in fds.iter().enumerate() {
        if fd >= 0 && !fds[..i].contains(&fd) {
            // SAFETY: these fds are owned by us and not closed elsewhere.
            unsafe { libc::close(fd) };
        }
    }
}

/// Send one `PresentDmabuf` and return its resolved surface ID on ACK.
/// The daemon can acknowledge a dropped frame; this is not a Qt swap.
///
/// The state mutex serializes socket requests and their replies. Never
/// wait for GPU work while holding it.
pub(super) unsafe fn present_dmabuf(
    surface: EGLSurface,
    frame: &DmabufExport,
    immutable: bool,
) -> Result<u32, String> {
    let mut st = lock_state();
    // SAFETY: every non-null surface is a `SurfaceRec` this module allocated.
    let rec = &mut *(surface as *mut SurfaceRec);
    let surface_id = ensure_surface_id(&mut st, rec)?;
    present_frame(&mut st, surface_id, frame, immutable)?;
    Ok(surface_id)
}

fn present_frame(
    st: &mut super::State,
    surface_id: u32,
    frame: &DmabufExport,
    immutable: bool,
) -> Result<(), String> {
    let DmabufExport { width, height, stride, fourcc, modifier, offset, fd } = *frame;

    let conn = st
        .conn
        .take()
        .ok_or_else(|| "daemon is unavailable".to_string())?;

    let mut io_failure = false;
    let result = (|| -> Result<(), String> {
        let msg = Message::PresentDmabuf {
            surface_id,
            width,
            height,
            stride,
            fourcc,
            modifier,
            offset,
            top_down: false,
            immutable,
        };
        conn.send_message(&msg, &[fd]).map_err(|e| {
            io_failure = true;
            format!("PresentDmabuf send failed: {e}")
        })?;
        let (reply, fds) = conn.recv_message().map_err(|e| {
            io_failure = true;
            format!("PresentDmabuf reply failed: {e}")
        })?;
        close_fds(&fds);
        match reply {
            Message::Ack => Ok(()),
            Message::Error { code, message } => {
                if immutable && code == -libc::EOPNOTSUPP {
                    QT_IMPORT_REJECTED.store(true, Ordering::Relaxed);
                }
                Err(format!("present rejected ({code}): {message}"))
            }
            other => Err(format!("unexpected present reply: {other:?}")),
        }
    })();

    if io_failure {
        // Dead socket: allow a later swap to reconnect.
        st.conn = None;
        st.connect_attempted = false;
    } else {
        st.conn = Some(conn);
    }
    if std::env::var_os("PENGUDROID_TRACE_GLESHIM").is_some() {
        match &result {
            Ok(()) => eprintln!("[gleshim] presented surface {surface_id} {width}x{height}"),
            Err(e) => eprintln!("[gleshim] present failed: {e}"),
        }
    }
    result
}
