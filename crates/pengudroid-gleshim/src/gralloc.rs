//! Native Hybris gralloc allocation, GPU flip and wl_shm presentation.
//!
//! This backend never handles EGL_MESA/EXT dma-buf export; that independent
//! implementation lives in `dmabuf.rs`.

use std::ffi::{c_char, c_int, c_void, CString};
use std::os::fd::RawFd;
use std::sync::{Condvar, Mutex, Once, OnceLock};

use pengudroid_proto::abi::{ANDROID_RGBA_8888, HAL_BGRA_8888, NATIVE_FD_FLAG, WLEGL_FD_FLAG};
use pengudroid_proto::{BufferCrop, Message};
use pengudroid_socket::Connection;

/// WLEGL shares `PresentShm`'s native window identity with the other
/// transports; protocol v14 carries the allocation id in its own field.

/// `android_wlegl` needs the whole `native_handle_t`, not just one mmap-able
/// fd: `create_handle(num_fds, ints)` plus one `add_fd` per descriptor.
/// Keeping the two pieces next to the target makes both presentation paths
/// (wl_shm and android_wlegl) usable on the very same allocation.
#[derive(Clone)]
struct WleglHandle {
    fds: Vec<RawFd>,
    ints: Vec<i32>,
    /// Process-unique id of the backing allocation. The daemon keys its
    /// wl_buffer on it: gralloc0 int words are identical for every same-size
    /// allocation on the ARM32 MediaTeк stack, and the fd inode is not
    /// distinctive either, so two flip buffers would otherwise collapse
    /// onto one wl_buffer and the screen would freeze on the first frame.
    alloc_id: u32,
}

fn wlegl_handle(handle: *mut c_void) -> Option<WleglHandle> {
    static NEXT_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    if handle.is_null() {
        return None;
    }
    let header = handle as *const i32;
    let (num_fds, num_ints) = unsafe { (*header.add(1), *header.add(2)) };
    if !(1..=64).contains(&num_fds) || !(0..=1024).contains(&num_ints) {
        return None;
    }
    let mut fds = Vec::with_capacity(num_fds as usize);
    for index in 0..num_fds as usize {
        fds.push(unsafe { *header.add(3 + index) });
    }
    let mut ints = Vec::with_capacity(num_ints as usize);
    for index in 0..num_ints as usize {
        ints.push(unsafe { *header.add(3 + num_fds as usize + index) });
    }
    Some(WleglHandle {
        fds,
        ints,
        alloc_id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    })
}

/// True when the launcher opted into the compositor's native-buffer transport.
/// It needs no capability probe on the guest side: the daemon decides and
/// falls back to wl_shm if the compositor lacks `android_wlegl`.
pub(super) fn wlegl_requested() -> bool {
    env_truthy("PENGUDROID_GRALLOC_WLEGL")
}

/// The daemon attaches the native buffer to Lipstick directly (the ARM32
/// transport) instead of sampling it through its own EGL presenter. The
/// compositor shows the buffer as is, so the guest must deliver it upright:
/// the Y-flip that the EGL presenter path skips has to happen here.
pub(super) fn wlegl_buffer_requested() -> bool {
    wlegl_requested() && env_truthy("PENGUDROID_WLEGL_BUFFER")
}

// One process-lifetime EGL display. Decide before allocating flip buffers so
// the ring, the render thread and the presenter all use the same sync mode.
static ARM_HYBRIS_ASYNC: OnceLock<bool> = OnceLock::new();

fn request_async(default: bool) -> bool {
    std::env::var("PENGUDROID_GRALLOC_ASYNC")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(default)
}

#[cfg(any(target_arch = "arm", test))]
fn arm_fences_available(version: (c_int, c_int), complete_api: bool) -> bool {
    // Hybris can export EGL 1.5 wrappers even if the vendor only implements
    // 1.4. A non-null wrapper may jump to NULL before it can return an error.
    // EGL_KHR_fence_sync alone does not validate our core-first dispatch.
    version >= (1, 5) && complete_api
}

#[cfg(target_arch = "arm")]
pub(super) fn configure_arm_sync(host: &Host, version: (c_int, c_int)) {
    ARM_HYBRIS_ASYNC.get_or_init(|| {
        let complete = host.create_sync.is_some()
            && host.client_wait_sync.is_some()
            && host.destroy_sync.is_some();
        // Compatibility packages can opt out even on a driver claiming 1.5.
        let default =
            wlegl_requested() && option_env!("PENGUDROID_GRALLOC_ASYNC_DEFAULT") != Some("0");
        let enabled = arm_fences_available(version, complete) && request_async(default);
        eprintln!(
            "[gleshim:gralloc] ARM Hybris EGL {}.{} fence_api={} sync={}",
            version.0,
            version.1,
            complete,
            if enabled { "eglCreateSync" } else { "glFinish" },
        );
        enabled
    });
}

/// WLEGL normally uses fenced async presentation. The legacy SHM path keeps
/// its historical opt-in; an explicit 0/false disables either async path.
pub(super) fn async_requested() -> bool {
    ARM_HYBRIS_ASYNC
        .get()
        .copied()
        .unwrap_or_else(|| request_async(wlegl_requested()))
}

#[test]
fn arm_hybris_wrappers_are_not_proof_of_fence_support() {
    assert!(!arm_fences_available((0, 0), true));
    assert!(!arm_fences_available((1, 4), true));
    assert!(!arm_fences_available((1, 5), false));
    assert!(arm_fences_available((1, 5), true));
}

use super::{
    cast_fn, close_fds, context_info, ensure_surface_id, env_truthy, host, host_error,
    host_get_integer, hybris_host, hybris_tls, input_trace_now_ms, lock_state,
    notify_frame_presented_vsync, pace_swap, sym_ptr, EGLClientBuffer, EGLDisplay, EGLSurface,
    EGLSync, Host, SurfaceRec, Target, CURRENT_CONTEXT, EGL_CONDITION_SATISFIED_KHR,
    FRAME_TRACE_STATE, GL_COLOR_ATTACHMENT0, GL_COLOR_BUFFER_BIT, GL_FRAMEBUFFER,
    GL_FRAMEBUFFER_COMPLETE, GL_NEAREST, GL_SCISSOR_TEST, GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER,
    GL_TEXTURE_MIN_FILTER,
};

pub(super) struct GrallocTarget {
    pub(super) handle: *mut c_void,
    pub(super) fd: RawFd,
    pub(super) stride: u32,
    /// Full native handle, used when the daemon presents via android_wlegl.
    wlegl: Option<WleglHandle>,
}

impl Drop for GrallocTarget {
    fn drop(&mut self) {
        if self.handle.is_null() {
            return;
        }
        // GL textures/FBOs are deleted by eglDestroySurface before this point.
        // Releasing the native handle closes its fds and drops our allocation
        // reference; compositor imports and queued async frames own their own.
        unsafe {
            match host().and_then(|host| gralloc_api(host)) {
                Ok(api) => {
                    let rc = (api.release)(self.handle, 1);
                    let survived = libc::fcntl(self.fd, libc::F_GETFD) != -1;
                    eprintln!(
                        "[gleshim:gralloc] released fd={} handle={:p} rc={rc} fd_closed={}",
                        self.fd, self.handle, !survived
                    );
                }
                Err(error) => eprintln!(
                    "[gleshim:gralloc] cannot release handle={:p}: {error}",
                    self.handle
                ),
            }
        }
    }
}

pub(super) struct GrallocFlipBuffer {
    pub(super) target: GrallocTarget,
    pub(super) fbo: u32,
    /// The imported texture backing this flip buffer's FBO. It owns the GL
    /// driver's dmabuf import of the plane; deleting the FBO alone leaks that
    /// reference (measured: +3 gralloc fds per screen switch).
    pub(super) texture: u32,
    /// FBOs are context-local even when their texture belongs to a share group.
    pub(super) owner: u64,
}

pub(super) struct GrallocFlip {
    pub(super) buffers: Vec<GrallocFlipBuffer>,
    pub(super) next: usize,
    pub(super) last: usize,
}

type ShaderSource = unsafe extern "C" fn(u32, i32, *const *const c_char, *const i32);
type ShaderIv = unsafe extern "C" fn(u32, u32, *mut i32);
type ShaderInfoLog = unsafe extern "C" fn(u32, i32, *mut i32, *mut c_char);
type Uniform1i = unsafe extern "C" fn(i32, i32);
type GenObjects = unsafe extern "C" fn(i32, *mut u32);
type BindObject = unsafe extern "C" fn(u32);

#[derive(Clone, Copy)]
struct ShaderApi {
    create_shader: unsafe extern "C" fn(u32) -> u32,
    shader_source: ShaderSource,
    compile_shader: BindObject,
    get_shader_iv: ShaderIv,
    shader_info_log: ShaderInfoLog,
    create_program: unsafe extern "C" fn() -> u32,
    attach_shader: unsafe extern "C" fn(u32, u32),
    link_program: BindObject,
    get_program_iv: ShaderIv,
    program_info_log: ShaderInfoLog,
    use_program: BindObject,
    get_uniform_location: unsafe extern "C" fn(u32, *const c_char) -> i32,
    uniform1i: Uniform1i,
    gen_vao: GenObjects,
    bind_vao: BindObject,
    draw_arrays: unsafe extern "C" fn(u32, i32, i32),
    active_texture: BindObject,
}

#[derive(Clone, Copy)]
struct ShaderFlipState {
    api: ShaderApi,
    program: u32,
    vao: u32,
}

unsafe fn resolve_shader_proc(host: &Host, name: &str) -> Option<*mut c_void> {
    let get = host.get_proc_address?;
    let name = CString::new(name).ok()?;
    let pointer = get(name.as_ptr());
    if pointer.is_null() {
        sym_ptr(host.gles_handle as *mut c_void, name.to_str().ok()?)
    } else {
        Some(pointer)
    }
}

