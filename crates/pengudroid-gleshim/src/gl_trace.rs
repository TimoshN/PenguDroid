//! Opt-in observation of guest GL calls, not shim/driver-internal GL calls.
//! Extra entry points wrap successful guest eglGetProcAddress lookups. The
//! opt-in resolve census also covers the AArch64 direct GLES export table.
//! Counters are render-thread-local; output and pixel sampling are bounded.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;

use super::{EGLSurface, Host, SurfaceRec, CURRENT_CONTEXT, CURRENT_SURFACE};

mod draw_pass;
mod mhy_bloom;

pub(super) unsafe fn trace_title_clear(mask: u32) {
    draw_pass::clear_call("glClear", mask, -1, std::ptr::null());
}

pub(super) unsafe fn mark_clear(host: &Host, mask: u32) -> Option<[f32; 4]> {
    resolve::mark_clear(host, mask)
}

pub(super) fn invalidate_bloom_programs() {
    mhy_bloom::invalidate();
}

pub(super) unsafe fn pass_swap(surface: EGLSurface, host: &Host) {
    draw_pass::at_swap(surface, host);
}

pub(super) unsafe fn title_before_bind(host: &Host, target: u32) {
    draw_pass::title_before_bind(host, target);
}

pub(super) unsafe fn title_finish_swap(surface: EGLSurface, host: &Host) {
    draw_pass::title_finish_swap(surface, host);
}

fn window_requested() -> bool {
    with_trace(|t| t.draw_binding == Some(0)).unwrap_or(false)
}

static LINES: AtomicUsize = AtomicUsize::new(0);
const MAX_LINES: usize = 512;
const DRAW: u32 = 0x8ca9;
const READ: u32 = 0x8ca8;
const BOTH: u32 = 0x8d40;

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    // eglGetProcAddress's float arguments would need a separate ARM32 PCS bridge.
    *ENABLED.get_or_init(|| {
        !cfg!(target_arch = "arm") && super::env_truthy("PENGUDROID_TRACE_GL_CALLS")
    })
}

#[derive(Default)]
struct Calls {
    bind: [u32; 2], // requested zero / named
    draw: [u32; 3], // requested zero / named / unknown
    clear: [u32; 3],
    white_clear: [u32; 3],
    blit: [u32; 3],
    blit_rects: Option<[i32; 8]>,
    invalidate: u32,
    attachment: u32,
    query_binding: Option<(u32, i32)>,
    status: Option<(u32, u32)>,
    bad_status: Option<(u32, u32)>,
    error: u32,
    errors: u32,
}

#[derive(Default)]
struct ThreadTrace {
    key: (usize, usize), // surface, context
    draw_binding: Option<u32>,
    read_binding: Option<u32>,
    white: bool,
    color: Option<[f32; 4]>,
    calls: Calls,
    swaps: u64,
    last: u64,
}

impl ThreadTrace {
    fn bucket(&self) -> usize {
        match self.draw_binding {
            Some(0) => 0,
            Some(_) => 1,
            None => 2,
        }
    }

    fn bind(&mut self, target: u32, name: u32) {
        if target == BOTH || target == DRAW {
            self.draw_binding = Some(name);
        }
        if target == BOTH || target == READ {
            self.read_binding = Some(name);
        }
        self.calls.bind[usize::from(name != 0)] += 1;
    }
}

thread_local! {
    static TRACE: RefCell<ThreadTrace> = RefCell::new(ThreadTrace::default());
}

fn with_trace<R>(f: impl FnOnce(&mut ThreadTrace) -> R) -> Option<R> {
    if !enabled() || LINES.load(Relaxed) >= MAX_LINES {
        return None;
    }
    let key = (
        CURRENT_SURFACE.with(|s| s.get()),
        CURRENT_CONTEXT.with(|c| c.get()),
    );
    if key.0 == 0 || key.1 == 0 {
        return None;
    }
    TRACE.with(|trace| {
        // A driver callback must not re-enter an outstanding observation.
        let mut trace = trace.try_borrow_mut().ok()?;
        if trace.key != key {
            *trace = ThreadTrace {
                key,
                ..Default::default()
            };
        }
        Some(f(&mut trace))
    })
}

pub(super) fn bind(target: u32, name: u32) {
    with_trace(|t| t.bind(target, name));
}

pub(super) fn clear_color(color: [f32; 4]) {
    with_trace(|t| {
        t.color = Some(color);
        t.white = color[..3].iter().all(|c| *c >= 0.97);
    });
}

pub(super) fn clear(mask: u32) {
    if mask & 0x4000 != 0 {
        with_trace(|t| {
            let i = t.bucket();
            t.calls.clear[i] += 1;
            t.calls.white_clear[i] += u32::from(t.white);
        });
    }
}

pub(super) fn error(error: u32) {
    if error != 0 {
        with_trace(|t| {
            t.calls.error = error;
            t.calls.errors += 1;
        });
    }
}

fn draw() {
    with_trace(|t| t.calls.draw[t.bucket()] += 1);
}

fn blit(mask: u32, rects: [i32; 8]) {
    if mask & 0x4000 != 0 {
        with_trace(|t| {
            t.calls.blit[t.bucket()] += 1;
            t.calls.blit_rects = Some(rects);
        });
    }
}

fn status(target: u32, result: u32) {
    with_trace(|t| {
        t.calls.status = Some((target, result));
        if result != 0x8cd5 {
            t.calls.bad_status = t.calls.status;
        }
    });
}

pub(super) struct SwapSample {
    t: u64,
    swaps: u64,
    calls: Calls,
    requested: [Option<u32>; 2],
    color: Option<[f32; 4]>,
    actual: [i32; 2],
    viewport: [i32; 4],
    context: u64,
}

/// Snapshot the bindings before presentation binds the window FBO.
pub(super) unsafe fn before_swap(surface: EGLSurface, host: &Host) -> Option<SwapSample> {
    if !enabled() || CURRENT_SURFACE.with(|s| s.get()) != surface as usize {
        return None;
    }
    let rec = &*(surface as *const SurfaceRec);
    if rec.w < 600 || rec.h < 400 || rec.surface_view.is_none() {
        return None;
    }
    with_trace(|trace| {
        trace.swaps += 1;
        let t = super::input_trace_now_ms();
        if trace.swaps > 4 && t.saturating_sub(trace.last) < 750 {
            return None;
        }
        let context = (host.get_current_context?)() as usize;
        let version = (host.gl_get_string?)(0x1f02); // GL_VERSION
        if version.is_null()
            || !std::ffi::CStr::from_ptr(version.cast())
                .to_bytes()
                .starts_with(b"OpenGL ES 3.")
        {
            return None;
        }
        let get = host.gl_get_integerv?;
        let mut viewport = [0; 4];
        let mut actual = [0; 2];
        get(0x0ba2, viewport.as_mut_ptr());
        get(0x8ca6, &mut actual[0]);
        get(0x8caa, &mut actual[1]);
        trace.last = t;
        Some(SwapSample {
            t,
            swaps: trace.swaps,
            calls: std::mem::take(&mut trace.calls),
            requested: [trace.draw_binding, trace.read_binding],
            color: trace.color,
            actual,
            viewport,
            context: super::context_info(context).serial,
        })
    })
    .flatten()
}

impl SwapSample {
    /// A sparse 4×4 sample, emitted only as a count. Never change GL state,
    /// read into a bound PBO, or consume the app's queued glGetError result.
    unsafe fn white_center(host: &Host, w: u32, h: u32) -> Option<usize> {
        let get = host.gl_get_integerv?;
        for (pname, wanted) in [
            (0x88ed, 0), // GL_PIXEL_PACK_BUFFER_BINDING
            (0x0d02, 0),
            (0x0d03, 0),
            (0x0d04, 0),
            (0x0c02, 0x8ce0),
        ] {
            let mut value = -1;
            get(pname, &mut value);
            if value != wanted {
                return None;
            }
        }
        let mut pixels = [0u8; 64];
        (host.gl_read_pixels?)(
            w as i32 / 2 - 2,
            h as i32 / 2 - 2,
            4,
            4,
            0x1908,
            0x1401,
            pixels.as_mut_ptr().cast(),
        );
        Some(
            pixels
                .chunks_exact(4)
                .filter(|p| p[..3].iter().all(|&c| c >= 248) && p[3] >= 248)
                .count(),
        )
    }

    pub(super) unsafe fn log(self, surface: EGLSurface, host: &Host) {
        if LINES.fetch_add(1, Relaxed) >= MAX_LINES {
            return;
        }
        let rec = &*(surface as *const SurfaceRec);
        let control = rec.surface_view.map_or(0, |view| view.control);
        let mut fbo = -1;
        if let Some(get) = host.gl_get_integerv {
            get(0x8ca6, &mut fbo);
        }
        let c = self.calls;
        eprintln!(
            "[gl-calls] ms={} surface={} control={} egl={} ctx={} swap={} size={}x{} center_white={:?}/16 present_fbo={} actual={:?} requested={:?} viewport={:?} bind={:?} draw={:?} clear={:?} white_clear={:?} color={:?} blit={:?} last_blit={:?} invalidate={} attach={} query={:x?} status={:x?} bad_status={:x?} errors={}:{:#x}",
            self.t, rec.surface_id, control, rec.presenter_serial, self.context, self.swaps,
            rec.w, rec.h, Self::white_center(host, rec.w, rec.h), fbo, self.actual,
            self.requested, self.viewport, c.bind, c.draw, c.clear, c.white_clear, self.color,
            c.blit, c.blit_rects, c.invalidate, c.attachment, c.query_binding, c.status,
            c.bad_status, c.errors, c.error,
        );
    }
}