unsafe fn load_shader_api(host: &Host) -> Result<ShaderApi, String> {
    macro_rules! load {
        ($name:literal, $ty:ty) => {
            resolve_shader_proc(host, $name)
                .and_then(cast_fn::<$ty>)
                .ok_or_else(|| format!("{} is unavailable", $name))?
        };
    }
    Ok(ShaderApi {
        create_shader: load!("glCreateShader", unsafe extern "C" fn(u32) -> u32),
        shader_source: load!("glShaderSource", ShaderSource),
        compile_shader: load!("glCompileShader", BindObject),
        get_shader_iv: load!("glGetShaderiv", ShaderIv),
        shader_info_log: load!("glGetShaderInfoLog", ShaderInfoLog),
        create_program: load!("glCreateProgram", unsafe extern "C" fn() -> u32),
        attach_shader: load!("glAttachShader", unsafe extern "C" fn(u32, u32)),
        link_program: load!("glLinkProgram", BindObject),
        get_program_iv: load!("glGetProgramiv", ShaderIv),
        program_info_log: load!("glGetProgramInfoLog", ShaderInfoLog),
        use_program: load!("glUseProgram", BindObject),
        get_uniform_location: load!(
            "glGetUniformLocation",
            unsafe extern "C" fn(u32, *const c_char) -> i32
        ),
        uniform1i: load!("glUniform1i", Uniform1i),
        gen_vao: load!("glGenVertexArrays", GenObjects),
        bind_vao: load!("glBindVertexArray", BindObject),
        draw_arrays: load!("glDrawArrays", unsafe extern "C" fn(u32, i32, i32)),
        active_texture: load!("glActiveTexture", BindObject),
    })
}

unsafe fn shader_info(api: &ShaderApi, shader: u32, program: bool) -> String {
    let mut bytes = vec![0u8; 2048];
    let mut length = 0i32;
    if program {
        (api.program_info_log)(
            shader,
            bytes.len() as i32,
            &mut length,
            bytes.as_mut_ptr() as *mut c_char,
        );
    } else {
        (api.shader_info_log)(
            shader,
            bytes.len() as i32,
            &mut length,
            bytes.as_mut_ptr() as *mut c_char,
        );
    }
    String::from_utf8_lossy(&bytes[..length.max(0) as usize]).into_owned()
}

unsafe fn compile_flip_shader(api: &ShaderApi, kind: u32, source: &str) -> Result<u32, String> {
    let shader = (api.create_shader)(kind);
    if shader == 0 {
        return Err("glCreateShader returned 0".into());
    }
    let source = CString::new(source).unwrap();
    let pointer = source.as_ptr();
    (api.shader_source)(shader, 1, &pointer, std::ptr::null());
    (api.compile_shader)(shader);
    let mut ok = 0;
    (api.get_shader_iv)(shader, 0x8B81, &mut ok); // GL_COMPILE_STATUS
    if ok == 0 {
        return Err(format!(
            "shader compilation failed: {}",
            shader_info(api, shader, false)
        ));
    }
    Ok(shader)
}

unsafe fn create_shader_flip_state(host: &Host) -> Result<ShaderFlipState, String> {
    let started = std::time::Instant::now();
    let api = load_shader_api(host)?;
    let vertex = compile_flip_shader(
        &api,
        0x8B31,
        "#version 300 es
out vec2 v_uv;
void main() {
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    v_uv = vec2(p.x, 1.0 - p.y);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}",
    )?;
    let fragment = compile_flip_shader(
        &api,
        0x8B30,
        "#version 300 es
precision mediump float;
in vec2 v_uv;
uniform sampler2D u_texture;
out vec4 out_color;
void main() { out_color = texture(u_texture, v_uv); }",
    )?;
    let program = (api.create_program)();
    (api.attach_shader)(program, vertex);
    (api.attach_shader)(program, fragment);
    (api.link_program)(program);
    let mut ok = 0;
    (api.get_program_iv)(program, 0x8B82, &mut ok); // GL_LINK_STATUS
    if ok == 0 {
        return Err(format!(
            "shader link failed: {}",
            shader_info(&api, program, true)
        ));
    }
    let mut vao = 0;
    (api.gen_vao)(1, &mut vao);
    if vao == 0 {
        return Err("glGenVertexArrays returned 0".into());
    }
    let location = (api.get_uniform_location)(program, c"u_texture".as_ptr());
    (api.use_program)(program);
    (api.uniform1i)(location, 0);
    if std::env::var_os("PENGUDROID_PROFILE_GRALLOC").is_some() {
        eprintln!(
            "[gleshim:gralloc:setup] shader flip program={:.2}ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
    Ok(ShaderFlipState { api, program, vao })
}

fn shader_flip_state(host: &Host, serial: u64) -> Option<ShaderFlipState> {
    static STATES: OnceLock<Mutex<std::collections::HashMap<u64, Option<ShaderFlipState>>>> =
        OnceLock::new();
    let states = STATES.get_or_init(Default::default);
    if let Some(state) = states
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&serial)
        .copied()
    {
        return state;
    }
    let state = unsafe { create_shader_flip_state(host) }
        .map_err(|error| {
            eprintln!("[gleshim:gralloc] shader flip unavailable, using blit fallback: {error}");
            error
        })
        .ok();
    states
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(serial, state);
    state
}

unsafe fn shader_flip_draw(
    host: &Host,
    serial: u64,
    texture: u32,
    width: u32,
    height: u32,
) -> bool {
    let Some(state) = shader_flip_state(host, serial) else {
        return false;
    };
    let api = state.api;
    let previous_program = host_get_integer(host, 0x8B8D) as u32; // GL_CURRENT_PROGRAM
    let previous_vao = host_get_integer(host, 0x85B5) as u32; // GL_VERTEX_ARRAY_BINDING
    let previous_texture = host_get_integer(host, 0x8069) as u32; // GL_TEXTURE_BINDING_2D
    let previous_active = host_get_integer(host, 0x84E0) as u32; // GL_ACTIVE_TEXTURE
    let mut viewport = [0i32; 4];
    if let Some(get) = host.gl_get_integerv {
        get(0x0BA2, viewport.as_mut_ptr());
    }
    let toggles = [0x0B71, 0x0B90, 0x0C11, 0x0BE2, 0x0B44]; // depth/stencil/scissor/blend/cull
    let mut enabled = [false; 5];
    if let (Some(is_enabled), Some(disable)) = (host.gl_is_enabled, host.gl_disable) {
        for (index, capability) in toggles.iter().enumerate() {
            enabled[index] = is_enabled(*capability) != 0;
            disable(*capability);
        }
    }
    (api.active_texture)(0x84C0); // GL_TEXTURE0
    if let Some(bind) = host.gl_bind_texture {
        bind(GL_TEXTURE_2D, texture);
    }
    (api.use_program)(state.program);
    (api.bind_vao)(state.vao);
    if let Some(set) = host.gl_viewport {
        set(0, 0, width as i32, height as i32);
    }
    (api.draw_arrays)(0x0004, 0, 3); // GL_TRIANGLES
    (api.use_program)(previous_program);
    (api.bind_vao)(previous_vao);
    if let Some(bind) = host.gl_bind_texture {
        bind(GL_TEXTURE_2D, previous_texture);
    }
    (api.active_texture)(previous_active);
    if let Some(set) = host.gl_viewport {
        set(viewport[0], viewport[1], viewport[2], viewport[3]);
    }
    if let Some(enable) = host.gl_enable {
        for (index, capability) in toggles.iter().enumerate() {
            if enabled[index] {
                enable(*capability);
            }
        }
    }
    true
}

/// Flip the native texture on the GPU because Lipstick's wl_shell ignores
/// wl_buffer transforms. No CPU readback is involved.
pub(super) unsafe fn flip_gralloc_surface(surface: EGLSurface, host: &Host) {
    if std::env::var_os("PENGUDROID_GRALLOC_SHM").is_none()
        || (wlegl_requested() && !async_requested() && !wlegl_buffer_requested())
    {
        return;
    }
    let rec = &mut *(surface as *mut SurfaceRec);
    let current = host
        .get_current_context
        .map(|f| f() as usize)
        .filter(|c| *c != 0)
        .unwrap_or_else(|| CURRENT_CONTEXT.with(|c| c.get()));
    let info = context_info(current);
    let Some(target) = rec
        .targets
        .iter_mut()
        .find(|target| target.group == info.group)
    else {
        return;
    };
    // On the ring HWUI already rendered into the buffer that is presented.
    if ring_active(target) {
        return;
    }
    let Some(flip) = target.flip.as_mut() else {
        return;
    };
    let Some((_, read_fbo)) = target
        .fbos
        .iter()
        .find(|(serial, _)| *serial == info.serial)
    else {
        return;
    };
    let index = if flip.buffers.len() > 1 { flip.next } else { 0 };
    flip.last = index;
    flip.next = (index + 1) % flip.buffers.len().max(1);
    let (read_fbo, write_fbo) = (*read_fbo, flip.buffers[index].fbo);
    let Some(bind) = host.gl_bind_framebuffer else {
        return;
    };
    bind(0x8CA8, read_fbo); // GL_READ_FRAMEBUFFER
    bind(0x8CA9, write_fbo); // GL_DRAW_FRAMEBUFFER
    let mut flipped = false;
    // WLEGL async uses this pass only to select/copy into an alternate output
    // buffer. The source is already upright, so a flipping shader is wrong.
    let shader_flip =
        std::env::var_os("PENGUDROID_GRALLOC_SHADER_FLIP").is_some() && !wlegl_requested();
    if shader_flip {
        flipped = shader_flip_draw(host, info.serial, target.tex, rec.w, rec.h);
    }
    if !flipped {
        let Some(blit) = host.gl_blit_framebuffer else {
            return;
        };
        // HWUI leaves its dirty-rectangle scissor enabled on some frames. The
        // flip is a separate full-surface operation, not part of that damage:
        // glBlitFramebuffer honors scissor, so leaving it enabled can preserve
        // stale pixels in the gralloc target (notably MAX's 420-dpi route).
        let scissor = host
            .gl_is_enabled
            .map(|is_enabled| is_enabled(GL_SCISSOR_TEST) != 0);
        if scissor == Some(true) {
            if let Some(disable) = host.gl_disable {
                disable(GL_SCISSOR_TEST);
            }
        }
        let (dst_y0, dst_y1) = if wlegl_buffer_requested() {
            (rec.h as i32, 0) // the compositor presents this buffer as is
        } else if wlegl_requested() {
            (0, rec.h as i32) // direct copy: no second orientation flip
        } else {
            (rec.h as i32, 0)
        };
        blit(
            0,
            0,
            rec.w as i32,
            rec.h as i32,
            0,
            dst_y0,
            rec.w as i32,
            dst_y1,
            GL_COLOR_BUFFER_BIT,
            GL_NEAREST as u32,
        );
        if scissor == Some(true) {
            if let Some(enable) = host.gl_enable {
                enable(GL_SCISSOR_TEST);
            }
        }
    }
    if !async_requested() {
        if let Some(finish) = host.gl_finish {
            finish();
        }
    }
    bind(GL_FRAMEBUFFER, read_fbo);
}

/// Present the native gralloc allocation through wl_shm. Unlike PresentDmabuf
/// this needs no compositor dma-buf global; wl_shm accepts any mmap-able fd.
pub(super) unsafe fn present_gralloc(surface: EGLSurface) -> Result<(), String> {
    let host = host()?;
    let rec = &mut *(surface as *mut SurfaceRec);
    let current = host
        .get_current_context
        .map(|f| f() as usize)
        .filter(|c| *c != 0)
        .unwrap_or_else(|| CURRENT_CONTEXT.with(|c| c.get()));
    let info = context_info(current);
    let target = rec
        .targets
        .iter()
        .rev()
        .find(|target| target.group == info.group)
        .and_then(|target| {
            // With the daemon-side EGL presenter (AArch64) the surface
            // allocation is sampled directly, so no auxiliary guest flip
            // target is involved. The manual android_wlegl buffer (ARM32)
            // is shown as is by Lipstick and needs the flipped copy.
            if ring_active(target) {
                ring_output(target, ring_slot(target))
            } else if wlegl_requested() && !wlegl_buffer_requested() {
                target.gralloc.as_ref()
            } else {
                target
                    .flip
                    .as_ref()
                    .map(|flip| &flip.buffers[flip.last].target)
                    .or(target.gralloc.as_ref())
            }
        })
        .ok_or_else(|| "surface has no gralloc target for the current context".to_string())?;
    let fd = libc::dup(target.fd);
    if fd < 0 {
        return Err(format!(
            "cannot duplicate gralloc fd: {}",
            std::io::Error::last_os_error()
        ));
    }
    let stride_bytes = target.stride * 4;
    let wlegl = target.wlegl.clone();
    if wlegl_requested() {
        sync_gralloc_for_present(host, target, rec.w, rec.h);
    }
    let result = present_gralloc_fd(fd, rec, stride_bytes, wlegl.as_ref());
    libc::close(fd);
    result
}

/// Invalidate the compositor's view of the native buffer after a GPU write.
///
/// Lipstick imports the gralloc buffer as an EGLImage once; without a
/// `hybris_gralloc_lock`/`unlock` pair it keeps showing the pixels that were
/// present at import time, so a GPU-rendered guest appears frozen while its
/// FBO content keeps changing. The CPU paint path did this implicitly, which
/// is why the probe worked and the guest did not.
unsafe fn sync_gralloc_for_present(host: &Host, target: &GrallocTarget, width: u32, height: u32) {
    let Ok(api) = gralloc_api(host) else {
        return;
    };
    let mut vaddr: *mut c_void = std::ptr::null_mut();
    let rc = (api.lock)(
        target.handle,
        0x303,
        0,
        0,
        width as i32,
        height as i32,
        &mut vaddr,
    );
    if rc == 0 {
        // Cache invalidation only. With WLEGL the daemon samples the native
        // texture directly, so no pixel write is needed here.
        let _ = (api.unlock)(target.handle);
    }
}

/// Send one already-synchronized native buffer. The caller retains ownership
/// of `fd`; the socket duplicates it into the daemon during SCM_RIGHTS send.
fn present_gralloc_fd(
    fd: RawFd,
    rec: &mut SurfaceRec,
    stride: u32,
    wlegl: Option<&WleglHandle>,
) -> Result<(), String> {
    let mut st = lock_state();
    let surface_id = ensure_surface_id(&mut st, rec)?;
    let mut conn = st
        .conn
        .take()
        .ok_or_else(|| "daemon is unavailable".to_string())?;
    let native_window = rec.presenter_window();
    let result = transmit_gralloc(
        &mut conn,
        surface_id,
        rec.w,
        rec.h,
        stride,
        fd,
        native_window,
        rec.presenter_serial,
        wlegl,
    );
    if result.is_err() {
        st.conn = None;
        st.connect_attempted = false;
    } else {
        st.conn = Some(conn);
    }
    result
}

/// Worker-side variant which does not retain a raw SurfaceRec pointer.
fn present_gralloc_metadata(
    surface_id: u32,
    width: u32,
    height: u32,
    stride: u32,
    fd: RawFd,
    native_window: u64,
    presenter_serial: u64,
    wlegl: Option<&WleglHandle>,
) -> Result<(), String> {
    let mut st = lock_state();
    let mut conn = st
        .conn
        .take()
        .ok_or_else(|| "daemon is unavailable".to_string())?;
    let result = transmit_gralloc(
        &mut conn,
        surface_id,
        width,
        height,
        stride,
        fd,
        native_window,
        presenter_serial,
        wlegl,
    );
    if result.is_err() {
        st.conn = None;
        st.connect_attempted = false;
    } else {
        st.conn = Some(conn);
    }
    result
}

fn transmit_gralloc(
    conn: &mut Connection,
    surface_id: u32,
    width: u32,
    height: u32,
    stride: u32,
    fd: RawFd,
    native_window: u64,
    presenter_serial: u64,
    wlegl: Option<&WleglHandle>,
) -> Result<(), String> {
    let use_wlegl = wlegl_requested();
    static REPORTED: std::sync::Once = std::sync::Once::new();
    REPORTED.call_once(|| {
        eprintln!(
            "[gleshim:gralloc] presentation transport: {}",
            if use_wlegl && wlegl.is_some() {
                "android_wlegl"
            } else {
                "wl_shm"
            }
        );
    });
    match wlegl.filter(|_| use_wlegl) {
        Some(handle) => {
            // android_wlegl needs every fd of the native handle plus its ints;
            // the daemon builds `create_handle`/`add_fd`/`create_buffer` from
            // this instead of importing the fd into a wl_shm pool.
            let message = Message::PresentShm {
                surface_id,
                width,
                height,
                stride,
                format: HAL_BGRA_8888 as u32 | NATIVE_FD_FLAG | WLEGL_FD_FLAG,
                native_window,
                alloc_id: handle.alloc_id,
                presenter_serial,
                crop: BufferCrop::full(width as i32, height as i32),
            };
            conn.send_message(&message, &handle.fds)
                .map_err(|e| format!("android_wlegl native handle send failed: {e}"))?;
            // The int words ride in a small extra frame right after the fd
            // list, so no protocol struct changes and the receiver can tell
            // the two parts apart by WLEGL_MAGIC.
            let mut ints = Vec::with_capacity(handle.ints.len() * 4);
            for word in &handle.ints {
                ints.extend_from_slice(&word.to_le_bytes());
            }
            conn.send_frame(&ints, &[])
                .map_err(|e| format!("android_wlegl native ints send failed: {e}"))?;
        }
        None => {
            // wl_shm presentation of gralloc buffers is deprecated and stays
            // disabled: android_wlegl is the only supported transport. The
            // legacy branch remains reachable only behind an explicit opt-in.
            if !env_truthy("PENGUDROID_DEPRECATED_WLSHM") {
                return Err(
                    "android_wlegl unavailable for this allocation; wl_shm gralloc presentation is disabled"
                        .to_string(),
                );
            }
            let message = Message::PresentShm {
                surface_id,
                width,
                height,
                stride,
                format: ANDROID_RGBA_8888 | NATIVE_FD_FLAG,
                native_window,
                alloc_id: 0,
                presenter_serial,
                crop: BufferCrop::full(width as i32, height as i32),
            };
            conn.send_message(&message, &[fd])
                .map_err(|e| format!("gralloc wl_shm send failed: {e}"))?;
        }
    }
    let (reply, fds) = conn
        .recv_message()
        .map_err(|e| format!("gralloc present reply failed: {e}"))?;
    close_fds(&fds);
    match reply {
        Message::Ack => Ok(()),
        Message::Error { code, message } => {
            Err(format!("gralloc present rejected ({code}): {message}"))
        }
        other => Err(format!("unexpected gralloc present reply: {other:?}")),
    }
}

fn close_wlegl_fds(handle: &Option<WleglHandle>) {
    if let Some(handle) = handle {
        for &fd in &handle.fds {
            unsafe {
                libc::close(fd);
            }
        }
    }
}

struct PendingGrallocFrame {
    sequence: u64,
    surface: usize,
    surface_id: u32,
    width: u32,
    height: u32,
    stride: u32,
    fd: RawFd,
    native_window: u64,
    presenter_serial: u64,
    wlegl: Option<WleglHandle>,
    display: usize,
    sync: usize,
    /// Output buffer the frame was rendered into; it may be reused once this
    /// frame has been acknowledged.
    slot: usize,
    frame: u64,
    touch_seq: u64,
    touch_kind: &'static str,
    touch_recv_ms: u64,
}

static NEXT_PRESENT_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Default)]
struct AsyncOutstanding {
    /// Frames queued and not yet acknowledged, per surface.
    counts: std::collections::HashMap<usize, usize>,
    /// The same per output buffer: a buffer may be rendered into again once
    /// no unacknowledged frame uses it.
    slots: std::collections::HashMap<(usize, usize), usize>,
}

/// How many frames may wait for the compositor at once: two by default, each
/// with its own output buffer. Three (`PENGUDROID_ASYNC_DEPTH=3`) lets the
/// guest run a frame ahead of a slow compositor reply instead of stalling
/// RenderThread — and with it the main thread in `syncAndDrawFrame` — when two
/// frames are still in flight; over eight swipes it made no measurable
/// difference on the Dialog-S, so the third full-screen buffer stays opt-in.
fn async_depth_limit() -> usize {
    std::env::var("PENGUDROID_ASYNC_DEPTH")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|depth| (2..=3).contains(depth))
        .unwrap_or(2)
}

/// Output buffers the asynchronous presenter needs for the current depth.
pub(super) fn async_output_buffers() -> usize {
    async_depth_limit()
}

fn slot_outstanding(outstanding: &AsyncOutstanding, surface: usize, slot: usize) -> usize {
    outstanding
        .slots
        .get(&(surface, slot))
        .copied()
        .unwrap_or(0)
}

fn total_outstanding(outstanding: &AsyncOutstanding, surface: usize) -> usize {
    outstanding.counts.get(&surface).copied().unwrap_or(0)
}

/// Block until `slot` of `surface` carries no unacknowledged frame and fewer
/// than the depth limit frames of the surface are in flight.
fn wait_for_slot<'a>(
    mut outstanding: std::sync::MutexGuard<'a, AsyncOutstanding>,
    ready: &std::sync::Condvar,
    surface: usize,
    slot: usize,
) -> std::sync::MutexGuard<'a, AsyncOutstanding> {
    let limit = async_depth_limit();
    while slot_outstanding(&outstanding, surface, slot) > 0
        || total_outstanding(&outstanding, surface) >= limit
    {
        outstanding = ready.wait(outstanding).unwrap_or_else(|e| e.into_inner());
    }
    outstanding
}