// Store a successful driver resolution before returning a wrapper. Don't
// change extension availability, call signatures, or direct symbol exports.
macro_rules! hook {
    ($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty, $observe:block) => {
        hook!($name($($arg: $ty),*) -> $ret, (), { |result, ()| ($observe)(result) });
    };
    ($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty, $before:expr, $observe:block) => {
        mod $name {
            use super::*;
            pub(super) static REAL: AtomicUsize = AtomicUsize::new(0);
            pub(super) unsafe extern "C" fn call($($arg: $ty),*) -> $ret {
                let real: unsafe extern "C" fn($($ty),*) -> $ret =
                    std::mem::transmute(REAL.load(Relaxed));
                let before = $before;
                let result = real($($arg),*);
                ($observe)(result, before)
            }
        }
    };
}
macro_rules! draw_hook {
    ($name:ident($mode:ident: u32, $($arg:ident: $ty:ty),*)) => {
        hook!($name($mode: u32, $($arg: $ty),*) -> (), draw_pass::observe_draw(), {
            |(), probe: draw_pass::Observation| {
                draw();
                probe.after(stringify!($name), $mode);
            }
        });
    };
}
draw_hook!(glDrawArrays(mode: u32, first: i32, count: i32));
draw_hook!(glDrawArraysInstanced(mode: u32, first: i32, count: i32, instances: i32));
draw_hook!(glDrawArraysIndirect(mode: u32, indirect: *const c_void));
draw_hook!(glDrawElements(mode: u32, count: i32, ty: u32, indices: *const c_void));
draw_hook!(glDrawElementsInstanced(mode: u32, count: i32, ty: u32, indices: *const c_void, instances: i32));
draw_hook!(glDrawElementsIndirect(mode: u32, ty: u32, indirect: *const c_void));
macro_rules! base_vertex {
    ($($name:ident),*) => { $(
        draw_hook!($name(mode: u32, count: i32, ty: u32, indices: *const c_void, base: i32));
    )* };
}
base_vertex!(
    glDrawElementsBaseVertex,
    glDrawElementsBaseVertexEXT,
    glDrawElementsBaseVertexOES
);
macro_rules! instanced_base_vertex {
    ($($name:ident),*) => { $(
        draw_hook!($name(mode: u32, count: i32, ty: u32, indices: *const c_void, instances: i32, base: i32));
    )* };
}
instanced_base_vertex!(
    glDrawElementsInstancedBaseVertex,
    glDrawElementsInstancedBaseVertexEXT,
    glDrawElementsInstancedBaseVertexOES
);
macro_rules! blit_hook {
    ($($name:ident),*) => { $(
        hook!($name(x0: i32, y0: i32, x1: i32, y1: i32, a0: i32, b0: i32, a1: i32, b1: i32, mask: u32, filter: u32) -> (), {
            |()| blit(mask, [x0, y0, x1, y1, a0, b0, a1, b1])
        });
    )* };
}
blit_hook!(glBlitFramebuffer, glBlitFramebufferNV);
hook!(glClearBufferfv(buffer: u32, index: i32, value: *const f32) -> (), {
    |()| if buffer == 0x1800 { // GL_COLOR
        with_trace(|t| t.calls.clear[t.bucket()] += 1);
        draw_pass::clear_call("glClearBufferfv", buffer, index, value);
    }
});
hook!(glCheckFramebufferStatus(target: u32) -> u32, { |result| { status(target, result); result } });
hook!(glFramebufferTexture2D(target: u32, attachment: u32, textarget: u32, texture: u32, level: i32) -> (), {
    |()| { with_trace(|t| t.calls.attachment += 1); }
});
macro_rules! invalidate_hook {
    ($($name:ident),*) => { $(
        hook!($name(target: u32, count: i32, attachments: *const u32) -> (), {
            |()| { with_trace(|t| t.calls.invalidate += 1); }
        });
    )* };
}
invalidate_hook!(glInvalidateFramebuffer, glDiscardFramebufferEXT);
hook!(glGetIntegerv(pname: u32, value: *mut i32) -> (), {
    |()| if matches!(pname, 0x8ca6 | 0x8caa) && !value.is_null() {
        with_trace(|t| t.calls.query_binding = Some((pname, *value)));
    }
});

use draw_pass::resolve;
hook!(glCompileShader(shader: u32) -> (), { |()| { resolve::built(shader,"compile"); } });
hook!(glUseProgram(program: u32) -> (), { |()| resolve::event("use",&[program]) });
hook!(glDispatchCompute(x: u32,y: u32,z: u32) -> (), { |()| resolve::event("dispatch",&[x,y,z]) });
hook!(glDispatchComputeIndirect(offset: isize) -> (), { |()| resolve::event("dispatch_indirect",&[offset as u32]) });
hook!(glMemoryBarrier(mask: u32) -> (), { |()| resolve::event("barrier",&[mask]) });
hook!(glBindImageTexture(unit:u32,texture:u32,level:i32,layered:u8,layer:i32,access:u32,format:u32) -> (), { |()| resolve::event("image",&[unit,texture,level as u32,access,format]) });
hook!(glBindBufferBase(target:u32,index:u32,buffer:u32) -> (), { |()| if target==0x90d2 {resolve::event("ssbo",&[index,buffer])} });
hook!(glBindBufferRange(target:u32,index:u32,buffer:u32,offset:isize,size:isize) -> (), { |()| if target==0x90d2 {resolve::event("range",&[index,buffer,offset as u32,size as u32])} });
hook!(glBindProgramPipeline(pipeline:u32) -> (), { |()| resolve::event("pipeline",&[pipeline]) });
hook!(glDrawBuffers(count:i32,buffers:*const u32) -> (), { |()| resolve::event("outputs",&[count as u32]) });
draw_hook!(glDrawRangeElements(mode:u32,start:u32,end:u32,count:i32,ty:u32,indices:*const c_void));
draw_hook!(glDrawRangeElementsBaseVertex(mode:u32,start:u32,end:u32,count:i32,ty:u32,indices:*const c_void,base:i32));
draw_hook!(glMultiDrawElementsEXT(mode:u32,counts:*const i32,ty:u32,indices:*const *const c_void,draws:i32));
draw_hook!(glMultiDrawArraysEXT(mode:u32,first:*const i32,counts:*const i32,draws:i32));
hook!(glLinkProgram(program: u32) -> (), { |()| { mhy_bloom::invalidate(); resolve::built(program,"link"); } });
hook!(glDeleteProgram(program: u32) -> (), { |()| mhy_bloom::invalidate() });
hook!(glProgramBinary(program: u32, format: u32, data: *const c_void, length: i32) -> (), { |()| { mhy_bloom::invalidate(); resolve::built(program,"binary"); } });
hook!(glProgramBinaryOES(program: u32, format: u32, data: *const c_void, length: i32) -> (), { |()| { mhy_bloom::invalidate(); resolve::built(program,"binary"); } });

#[cfg(target_arch = "aarch64")]
pub(super) fn trace_direct_calls() -> bool {
    enabled() && resolve::enabled()
}