fn async_outstanding() -> &'static (Mutex<AsyncOutstanding>, Condvar) {
    static OUTSTANDING: OnceLock<(Mutex<AsyncOutstanding>, Condvar)> = OnceLock::new();
    OUTSTANDING.get_or_init(|| (Mutex::new(AsyncOutstanding::default()), Condvar::new()))
}

fn async_presenter() -> &'static std::sync::mpsc::Sender<PendingGrallocFrame> {
    static SENDER: OnceLock<std::sync::mpsc::Sender<PendingGrallocFrame>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<PendingGrallocFrame>();
        std::thread::Builder::new()
            .name("pengudroid-present".into())
            .spawn(move || {
                while let Ok(frame) = rx.recv() {
                    let Ok(host) = host() else { break };
                    let wait_started = std::time::Instant::now();
                    let waited = host.client_wait_sync.map(|wait| unsafe { wait(
                        frame.display as EGLDisplay,
                        frame.sync as EGLSync,
                        0,
                        1_000_000_000,
                    ) });
                    let wait_elapsed = wait_started.elapsed();
                    if let Some(destroy) = host.destroy_sync {
                        unsafe { destroy(frame.display as EGLDisplay, frame.sync as EGLSync); }
                    }
                    let present_started = std::time::Instant::now();
                    let trace = std::env::var_os("PENGUDROID_TRACE_WLEGL_FRAMES").is_some();
                    if trace {
                        eprintln!(
                            "[gleshim:wlegl] present begin seq={} surface={:x} surface_id={} native={:#x} alloc={} {}x{}",
                            frame.sequence, frame.surface, frame.surface_id, frame.native_window,
                            frame.wlegl.as_ref().map(|handle| handle.alloc_id).unwrap_or(0),
                            frame.width, frame.height,
                        );
                    }
                    let result = if waited == Some(EGL_CONDITION_SATISFIED_KHR) {
                        present_gralloc_metadata(
                            frame.surface_id, frame.width, frame.height, frame.stride, frame.fd,
                            frame.native_window,
                            frame.presenter_serial,
                            frame.wlegl.as_ref(),
                        )
                    } else {
                        Err(format!("async GPU fence did not signal: {waited:?}"))
                    };
                    let present_elapsed = present_started.elapsed();
                    if trace {
                        eprintln!(
                            "[gleshim:wlegl] present end seq={} surface_id={} native={:#x} success={}",
                            frame.sequence, frame.surface_id, frame.native_window, result.is_ok(),
                        );
                    }
                    unsafe { libc::close(frame.fd); }
                    // queue_gralloc_async duplicated every native-handle fd:
                    // the EGL surface may already have released its allocation.
                    close_wlegl_fds(&frame.wlegl);
                    if result.is_ok() {
                        notify_frame_presented_vsync();
                    }
                    if std::env::var_os("PENGUDROID_TRACE_INPUT_TIMING").is_some() {
                        let now = input_trace_now_ms();
                        eprintln!(
                            "[gleshim:async] ts={now} frame={} success={} touch_seq={} kind={} touch_to_present_ms={} fence_wait_us={} present_us={}",
                            frame.frame, result.is_ok(), frame.touch_seq, frame.touch_kind,
                            now.saturating_sub(frame.touch_recv_ms),
                            wait_elapsed.as_micros(), present_elapsed.as_micros(),
                        );
                    }
                    if let Err(error) = result {
                        eprintln!("[gleshim:gralloc] async present failed: {error}");
                    }
                    let (lock, ready) = async_outstanding();
                    let mut outstanding = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(count) = outstanding.counts.get_mut(&frame.surface) {
                        *count = count.saturating_sub(1);
                        if *count == 0 { outstanding.counts.remove(&frame.surface); }
                    }
                    let key = (frame.surface, frame.slot);
                    if let Some(count) = outstanding.slots.get_mut(&key) {
                        *count = count.saturating_sub(1);
                        if *count == 0 { outstanding.slots.remove(&key); }
                    }
                    ready.notify_all();
                }
            })
            .expect("spawn async gralloc presenter");
        tx
    })
}

/// Wait before reusing an output buffer. This must run before the Y-flip, not
/// after it: with two outstanding frames the third flip would otherwise
/// overwrite the oldest buffer before the presenter had fenced it off.
pub(super) fn wait_gralloc_async_slot(surface: EGLSurface) {
    // The buffer the coming flip (or, on the ring, the next frame) writes.
    let rec = unsafe { &mut *(surface as *mut SurfaceRec) };
    let current = CURRENT_CONTEXT.with(|c| c.get());
    let info = context_info(current);
    let slot = rec
        .targets
        .iter()
        .find(|target| target.group == info.group)
        .map_or(0, |target| {
            if ring_active(target) {
                ring_slot(target)
            } else {
                target.flip.as_ref().map_or(0, |flip| flip.next)
            }
        });
    let (lock, ready) = async_outstanding();
    let mut outstanding = lock.lock().unwrap_or_else(|e| e.into_inner());
    let _outstanding = wait_for_slot(outstanding, &ready, surface as usize, slot);
}