pub(super) fn wrap(name: &[u8], real: *mut c_void) -> *mut c_void {
    let trace = enabled();
    let bloom = mhy_bloom::enabled();
    if real.is_null() || !(trace || bloom) {
        return real;
    }
    macro_rules! choose {
        ($($name:ident),+ $(,)?) => {
            match name {
                $(n if n == stringify!($name).as_bytes() => {
                    $name::REAL.store(real as usize, Relaxed);
                    $name::call as *mut c_void
                })+
                _ => real,
            }
        };
    }
    let draw = choose!(
        glDrawArrays,
        glDrawArraysInstanced,
        glDrawArraysIndirect,
        glDrawElements,
        glDrawElementsInstanced,
        glDrawElementsIndirect,
        glDrawElementsBaseVertex,
        glDrawElementsBaseVertexEXT,
        glDrawElementsBaseVertexOES,
        glDrawElementsInstancedBaseVertex,
        glDrawElementsInstancedBaseVertexEXT,
        glDrawElementsInstancedBaseVertexOES,
    );
    if draw != real {
        return draw;
    }
    if trace && resolve::enabled() {
        let command = choose!(
            glUseProgram,
            glDispatchCompute,
            glDispatchComputeIndirect,
            glMemoryBarrier,
            glBindImageTexture,
            glBindBufferBase,
            glBindBufferRange,
            glBindProgramPipeline,
            glDrawBuffers,
            glCompileShader,
            glDrawRangeElements,
            glDrawRangeElementsBaseVertex,
            glMultiDrawElementsEXT,
            glMultiDrawArraysEXT
        );
        if command != real {
            return command;
        }
    }
    if bloom || (trace && resolve::enabled()) {
        let program = choose!(
            glLinkProgram,
            glDeleteProgram,
            glProgramBinary,
            glProgramBinaryOES
        );
        if program != real {
            return program;
        }
    }
    if !trace {
        return real;
    }
    choose!(
        glBlitFramebuffer,
        glBlitFramebufferNV,
        glClearBufferfv,
        glCheckFramebufferStatus,
        glFramebufferTexture2D,
        glInvalidateFramebuffer,
        glDiscardFramebufferEXT,
        glGetIntegerv,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_gles_dispatch_counts_default_clears_and_draws() {
        if !enabled() {
            eprintln!("skip: set PENGUDROID_TRACE_GL_CALLS=1 for the host GLES test");
            return;
        }
        use crate::*;
        unsafe {
            let host = host().unwrap();
            let null = std::ptr::null_mut();
            let dpy = eglGetDisplay(null);
            let (mut major, mut minor) = (0, 0);
            assert_eq!(eglInitialize(dpy, &mut major, &mut minor), EGL_TRUE);
            eglBindAPI(0x30a0);
            let attrs = [0x3033, 0x0001, 0x3040, 0x0040, 0x3021, 8, 0x3038];
            let (mut config, mut count) = (null, 0);
            assert_eq!(
                eglChooseConfig(dpy, attrs.as_ptr(), &mut config, 1, &mut count),
                EGL_TRUE
            );
            assert!(count > 0);
            let ctx = eglCreateContext(dpy, config, null, [0x3098, 3, 0x3038].as_ptr());
            let surface =
                eglCreatePbufferSurface(dpy, config, [0x3057, 640, 0x3056, 480, 0x3038].as_ptr());
            assert!(!ctx.is_null() && !surface.is_null());
            assert_eq!(eglMakeCurrent(dpy, surface, surface, ctx), EGL_TRUE);
            let rec = &mut *surface.cast::<SurfaceRec>();
            rec.surface_view = Some(SurfaceView {
                parent: 0,
                control: 1,
                layout: Default::default(),
            });
            glBindFramebuffer(BOTH, 0);
            let color: unsafe extern "C" fn(f32, f32, f32, f32) =
                std::mem::transmute(eglGetProcAddress(c"glClearColor".as_ptr()));
            color(1., 1., 1., 1.);
            glClear(0x4000);
            let draw = eglGetProcAddress(c"glDrawArrays".as_ptr());
            assert_eq!(draw, glDrawArrays::call as *mut c_void);
            let draw: unsafe extern "C" fn(u32, i32, i32) = std::mem::transmute(draw);
            draw(4, 0, 0);
            let sample = before_swap(surface, host).expect("ES3 surface-view sample");
            assert_eq!(sample.calls.white_clear, [1, 0, 0]);
            assert_eq!(sample.calls.draw, [1, 0, 0]);
            bind_surface_fbo(surface, host).unwrap();
            let pack_state = [0x88ed, 0x0d02, 0x0d03, 0x0d04, 0x0c02].map(|pname| {
                let mut value = -1;
                host.gl_get_integerv.unwrap()(pname, &mut value);
                value
            });
            assert!(host.gl_read_pixels.is_some());
            assert_eq!(
                SwapSample::white_center(host, 640, 480),
                Some(16),
                "pack state {pack_state:x?}"
            );
            let gen = eglGetProcAddress(c"glGenBuffers".as_ptr());
            assert!(!gen.is_null());
            let gen: unsafe extern "C" fn(i32, *mut u32) = std::mem::transmute(gen);
            let mut pbo = 0;
            gen(1, &mut pbo);
            assert_ne!(pbo, 0);
            host.gl_bind_buffer.unwrap()(0x88eb, pbo);
            assert_eq!(SwapSample::white_center(host, 640, 480), None);
            assert_eq!(host_get_integer(host, 0x88ed) as u32, pbo);
            eglMakeCurrent(dpy, null, null, null);
            eglDestroySurface(dpy, surface);
            eglDestroyContext(dpy, ctx);
        }
    }

    #[test]
    fn separate_read_binding_does_not_change_draw_bucket() {
        let mut t = ThreadTrace::default();
        assert_eq!(t.bucket(), 2);
        t.bind(BOTH, 0);
        assert_eq!(t.bucket(), 0);
        t.bind(READ, 17);
        assert_eq!(t.bucket(), 0);
        t.bind(DRAW, 22);
        assert_eq!(t.bucket(), 1);
        assert_eq!(t.read_binding, Some(17));
        assert_eq!(t.calls.bind, [1, 2]);
    }
}