/// Queue a flipped buffer behind a real host EGL fence. No SurfaceRec pointer
/// crosses to the worker: surface destruction cannot leave it with a raw
/// reference, and all connection access remains serialized by State's mutex.
pub(super) unsafe fn queue_gralloc_async(surface: EGLSurface, host: &Host) -> Result<(), String> {
    let create = host.create_sync.ok_or("eglCreateSync is unavailable")?;
    if host.client_wait_sync.is_none() || host.destroy_sync.is_none() {
        return Err("EGL fence wait/destroy is unavailable".into());
    }
    let rec = &mut *(surface as *mut SurfaceRec);
    let current = host
        .get_current_context
        .map(|f| f() as usize)
        .filter(|c| *c != 0)
        .unwrap_or_else(|| CURRENT_CONTEXT.with(|c| c.get()));
    let info = context_info(current);
    let target = rec
        .targets
        .iter()
        .rev()
        .find(|target| target.group == info.group)
        .ok_or("surface has no gralloc flip target for the current context")?;
    let flip = target
        .flip
        .as_ref()
        .ok_or("surface has no gralloc flip target for the current context")?;
    if flip.buffers.len() < 2 {
        return Err("async double buffering needs two output buffers".into());
    }
    // On the ring the buffer HWUI rendered into is the one presented; the
    // copy path presents the flip buffer the swap just filled.
    let ring = ring_active(target);
    let pending_slot = if ring { ring_slot(target) } else { flip.last };
    let output = if ring {
        ring_output(target, ring_slot(target))
            .ok_or("surface has no ring buffer for the current slot")?
    } else {
        &flip.buffers[flip.last].target
    };
    let fd = libc::dup(output.fd);
    if fd < 0 {
        return Err(format!(
            "cannot duplicate async gralloc fd: {}",
            std::io::Error::last_os_error()
        ));
    }
    let (width, height, stride) = (rec.w, rec.h, output.stride * 4);
    // The async worker must not borrow the target's fds: eglDestroySurface can
    // release the gralloc handle as soon as this frame is queued. Duplicate the
    // complete handle, not only the wl_shm fd used by the other transport.
    let wlegl = match output.wlegl.as_ref() {
        Some(source) => {
            let mut fds = Vec::with_capacity(source.fds.len());
            for &source_fd in &source.fds {
                let duplicate = libc::dup(source_fd);
                if duplicate < 0 {
                    for owned in fds {
                        libc::close(owned);
                    }
                    libc::close(fd);
                    return Err(format!(
                        "cannot duplicate async native handle: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                fds.push(duplicate);
            }
            Some(WleglHandle {
                fds,
                ints: source.ints.clone(),
                alloc_id: source.alloc_id,
            })
        }
        None => None,
    };
    let display = lock_state().display;
    let sync = create(display as EGLDisplay, 0x30F9, std::ptr::null()); // EGL_SYNC_FENCE_KHR
    if sync.is_null() {
        libc::close(fd);
        close_wlegl_fds(&wlegl);
        return Err(format!("async eglCreateSync failed: {}", host_error(host)));
    }
    if let Some(flush) = host.gl_flush {
        flush();
    }
    let mut st = lock_state();
    let surface_id = match ensure_surface_id(&mut st, rec) {
        Ok(id) => id,
        Err(error) => {
            drop(st);
            if let Some(destroy) = host.destroy_sync {
                destroy(display as EGLDisplay, sync);
            }
            libc::close(fd);
            close_wlegl_fds(&wlegl);
            return Err(error);
        }
    };
    drop(st);
    let (frame, touch_seq, touch_kind, touch_recv_ms) = {
        let state = FRAME_TRACE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        (
            state.frame,
            state.touch_seq,
            state.touch_kind,
            state.touch_recv_ms,
        )
    };
    let pending = PendingGrallocFrame {
        sequence: NEXT_PRESENT_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        surface: surface as usize,
        surface_id,
        width,
        height,
        stride,
        fd,
        native_window: rec.presenter_window(),
        presenter_serial: rec.presenter_serial,
        wlegl,
        display,
        sync: sync as usize,
        slot: pending_slot,
        frame,
        touch_seq,
        touch_kind,
        touch_recv_ms,
    };
    let (lock, ready) = async_outstanding();
    let mut outstanding = wait_for_slot(
        lock.lock().unwrap_or_else(|e| e.into_inner()),
        &ready,
        surface as usize,
        pending_slot,
    );
    *outstanding.counts.entry(surface as usize).or_insert(0) += 1;
    *outstanding
        .slots
        .entry((surface as usize, pending_slot))
        .or_insert(0) += 1;
    drop(outstanding);
    if let Err(error) = async_presenter().send(pending) {
        let pending = error.0;
        if let Some(destroy) = host.destroy_sync {
            destroy(pending.display as EGLDisplay, pending.sync as EGLSync);
        }
        libc::close(pending.fd);
        close_wlegl_fds(&pending.wlegl);
        let mut outstanding = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = outstanding.counts.get_mut(&(surface as usize)) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                outstanding.counts.remove(&(surface as usize));
            }
        }
        let key = (surface as usize, pending_slot);
        if let Some(count) = outstanding.slots.get_mut(&key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                outstanding.slots.remove(&key);
            }
        }
        ready.notify_all();
        return Err("async presenter queue is disconnected".into());
    }
    if ring {
        // SAFETY: `rec` is this surface's live record, borrowed mutably above.
        let rec = &mut *(surface as *mut SurfaceRec);
        if let Some(target) = rec
            .targets
            .iter_mut()
            .find(|target| target.group == info.group)
        {
            ring_advance(target);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Ring rendering (`PENGUDROID_GRALLOC_RING=1` on compatible Qt transports)
// ---------------------------------------------------------------------------

/// Render directly into the presented gralloc buffers instead of drawing the
/// frame into one allocation and copying it into a second one.
///
/// The asynchronous presenter already keeps three full-screen allocations per
/// surface: HWUI's render target and two alternating output buffers. The swap
/// copies the former into the latter with a full-frame `glBlitFramebuffer`;
/// `PENGUDROID_PROFILE_GRALLOC` reports that copy as `flip` on the CPU side,
/// but on the GPU it is another complete read and write of the frame (the
/// Dialog-S's Mali-G68 needs about 3.7 ms for 1080x2460, a fifth of a 60 Hz
/// frame budget that the daemon's pass and Lipstick's composite also share).
///
/// With the ring the three buffers take turns: the swap queues the buffer HWUI
/// just rendered behind its fence and makes the next one the surface's default
/// framebuffer. A buffer comes up again two frames later, and
/// `queue_gralloc_async` never leaves more than two frames outstanding, so
/// HWUI never renders into a buffer the daemon or the compositor still read.
/// HWUI is told `EGL_BUFFER_AGE = 0` and redraws every frame completely, so
/// the stale content of the reused buffer never shows.
///
/// It needs the daemon's EGL presenter (`PENGUDROID_GRALLOC_WLEGL=1` without
/// `PENGUDROID_WLEGL_BUFFER=1`) and the asynchronous path: the manual
/// client-buffer transport shows a buffer as is and depends on the flipped
/// copy.
#[derive(Default)]
pub(super) struct Ring {
    /// Slot currently standing in for the surface's default framebuffer:
    /// 0 is the surface's own allocation, 1 and 2 the two flip buffers.
    pub current: usize,
    /// `(context serial, slot, fbo, depth renderbuffer)` of the output slots.
    pub fbos: Vec<(u64, usize, u32, u32)>,
}

/// The surface allocation plus the two flip buffers.
const RING_SLOTS: usize = 3;

pub(super) fn ring_requested() -> bool {
    env_truthy("PENGUDROID_GRALLOC_RING")
}

/// Whether `target` renders straight into its presented buffers.
pub(super) fn ring_active(target: &Target) -> bool {
    ring_requested()
        && wlegl_requested()
        && !wlegl_buffer_requested()
        && async_requested()
        && async_depth_limit() < RING_SLOTS
        && std::env::var_os("PENGUDROID_GRALLOC_SHM").is_some()
        && target.gralloc.is_some()
        && target
            .flip
            .as_ref()
            .is_some_and(|flip| flip.buffers.len() >= 2)
}

/// The presented buffer of `slot`.
pub(super) fn ring_output(target: &Target, slot: usize) -> Option<&GrallocTarget> {
    match slot {
        0 => target.gralloc.as_ref(),
        index => target
            .flip
            .as_ref()?
            .buffers
            .get(index - 1)
            .map(|buffer| &buffer.target),
    }
}

/// The slot whose buffer is the current render target (0 until the first
/// frame was queued).
fn ring_slot(target: &Target) -> usize {
    target.ring.as_ref().map_or(0, |ring| ring.current)
}

/// After the current buffer was queued, make the next slot current.
fn ring_advance(target: &mut Target) {
    let ring = target.ring.get_or_insert_with(Ring::default);
    ring.current = (ring.current + 1) % RING_SLOTS;
}

/// Whether the swap left the surface on a ring slot that has to be rebound
/// as the default framebuffer before HWUI's next frame.
pub(super) unsafe fn ring_in_use(surface: EGLSurface) -> bool {
    let rec = &mut *(surface as *mut SurfaceRec);
    rec.targets
        .iter()
        .any(|target| target.ring.is_some() && ring_active(target))
}

/// The `(texture, fbo)` of the current output slot for context `serial`.
///
/// `None` when the surface's own FBO is the render target (slot 0) or the
/// ring is not in use for this target; the caller then uses its usual FBO.
/// FBOs are context-local, so every context gets its own for each slot,
/// with a private depth/stencil renderbuffer (an attachment belongs to one
/// FBO at a time).
pub(super) unsafe fn ring_resolve(
    target: &mut Target,
    serial: u64,
    width: u32,
    height: u32,
    host: &Host,
) -> Option<(u32, u32)> {
    if !ring_active(target) {
        return None;
    }
    let slot = ring_slot(target);
    if slot == 0 {
        return None;
    }
    let texture = target.flip.as_ref()?.buffers.get(slot - 1)?.texture;
    if let Some(&(_, _, fbo, _)) = target
        .ring
        .as_ref()?
        .fbos
        .iter()
        .find(|(owner, index, _, _)| *owner == serial && *index == slot)
    {
        return Some((texture, fbo));
    }
    let (fbo, depth) = create_output_fbo(host, texture, width, height)?;
    target.ring.as_mut()?.fbos.push((serial, slot, fbo, depth));
    static REPORTED: std::sync::Once = std::sync::Once::new();
    REPORTED.call_once(|| {
        eprintln!(
            "[gleshim:gralloc] rendering straight into the presented buffers (ring of {RING_SLOTS})"
        );
    });
    Some((texture, fbo))
}

/// A framebuffer rendering into `texture`, as `ensure_fbo` builds the surface's
/// own: a DEPTH24_STENCIL8 renderbuffer, falling back to depth-only, or none.
unsafe fn create_output_fbo(
    host: &Host,
    texture: u32,
    width: u32,
    height: u32,
) -> Option<(u32, u32)> {
    const GL_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
    const GL_RENDERBUFFER: u32 = 0x8D41;
    const GL_RENDERBUFFER_BINDING: u32 = 0x8CA7;
    const GL_DEPTH_STENCIL_ATTACHMENT: u32 = 0x821A;
    const GL_DEPTH_ATTACHMENT: u32 = 0x8D00;
    const GL_DEPTH24_STENCIL8: u32 = 0x88F0;
    const GL_DEPTH_COMPONENT16: u32 = 0x81A5;
    let gen = host.gl_gen_framebuffers?;
    let bind = host.gl_bind_framebuffer?;
    let attach = host.gl_framebuffer_texture_2d?;
    let previous = host_get_integer(host, GL_FRAMEBUFFER_BINDING) as u32;
    let mut fbo = 0u32;
    gen(1, &mut fbo);
    if fbo == 0 {
        return None;
    }
    bind(GL_FRAMEBUFFER, fbo);
    attach(
        GL_FRAMEBUFFER,
        GL_COLOR_ATTACHMENT0,
        GL_TEXTURE_2D,
        texture,
        0,
    );
    let complete = |host: &Host| {
        host.gl_check_framebuffer_status.map_or(true, |check| {
            check(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE
        })
    };
    let mut depth = 0u32;
    if let (Some(gen_rb), Some(bind_rb), Some(storage), Some(attach_rb)) = (
        host.gl_gen_renderbuffers,
        host.gl_bind_renderbuffer,
        host.gl_renderbuffer_storage,
        host.gl_framebuffer_renderbuffer,
    ) {
        let previous_rb = host_get_integer(host, GL_RENDERBUFFER_BINDING) as u32;
        gen_rb(1, &mut depth);
        bind_rb(GL_RENDERBUFFER, depth);
        storage(
            GL_RENDERBUFFER,
            GL_DEPTH24_STENCIL8,
            width as c_int,
            height as c_int,
        );
        attach_rb(
            GL_FRAMEBUFFER,
            GL_DEPTH_STENCIL_ATTACHMENT,
            GL_RENDERBUFFER,
            depth,
        );
        if !complete(host) {
            attach_rb(
                GL_FRAMEBUFFER,
                GL_DEPTH_STENCIL_ATTACHMENT,
                GL_RENDERBUFFER,
                0,
            );
            storage(
                GL_RENDERBUFFER,
                GL_DEPTH_COMPONENT16,
                width as c_int,
                height as c_int,
            );
            attach_rb(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, depth);
            if !complete(host) {
                attach_rb(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, 0);
            }
        }
        bind_rb(GL_RENDERBUFFER, previous_rb);
    }
    bind(GL_FRAMEBUFFER, previous);
    Some((fbo, depth))
}

#[derive(Default)]
struct GrallocProfile {
    count: u32,
    since: Option<std::time::Instant>,
    parts: SwapParts,
    swap: std::time::Duration,
}

/// Where RenderThread spends the time between entering `eglSwapBuffers` and
/// leaving it again. Everything except `pace` (its deliberate slot sleep)
/// and `slot` (waiting for a presented buffer) is host work.
#[derive(Default)]
pub(super) struct SwapParts {
    /// Host lookup and tracing before the surface's FBO is rebound.
    pub pre: std::time::Duration,
    /// `glBindFramebuffer`/`glViewport` for this surface.
    pub bind: std::time::Duration,
    /// Opt-in performance and touch overlays.
    pub hud: std::time::Duration,
    /// Target lookup between the overlays and the slot wait.
    pub mid: std::time::Duration,
    /// Waiting for the daemon to release an output buffer.
    pub slot: std::time::Duration,
    /// `glFinish` of diagnostic readback paths.
    pub finish: std::time::Duration,
    /// Output copy into the alternating gralloc buffer.
    pub flip: std::time::Duration,
    /// Fence, flush and queue to the presenter thread.
    pub present: std::time::Duration,
    /// Sleep until the reserved frame slot.
    pub pace: std::time::Duration,
}

impl SwapParts {
    fn sum(&self) -> std::time::Duration {
        self.pre
            + self.bind
            + self.hud
            + self.mid
            + self.slot
            + self.finish
            + self.flip
            + self.present
            + self.pace
    }
}

/// One line per second with the per-frame means of the guest present path.
/// `other` is what remains of `swap` after the named parts.
pub(super) fn profile_gralloc(parts: SwapParts, swap: std::time::Duration) {
    static PROFILE: Mutex<GrallocProfile> = Mutex::new(GrallocProfile::new());
    let mut p = PROFILE.lock().unwrap_or_else(|e| e.into_inner());
    p.count += 1;
    macro_rules! add {
        ($($field:ident),* $(,)?) => {$(
            p.parts.$field += parts.$field;
        )*};
    }
    add!(pre, bind, hud, mid, slot, finish, flip, present, pace);
    p.swap += swap;
    let elapsed = p.since.map(|since| since.elapsed()).unwrap_or_default();
    if p.since.is_none() || elapsed >= std::time::Duration::from_secs(1) {
        let n = p.count.max(1) as f64;
        let fps = if elapsed.is_zero() {
            0.0
        } else {
            p.count as f64 / elapsed.as_secs_f64()
        };
        let ms = |duration: std::time::Duration| duration.as_secs_f64() * 1000.0 / n;
        let named = p.parts.sum();
        eprintln!(
            "[gleshim:gralloc:profile] fps={fps:.1} pre={:.2}ms bind={:.2}ms hud={:.2}ms mid={:.2}ms slot={:.2}ms finish={:.2}ms flip={:.2}ms present={:.2}ms pace={:.2}ms other={:.2}ms swap={:.2}ms",
            ms(p.parts.pre),
            ms(p.parts.bind),
            ms(p.parts.hud),
            ms(p.parts.mid),
            ms(p.parts.slot),
            ms(p.parts.finish),
            ms(p.parts.flip),
            ms(p.parts.present),
            ms(p.parts.pace),
            ms(p.swap.saturating_sub(named)),
            ms(p.swap),
        );
        *p = GrallocProfile {
            since: Some(std::time::Instant::now()),
            ..Default::default()
        };
    }
}

impl GrallocProfile {
    const fn new() -> Self {
        Self {
            count: 0,
            since: None,
            parts: SwapParts {
                pre: std::time::Duration::ZERO,
                bind: std::time::Duration::ZERO,
                hud: std::time::Duration::ZERO,
                mid: std::time::Duration::ZERO,
                slot: std::time::Duration::ZERO,
                finish: std::time::Duration::ZERO,
                flip: std::time::Duration::ZERO,
                present: std::time::Duration::ZERO,
                pace: std::time::Duration::ZERO,
            },
            swap: std::time::Duration::ZERO,
        }
    }
}

#[cfg(target_arch = "aarch64")]
pub(super) mod video_fd_probe;

#[repr(C)]
struct ProbeNativeBase {
    magic: i32,
    version: i32,
    reserved: [*mut c_void; 4],
    inc_ref: *mut c_void,
    dec_ref: *mut c_void,
}

extern "C" fn probe_noop_ref(_: *mut ProbeNativeBase) {}

/// A client-buffer record for any host gralloc handle. The window targets
/// above are BGRA; video and bitmap imports carry their own format and usage.
pub(super) fn host_client_buffer(
    handle: *mut c_void,
    width: u32,
    height: u32,
    stride: u32,
    format: i32,
    usage: u64,
) -> ProbeNativeWindowBuffer {
    ProbeNativeWindowBuffer {
        common: ProbeNativeBase {
            magic: i32::from_be_bytes(*b"_bfr"),
            version: std::mem::size_of::<ProbeNativeWindowBuffer>() as i32,
            reserved: [std::ptr::null_mut(); 4],
            inc_ref: probe_noop_ref as *mut () as *mut c_void,
            dec_ref: probe_noop_ref as *mut () as *mut c_void,
        },
        width: width as i32,
        height: height as i32,
        stride: stride as i32,
        format,
        usage_deprecated: usage as i32,
        layer_count: 1,
        reserved: std::ptr::null_mut(),
        handle,
        usage,
        reserved_proc: [std::ptr::null_mut(); 7],
    }
}

impl ProbeNativeWindowBuffer {
    pub(super) fn set_refs(
        &mut self,
        acquire: unsafe extern "C" fn(*const c_void),
        release: unsafe extern "C" fn(*const c_void),
    ) {
        self.common.inc_ref = acquire as *mut c_void;
        self.common.dec_ref = release as *mut c_void;
    }
}

// A plain client-buffer record, with lifetime managed by its owner.
unsafe impl Send for ProbeNativeWindowBuffer {}

#[repr(C)]
pub(super) struct ProbeNativeWindowBuffer {
    common: ProbeNativeBase,
    width: i32,
    height: i32,
    stride: i32,
    format: i32,
    usage_deprecated: i32,
    layer_count: usize,
    reserved: *mut c_void,
    handle: *const c_void,
    usage: u64,
    reserved_proc: [*mut c_void; 7],
}

type GrallocInitialize = unsafe extern "C" fn(c_int);
type GrallocAllocate =
    unsafe extern "C" fn(u32, u32, c_int, u32, *mut *mut c_void, *mut u32) -> c_int;
type GrallocRelease = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type GrallocLock =
    unsafe extern "C" fn(*mut c_void, i32, i32, i32, i32, i32, *mut *mut c_void) -> i32;
type GrallocUnlock = unsafe extern "C" fn(*mut c_void) -> i32;

pub(super) struct GrallocApi {
    initialized: Once,
    initialize: GrallocInitialize,
    allocate_raw: GrallocAllocate,
    pub(super) release: GrallocRelease,
    pub(super) lock: GrallocLock,
    pub(super) unlock: GrallocUnlock,
}

impl GrallocApi {
    /// Hybris owns a process-wide allocator, not one per surface. Tearing it
    /// down after a temporary surface can break every later bitmap import.
    /// Only individual handles are released; the driver lives with HOST.
    pub(super) unsafe fn allocate(
        &self,
        width: u32,
        height: u32,
        format: c_int,
        usage: u32,
        handle: *mut *mut c_void,
        stride: *mut u32,
    ) -> c_int {
        self.initialized.call_once(|| (self.initialize)(0));
        (self.allocate_raw)(width, height, format, usage, handle, stride)
    }
}

#[test]
fn one_allocator_survives_temporary_targets_and_failed_allocations() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static STARTS: AtomicUsize = AtomicUsize::new(0);
    static LIVE: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn initialize(_: c_int) {
        STARTS.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "C" fn allocate(
        width: u32, _: u32, _: i32, _: u32, handle: *mut *mut c_void, stride: *mut u32,
    ) -> c_int {
        if width == 0 || STARTS.load(Ordering::SeqCst) != 1 {
            return 7;
        }
        LIVE.fetch_add(1, Ordering::SeqCst);
        *handle = Box::into_raw(Box::new(width)).cast();
        *stride = width;
        0
    }
    unsafe extern "C" fn release(handle: *mut c_void, _: c_int) -> c_int {
        drop(Box::from_raw(handle.cast::<u32>()));
        LIVE.fetch_sub(1, Ordering::SeqCst);
        0
    }
    unsafe extern "C" fn lock(
        _: *mut c_void, _: i32, _: i32, _: i32, _: i32, _: i32, _: *mut *mut c_void,
    ) -> i32 {
        -1
    }
    unsafe extern "C" fn unlock(_: *mut c_void) -> i32 {
        -1
    }
    let api = GrallocApi {
        initialized: Once::new(),
        initialize,
        allocate_raw: allocate,
        release,
        lock,
        unlock,
    };
    let request = |width, format, usage| unsafe {
        let mut handle = std::ptr::null_mut();
        let mut stride = 0;
        let rc = api.allocate(width, width, format, usage, &mut handle, &mut stride);
        if rc == 0 {
            assert_eq!(stride, width);
            (api.release)(handle, 1);
        }
        rc
    };
    assert_eq!(request(1, 5, 0x303), 0);
    assert_eq!(LIVE.load(Ordering::SeqCst), 0);
    assert_eq!(request(0, 5, 0x303), 7);
    std::thread::scope(|scope| {
        scope.spawn(|| assert_eq!(request(720, 5, 0x303), 0));
        scope.spawn(|| assert_eq!(request(53, 1, 0x100), 0));
    });
    assert_eq!(STARTS.load(Ordering::SeqCst), 1);
    assert_eq!(LIVE.load(Ordering::SeqCst), 0);
}

/// Check the actually loaded GL stack and the complete native-buffer API.
/// AArch64 alone says nothing about whether this path is available.
pub(super) fn support(host: &Host) -> Result<(), String> {
    static SUPPORT: OnceLock<Result<(), String>> = OnceLock::new();
    SUPPORT
        .get_or_init(|| {
            if !host.gl_isolated || !hybris_host() {
                return Err("active host GL is not Hybris".into());
            }
            if host.create_image_khr.is_none()
                || host.destroy_image_khr.is_none()
                || host.gl_egl_image_target_texture_2d.is_none()
            {
                return Err("Hybris EGL native-buffer image/texture API is incomplete".into());
            }
            // Resolve the same API used by surfaces, bitmaps and video.
            // No allocation is attempted until a real surface requests it.
            unsafe { gralloc_api(host) }.map(|_| ())
        })
        .clone()
}

/// True only when this surface actually received a gralloc allocation. A
/// requested but failed allocation must continue through dma-buf instead.
pub(super) fn has_target(surface: EGLSurface, host: &Host) -> bool {
    if surface.is_null() {
        return false;
    }
    let rec = unsafe { &*(surface as *const SurfaceRec) };
    let current = host
        .get_current_context
        .map(|get| unsafe { get() } as usize)
        .filter(|context| *context != 0)
        .unwrap_or_else(|| CURRENT_CONTEXT.with(|current| current.get()));
    let info = context_info(current);
    rec.targets
        .iter()
        .any(|target| target.group == info.group && target.gralloc.is_some())
}

unsafe fn open_host_gralloc(host: &Host) -> *mut c_void {
    let path: &[u8] = if cfg!(target_arch = "arm") {
        b"/usr/lib/libgralloc.so.1\0"
    } else {
        b"/lib64/libgralloc.so.1\0"
    };
    let name = path.as_ptr() as *const c_char;
    let mut handle = if host.gl_isolated {
        libc::dlmopen(
            host.gl_namespace,
            name,
            libc::RTLD_NOW | libc::RTLD_LOCAL | libc::RTLD_NOLOAD,
        )
    } else {
        libc::dlopen(name, libc::RTLD_NOW | libc::RTLD_GLOBAL | libc::RTLD_NOLOAD)
    };
    if handle.is_null() {
        handle = if host.gl_isolated {
            libc::dlmopen(host.gl_namespace, name, libc::RTLD_NOW | libc::RTLD_LOCAL)
        } else {
            libc::dlopen(name, libc::RTLD_NOW | libc::RTLD_GLOBAL)
        };
    }
    handle
}

/// Portable attribution of the Hybris/HIDL binder TLS state.
///
/// The earlier version recognised `IPCThreadState::self()` in libhidlbase by a
/// byte signature at a fixed offset and read fields at fixed offsets; that
/// silently stopped working on every other droid-stack build (the two
/// MediaTeк devices here both failed the signature). Both libraries export
/// `IPCThreadState::selfOrNull()` and `process()`, so the state is resolved
/// by symbol and only the one field that matters is read through the exported
/// accessor: no offsets, no signatures.
pub(super) unsafe fn log_hybris_ipc_state() {
    if std::env::var_os("PENGUDROID_TRACE_GLESHIM").is_none() {
        return;
    }
    if cfg!(target_arch = "arm") {
        // On the ARM32 MT6762 device this lookup, run from the first host EGL
        // load on RenderThread, never returned (release 73: `nCreateProxy`
        // blocked for minutes with not one frame drawn). The attribution was
        // written for AArch64 binder TLS problems; it is not worth a hang.
        eprintln!("[gleshim] hybris IPC state: skipped on ARM32");
        return;
    }
    let Ok(host) = host() else { return };
    let report = |label: &str, library: &str| {
        let Ok(name) = CString::new(library) else {
            return;
        };
        // The library is already mapped in the isolated Hybris namespace; NOLOAD
        // only hands back its handle, it must not pull anything new in.
        let handle = libc::dlmopen(
            host.gl_namespace,
            name.as_ptr(),
            libc::RTLD_NOW | libc::RTLD_LOCAL | libc::RTLD_NOLOAD,
        );
        if handle.is_null() {
            return;
        }
        type SelfFn = unsafe extern "C" fn() -> *mut c_void;
        type ProcessFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
        let Some(self_fn) = sym_ptr(handle, "_ZN7android8hardware14IPCThreadState10selfOrNullEv")
            .or_else(|| sym_ptr(handle, "_ZN7android14IPCThreadState10selfOrNullEv"))
            .and_then(cast_fn::<SelfFn>)
        else {
            eprintln!("[gleshim] {label}: {library}: IPCThreadState::selfOrNull is not exported");
            return;
        };
        let state = unsafe { self_fn() };
        let process = sym_ptr(handle, "_ZN7android8hardware14IPCThreadState7processEv")
            .or_else(|| sym_ptr(handle, "_ZN7android14IPCThreadState7processEv"))
            .and_then(cast_fn::<ProcessFn>)
            .map(|process| unsafe { process(state) });
        eprintln!(
            "[gleshim] {label}: {library} IPCThreadState={:p} process={}",
            state,
            process.map_or("n/a".to_string(), |p| format!("{p:p}")),
        );
    };
    let libdir = if cfg!(target_arch = "arm") {
        "lib"
    } else {
        "lib64"
    };
    let hidl = format!("/usr/libexec/droid-hybris/system/{libdir}/libhidlbase.so");
    let binder = format!("/usr/libexec/droid-hybris/system/{libdir}/libbinder.so");
    report("hybris-hidl", &hidl);
    report("hybris-binder", &binder);
}

#[repr(C)]
struct BridgeStats {
    key_creates: usize,
    key_deletes: usize,
    getspecific: usize,
    setspecific: usize,
    once: usize,
    last_key: usize,
}

pub(super) fn trace_pthread_bridge(host: &Host, phase: &str) {
    if std::env::var_os("PENGUDROID_HYBRIS_TLS_BRIDGE").is_none() || !host.gl_isolated {
        return;
    }
    let Some(gleshim) = std::env::var_os("PENGUDROID_GLESHIM") else {
        return;
    };
    let path = std::path::PathBuf::from(gleshim)
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("libpengudroid_hybris_pthread.so");
    let Ok(c_path) = CString::new(path.as_os_str().as_encoded_bytes()) else {
        return;
    };
    let handle = unsafe {
        libc::dlmopen(
            host.gl_namespace,
            c_path.as_ptr(),
            libc::RTLD_NOW | libc::RTLD_LOCAL | libc::RTLD_NOLOAD,
        )
    };
    if handle.is_null() {
        eprintln!("[gleshim:bridge] {phase}: bridge is not mapped in the Hybris namespace");
        return;
    }
    type StatsFn = unsafe extern "C" fn(*mut BridgeStats);
    let Some(stats_fn) =
        sym_ptr(handle, "__pengudroid_hybris_pthread_stats").and_then(cast_fn::<StatsFn>)
    else {
        eprintln!("[gleshim:bridge] {phase}: stats symbol is unavailable");
        return;
    };
    let mut stats = BridgeStats {
        key_creates: 0,
        key_deletes: 0,
        getspecific: 0,
        setspecific: 0,
        once: 0,
        last_key: usize::MAX,
    };
    unsafe { stats_fn(&mut stats) };
    eprintln!(
        "[gleshim:bridge] {phase}: create={} delete={} get={} set={} once={} last_key={:#x}",
        stats.key_creates,
        stats.key_deletes,
        stats.getspecific,
        stats.setspecific,
        stats.once,
        stats.last_key,
    );
    type PreloadLoads = unsafe extern "C" fn() -> usize;
    if let Some(loads) = sym_ptr(handle, "__pengudroid_hybris_pthread_preload_loads")
        .and_then(cast_fn::<PreloadLoads>)
    {
        eprintln!("[gleshim:bridge] {phase}: bionic_preloads={}", unsafe {
            loads()
        });
    }
    // Who allocated which key: the attribution that makes a TLS collision
    // between Bionic and Hybris visible without any per-device offsets.
    #[repr(C)]
    struct KeyOwner {
        key: u32,
        _pad: u32,
        library: [u8; 96],
        symbol: [u8; 64],
        caller: usize,
    }
    type OwnersFn = unsafe extern "C" fn(*mut KeyOwner, usize) -> usize;
    if let Some(owners_fn) =
        sym_ptr(handle, "__pengudroid_hybris_pthread_key_owners").and_then(cast_fn::<OwnersFn>)
    {
        let mut owners: [KeyOwner; 16] = std::array::from_fn(|_| KeyOwner {
            key: 0,
            _pad: 0,
            library: [0; 96],
            symbol: [0; 64],
            caller: 0,
        });
        let n = unsafe { owners_fn(owners.as_mut_ptr(), owners.len()) };
        let cstr = |b: &[u8]| {
            let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            String::from_utf8_lossy(&b[..end]).into_owned()
        };
        for owner in &owners[..n.min(owners.len())] {
            eprintln!(
                "[gleshim:bridge]   key={:<3} {}!{} caller={:#x}",
                owner.key,
                cstr(&owner.library),
                cstr(&owner.symbol),
                owner.caller,
            );
        }
    }
}

fn prepare_hybris_tls(host: &Host) {
    if std::env::var_os("PENGUDROID_HYBRIS_TLS_BRIDGE").is_some() {
        // Opt-in experiment: the bridge must prove that it serves HIDL instead
        // of falling back to the verified runtime gTLS rewrite.
        trace_pthread_bridge(host, "before HIDL allocation");
    } else {
        hybris_tls::rekey_gralloc();
    }
}

pub(super) unsafe fn gralloc_api(host: &Host) -> Result<&'static GrallocApi, String> {
    // The host EGL namespace is fixed for the process. TLS setup is still
    // per calling thread, even when the API has already been resolved.
    static API: OnceLock<Result<GrallocApi, String>> = OnceLock::new();
    prepare_hybris_tls(host);
    API.get_or_init(|| load_gralloc_api(host))
        .as_ref()
        .map_err(Clone::clone)
}

unsafe fn load_gralloc_api(host: &Host) -> Result<GrallocApi, String> {
    let handle = open_host_gralloc(host);
    if handle.is_null() {
        return Err("cannot load host libgralloc.so.1".into());
    }
    Ok(GrallocApi {
        initialized: Once::new(),
        initialize: sym_ptr(handle, "hybris_gralloc_initialize")
            .and_then(cast_fn)
            .ok_or("hybris_gralloc_initialize is unavailable")?,
        allocate_raw: sym_ptr(handle, "hybris_gralloc_allocate")
            .and_then(cast_fn)
            .ok_or("hybris_gralloc_allocate is unavailable")?,
        release: sym_ptr(handle, "hybris_gralloc_release")
            .and_then(cast_fn)
            .ok_or("hybris_gralloc_release is unavailable")?,
        lock: sym_ptr(handle, "hybris_gralloc_lock")
            .and_then(cast_fn)
            .ok_or("hybris_gralloc_lock is unavailable")?,
        unlock: sym_ptr(handle, "hybris_gralloc_unlock")
            .and_then(cast_fn)
            .ok_or("hybris_gralloc_unlock is unavailable")?,
    })
}

unsafe fn allocate_gralloc(host: &Host, width: u32, height: u32) -> Result<GrallocTarget, String> {
    let api = gralloc_api(host)?;
    let mut handle = std::ptr::null_mut();
    let mut stride = 0u32;
    log_hybris_ipc_state();
    // HW_RENDER | HW_TEXTURE | SW_READ_OFTEN: request linear CPU-readable data.
    let rc = api.allocate(width, height, 5, 0x303, &mut handle, &mut stride);
    trace_pthread_bridge(host, "after gralloc allocate");
    if rc != 0 || handle.is_null() {
        return Err(format!(
            "hybris_gralloc_allocate failed: rc={rc} handle={handle:p}"
        ));
    }
    let header = handle as *const i32;
    let num_fds = *header.add(1);
    if num_fds < 1 {
        (api.release)(handle, 1);
        return Err("gralloc handle contains no file descriptor".into());
    }
    let mut fd = *header.add(3);
    {
        let first = *header.add(3);
        let target = std::io::Error::last_os_error();
        let kind = std::fs::read_link(format!("/proc/self/fd/{first}")).unwrap_or_default();
        eprintln!("[gleshim:gralloc] allocated handle={handle:p} {width}x{height} fd={first} link={kind:?}");
    }
    if std::env::var_os("PENGUDROID_GRALLOC_SHM").is_some() {
        let length = stride as usize * height as usize * 4;
        let mut selected = None;
        let mut mmapable = Vec::new();
        for index in 0..num_fds {
            let candidate = *header.add(3 + index as usize);
            if candidate < 0 {
                continue;
            }
            let mapping = libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ,
                libc::MAP_SHARED,
                candidate,
                0,
            );
            let ok = mapping != libc::MAP_FAILED;
            if ok {
                libc::munmap(mapping, length);
                mmapable.push(index);
                if selected.is_none() {
                    selected = Some(index);
                }
            }
            eprintln!("[gleshim:gralloc] fd index={index} fd={candidate} mmap={ok}");
        }
        if let Some(requested) = std::env::var("PENGUDROID_GRALLOC_FD_INDEX")
            .ok()
            .and_then(|value| value.parse::<i32>().ok())
        {
            if mmapable.contains(&requested) {
                selected = Some(requested);
            } else {
                selected = None;
            }
        }
        let Some(index) = selected else {
            (api.release)(handle, 1);
            return Err("no gralloc fd is mmap-able for wl_shm".into());
        };
        fd = *header.add(3 + index as usize);
        eprintln!("[gleshim:gralloc] selected mmap-able fd index {index} for wl_shm");
    }
    if fd < 0 {
        (api.release)(handle, 1);
        return Err("gralloc handle has an invalid file descriptor".into());
    }
    Ok(GrallocTarget {
        handle,
        fd,
        stride,
        wlegl: wlegl_handle(handle),
    })
}

fn native_window_buffer(
    target: &GrallocTarget,
    width: u32,
    height: u32,
) -> ProbeNativeWindowBuffer {
    ProbeNativeWindowBuffer {
        common: ProbeNativeBase {
            magic: i32::from_be_bytes(*b"_bfr"),
            version: std::mem::size_of::<ProbeNativeWindowBuffer>() as i32,
            reserved: [std::ptr::null_mut(); 4],
            inc_ref: probe_noop_ref as *mut () as *mut c_void,
            dec_ref: probe_noop_ref as *mut () as *mut c_void,
        },
        width: width as i32,
        height: height as i32,
        stride: target.stride as i32,
        format: 5, // HAL_PIXEL_FORMAT_BGRA_8888
        usage_deprecated: 0x303,
        layer_count: 1,
        reserved: std::ptr::null_mut(),
        handle: target.handle as *const c_void,
        usage: 0x303,
        reserved_proc: [std::ptr::null_mut(); 7],
    }
}

/// Wrap a gralloc allocation as the texture used by the surface FBO.
pub(super) unsafe fn attach_gralloc_texture(
    host: &Host,
    texture: u32,
    width: u32,
    height: u32,
) -> Result<GrallocTarget, String> {
    let started = std::time::Instant::now();
    let target = allocate_gralloc(host, width, height)?;
    // Mali's EGL_NATIVE_BUFFER_ANDROID import stores the client-buffer
    // pointer in the color buffer's winsys private data and calls
    // `common.dec_ref` (offset 48) when the imported texture is finally
    // released — later, through eglDestroySurface's glDeleteTextures and
    // possibly the deferred-delete path, long after this frame returned.
    // A stack temporary therefore becomes a use-after-return: on the
    // MT6771/Hybris phone the stale dec_ref slot deterministically held a
    // host dynamic-loader pointer and the indirect call crashed RenderThread
    // inside ld-linux's `_dl_lookup_symbol_x` (guest exit 139, evidence:
    // target/aurora/psb108-feature-20261206-234746.log). Keep the descriptor
    // heap-allocated for the process lifetime instead; the ~144 bytes per
    // gralloc import are negligible next to the pooled full-screen buffers.
    let native = Box::leak(Box::new(native_window_buffer(&target, width, height)));
    let image_target = host
        .gl_egl_image_target_texture_2d
        .ok_or("glEGLImageTargetTexture2DOES is unavailable")?;
    let image = (host
        .create_image_khr
        .ok_or("eglCreateImageKHR unavailable")?)(
        lock_state().display as EGLDisplay,
        std::ptr::null_mut(),
        0x3140, // EGL_NATIVE_BUFFER_ANDROID
        native as *mut ProbeNativeWindowBuffer as EGLClientBuffer,
        std::ptr::null(),
    );
    if image.is_null() {
        return Err(format!(
            "gralloc EGLImage creation failed: {}",
            host_error(host)
        ));
    }
    image_target(GL_TEXTURE_2D, image);
    let error = host.gl_get_error.map(|get| get()).unwrap_or(0);
    if let Some(destroy) = host.destroy_image_khr {
        destroy(lock_state().display as EGLDisplay, image);
    }
    if error != 0 {
        return Err(format!(
            "glEGLImageTargetTexture2DOES failed: GL error {error:#x}"
        ));
    }
    if std::env::var_os("PENGUDROID_PROFILE_GRALLOC").is_some() {
        eprintln!(
            "[gleshim:gralloc:setup] allocation+EGLImage+texture={:.2}ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
    Ok(target)
}

/// Allocate a native output buffer and its FBO for the GPU Y-flip blit.
pub(super) unsafe fn create_gralloc_flip_buffer(
    host: &Host,
    width: u32,
    height: u32,
) -> Result<GrallocFlipBuffer, String> {
    let started = std::time::Instant::now();
    let gen_texture = host.gl_gen_textures.ok_or("glGenTextures unavailable")?;
    let bind_texture = host.gl_bind_texture.ok_or("glBindTexture unavailable")?;
    let target_image = host
        .gl_egl_image_target_texture_2d
        .ok_or("EGL image texture unavailable")?;
    let _ = target_image;
    let mut texture = 0u32;
    gen_texture(1, &mut texture);
    if texture == 0 {
        return Err("flip glGenTextures returned 0".into());
    }
    bind_texture(GL_TEXTURE_2D, texture);
    let target = attach_gralloc_texture(host, texture, width, height)?;
    if let Some(set) = host.gl_tex_parameter_i {
        set(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
        set(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
    }
    let gen_fbo = host
        .gl_gen_framebuffers
        .ok_or("glGenFramebuffers unavailable")?;
    let bind_fbo = host
        .gl_bind_framebuffer
        .ok_or("glBindFramebuffer unavailable")?;
    let attach = host
        .gl_framebuffer_texture_2d
        .ok_or("glFramebufferTexture2D unavailable")?;
    let mut fbo = 0u32;
    gen_fbo(1, &mut fbo);
    if fbo == 0 {
        return Err("flip glGenFramebuffers returned 0".into());
    }
    bind_fbo(GL_FRAMEBUFFER, fbo);
    attach(
        GL_FRAMEBUFFER,
        GL_COLOR_ATTACHMENT0,
        GL_TEXTURE_2D,
        texture,
        0,
    );
    if let Some(check) = host.gl_check_framebuffer_status {
        if check(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE {
            return Err("flip framebuffer is incomplete".into());
        }
    }
    if std::env::var_os("PENGUDROID_PROFILE_GRALLOC").is_some() {
        eprintln!(
            "[gleshim:gralloc:setup] flip buffer+FBO={:.2}ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
    let current = host
        .get_current_context
        .map(|f| f() as usize)
        .filter(|context| *context != 0)
        .unwrap_or_else(|| CURRENT_CONTEXT.with(|context| context.get()));
    Ok(GrallocFlipBuffer {
        target,
        fbo,
        texture,
        owner: context_info(current).serial,
    })
}

pub(super) unsafe fn create_gralloc_flip(
    host: &Host,
    width: u32,
    height: u32,
) -> Result<GrallocFlip, String> {
    Ok(GrallocFlip {
        buffers: vec![create_gralloc_flip_buffer(host, width, height)?],
        next: 0,
        last: 0,
    })
}

/// Opt-in host gralloc probe. It does not replace the normal present path:
/// after logging allocation/EGLImage support, eglSwapBuffers continues through
/// the selected dma-buf or SHM fallback.
pub(super) fn probe_gralloc_once() {
    if std::env::var_os("PENGUDROID_PROBE_GRALLOC").is_none() {
        return;
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Err(error) = unsafe { probe_gralloc() } {
            eprintln!("[gleshim:gralloc] {error}");
        }
    });
}

unsafe fn probe_gralloc() -> Result<(), String> {
    let host = host()?;
    support(host)?;
    let api = gralloc_api(host)?;
    let mut handle = std::ptr::null_mut();
    let mut stride = 0u32;
    // HW_RENDER | HW_TEXTURE | SW_READ_OFTEN.
    let rc = api.allocate(64, 64, 5, 0x303, &mut handle, &mut stride);
    if rc != 0 || handle.is_null() {
        return Err(format!(
            "hybris_gralloc_allocate failed: rc={rc} handle={handle:p}"
        ));
    }
    eprintln!(
        "[gleshim:gralloc] allocated 64x64 stride={} handle={:p}",
        stride, handle,
    );
    let header = handle as *const i32;
    let num_fds = *header.add(1);
    let first_fd = if num_fds > 0 { *header.add(3) } else { -1 };
    eprintln!(
        "[gleshim:gralloc] native handle fds={} first_fd={}",
        num_fds, first_fd,
    );
    let mut native = ProbeNativeWindowBuffer {
        common: ProbeNativeBase {
            magic: i32::from_be_bytes(*b"_bfr"),
            version: std::mem::size_of::<ProbeNativeWindowBuffer>() as i32,
            reserved: [std::ptr::null_mut(); 4],
            inc_ref: probe_noop_ref as *mut () as *mut c_void,
            dec_ref: probe_noop_ref as *mut () as *mut c_void,
        },
        width: 64,
        height: 64,
        stride: stride as i32,
        format: 5,
        usage_deprecated: 0x303,
        layer_count: 1,
        reserved: std::ptr::null_mut(),
        handle: handle as *const c_void,
        usage: 0x303,
        reserved_proc: [std::ptr::null_mut(); 7],
    };
    let create_image = host
        .create_image_khr
        .ok_or("eglCreateImageKHR unavailable")?;
    let image = create_image(
        lock_state().display as EGLDisplay,
        std::ptr::null_mut(),
        0x3140, // EGL_NATIVE_BUFFER_ANDROID
        &mut native as *mut ProbeNativeWindowBuffer as EGLClientBuffer,
        std::ptr::null(),
    );
    if image.is_null() {
        eprintln!(
            "[gleshim:gralloc] EGL_NATIVE_BUFFER_ANDROID image failed: {}",
            host_error(host),
        );
    } else {
        eprintln!("[gleshim:gralloc] EGL_NATIVE_BUFFER_ANDROID image created successfully");
        if let Some(destroy) = host.destroy_image_khr {
            destroy(lock_state().display as EGLDisplay, image);
        }
    }
    (api.release)(handle, 1);
    Ok(())
}

/// Cap the guest's swap rate.
pub(super) fn pace_gralloc_swap(surface: EGLSurface) {
    let id = unsafe { (*(surface as *const SurfaceRec)).surface_id };
    let key = if id == 0 {
        surface as usize
    } else {
        usize::MAX - id as usize
    };
    pace_swap(key);
}
