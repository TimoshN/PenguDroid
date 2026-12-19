//! Sparse before/after probes of draws to the emulated default framebuffer.
//! No screenshots, shader source, or texture contents are logged. The only
//! pixel data emitted is a count from five widely spaced framebuffer pixels.

use std::cell::RefCell;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;

use super::super::{
    host, input_trace_now_ms, EGLSurface, Host, SurfaceRec, CURRENT_CONTEXT, CURRENT_SURFACE,
};

mod title_scene;
mod video_planes;

pub(in crate::gl_trace) unsafe fn title_before_bind(host: &Host, target: u32) {
    title_scene::before_bind(host, target);
}

pub(in crate::gl_trace) unsafe fn title_finish_swap(surface: EGLSurface, host: &Host) {
    title_scene::finish_swap(surface, host);
}

static FRAMES: AtomicUsize = AtomicUsize::new(0);
const MAX_FRAMES: usize = 128;
const MAX_DRAWS: u8 = 16;
const PERIOD_MS: u64 = 2_500;
const SITES: [(i32, i32); 5] = [(2, 2), (8, 2), (5, 5), (2, 8), (8, 8)];

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        super::enabled() && super::super::env_truthy("PENGUDROID_TRACE_GL_DRAW_PASS")
    })
}

#[derive(Clone, Copy)]
struct Frame {
    id: usize,
    surface: usize,
    context: usize,
    fbo: i32,
    width: i32,
    height: i32,
    draw: u8,
    level_query: bool,
}

#[derive(Default)]
struct State {
    frame: Option<Frame>,
    sampled_at: Option<u64>,
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State { frame: None, sampled_at: None }) };
}

unsafe fn get(host: &Host, pname: u32) -> Option<i32> {
    let mut value = -1;
    host.gl_get_integerv?(pname, &mut value);
    (value != -1).then_some(value)
}

/// Start sampling the *next* frame, so all recorded draws followed this swap.
pub(in crate::gl_trace) unsafe fn at_swap(surface: EGLSurface, host: &Host) {
    if !enabled() || CURRENT_SURFACE.with(|s| s.get()) != surface as usize {
        return;
    }
    let rec = &*(surface as *const SurfaceRec);
    let Some(view) = rec.surface_view else { return };
    if rec.w < 600 || rec.h < 400 {
        return;
    }
    title_scene::start(surface, rec, host);
    let now = input_trace_now_ms();
    STATE.with(|state| {
        let Ok(mut state) = state.try_borrow_mut() else {
            return;
        };
        if let Some(frame) = state.frame.take() {
            eprintln!(
                "[gl-pass] end ms={now} frame={} draws={}",
                frame.id, frame.draw
            );
        }
        if FRAMES.load(Relaxed) >= MAX_FRAMES
            || state
                .sampled_at
                .is_some_and(|last| now.saturating_sub(last) < PERIOD_MS)
        {
            return;
        }
        let Some(get_version) = host.gl_get_string else {
            return;
        };
        let version = get_version(0x1f02); // GL_VERSION
        if version.is_null() {
            return;
        }
        let version = CStr::from_ptr(version.cast()).to_bytes();
        if !version.starts_with(b"OpenGL ES 3.") {
            return;
        }
        let Some(fbo) = get(host, 0x8ca6).filter(|n| *n > 0) else {
            return;
        };
        let id = FRAMES.fetch_add(1, Relaxed);
        if id >= MAX_FRAMES {
            return;
        }
        let context = CURRENT_CONTEXT.with(|c| c.get());
        state.sampled_at = Some(now);
        state.frame = Some(Frame {
            id,
            surface: surface as usize,
            context,
            fbo,
            width: rec.w as i32,
            height: rec.h as i32,
            draw: 0,
            level_query: !version.starts_with(b"OpenGL ES 3.0"),
        });
        eprintln!(
            "[gl-pass] begin ms={now} frame={id} surface={} control={} egl={} fbo={fbo} sites=5",
            rec.surface_id, view.control, rec.presenter_serial
        );
    });
}

#[derive(Clone, Copy)]
struct Pixels {
    white: u8,
    opaque: u8,
}

unsafe fn pack_safe(host: &Host) -> bool {
    // Do not write to a PBO or outside the probe's small client buffer.
    [0x88ed, 0x0d02, 0x0d03, 0x0d04]
        .into_iter()
        .all(|pname| get(host, pname) == Some(0))
}

unsafe fn pixels(host: &Host, frame: Frame) -> Option<Pixels> {
    if get(host, 0x8caa) != Some(frame.fbo) || get(host, 0x0c02) != Some(0x8ce0) || !pack_safe(host)
    {
        return None;
    }
    let read = host.gl_read_pixels?;
    let mut result = Pixels {
        white: 0,
        opaque: 0,
    };
    for (x, y) in SITES {
        let mut p = [0u8; 8]; // enough even if pack alignment is eight
        read(
            frame.width * x / 10,
            frame.height * y / 10,
            1,
            1,
            0x1908,
            0x1401,
            p.as_mut_ptr().cast(),
        );
        result.opaque += u8::from(p[3] >= 248);
        result.white += u8::from(p[..4].iter().all(|&v| v >= 248));
    }
    Some(result)
}

fn describe(p: Option<Pixels>) -> String {
    p.map_or_else(|| "na".into(), |p| format!("{}/{}", p.white, p.opaque))
}

struct SamplerTarget {
    binding: u32,
    image_2d: bool,
}

fn sampler_target(ty: u32) -> Option<SamplerTarget> {
    let binding = match ty {
        0x8b5e | 0x8b62 | 0x8dca | 0x8dd2 => 0x8069, // 2D (incl. shadow/int)
        0x8b5f | 0x8dcb | 0x8dd3 => 0x806a,          // 3D
        0x8b60 | 0x8dc5 | 0x8dcc | 0x8dd4 => 0x8514, // cube
        0x8dc1 | 0x8dc4 | 0x8dcf | 0x8dd7 => 0x8c1d, // 2D array
        0x8d66 => 0x8d67,                            // external OES
        0x9108 | 0x9109 | 0x910a => 0x9104,          // 2D multisample
        _ => return None,
    };
    Some(SamplerTarget {
        binding,
        image_2d: binding == 0x8069,
    })
}

pub(in crate::gl_trace) fn is_sampler(ty: u32) -> bool {
    sampler_target(ty).is_some()
}

struct Gl {
    program: unsafe extern "C" fn(u32, u32, *mut i32),
    uniform: unsafe extern "C" fn(u32, u32, i32, *mut i32, *mut i32, *mut u32, *mut c_char),
    location: unsafe extern "C" fn(u32, *const c_char) -> i32,
    value: unsafe extern "C" fn(u32, i32, *mut i32),
    active: unsafe extern "C" fn(u32),
    level: Option<unsafe extern "C" fn(u32, i32, u32, *mut i32)>,
    param: Option<unsafe extern "C" fn(u32, u32, *mut i32)>,
}

impl Gl {
    unsafe fn load(host: &Host) -> Option<Self> {
        let proc = host.get_proc_address?;
        macro_rules! addr {
            ($name:expr) => {{
                let ptr = proc($name.as_ptr());
                if ptr.is_null() {
                    None
                } else {
                    Some(std::mem::transmute(ptr))
                }
            }};
        }
        Some(Self {
            program: addr!(c"glGetProgramiv")?,
            uniform: addr!(c"glGetActiveUniform")?,
            location: addr!(c"glGetUniformLocation")?,
            value: addr!(c"glGetUniformiv")?,
            active: addr!(c"glActiveTexture")?,
            level: addr!(c"glGetTexLevelParameteriv"),
            param: addr!(c"glGetTexParameteriv"),
        })
    }
}

unsafe fn samplers(host: &Host, program: u32, level_query: bool) -> String {
    let Some(gl) = Gl::load(host).filter(|_| program != 0) else {
        return "na".into();
    };
    let (Some(previous), Some(max)) = (get(host, 0x84e0), get(host, 0x8b4d)) else {
        return "na".into();
    };
    if previous < 0x84c0 || previous - 0x84c0 >= max {
        return "na".into();
    }
    let mut count = 0;
    (gl.program)(program, 0x8b86, &mut count);
    let mut out = String::new();
    use std::fmt::Write;
    let mut seen = 0;
    for i in 0..count.clamp(0, 256) as u32 {
        let mut name = [0u8; 128];
        let (mut length, mut size, mut ty) = (0, 0, 0);
        (gl.uniform)(
            program,
            i,
            name.len() as i32,
            &mut length,
            &mut size,
            &mut ty,
            name.as_mut_ptr().cast(),
        );
        let Some(target) = sampler_target(ty) else {
            continue;
        };
        if !(1..127).contains(&length) {
            continue;
        }
        let loc = (gl.location)(program, name.as_ptr().cast());
        if loc < 0 {
            continue;
        }
        let mut unit = -1;
        (gl.value)(program, loc, &mut unit); // scalar sampler (first array element)
        if !(0..max).contains(&unit) {
            continue;
        }
        (gl.active)((0x84c0 + unit) as u32);
        let object = get(host, target.binding).unwrap_or(-1);
        (gl.active)(previous as u32);
        let ident = &name[..length as usize];
        if !ident
            .iter()
            .all(|ch| ch.is_ascii_alphanumeric() || b"_.[]".contains(ch))
        {
            continue;
        }
        if seen != 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{}@{}:{}:{:#x}",
            String::from_utf8_lossy(ident),
            unit,
            object,
            ty
        );
        if size > 1 {
            let _ = write!(out, "[n={size},first]");
        }
        if level_query && target.image_2d && object > 0 {
            if let Some(level) = gl.level {
                (gl.active)((0x84c0 + unit) as u32);
                let video = video_planes::wanted(ident) && ty == 0x8b5e;
                let mut base = 0;
                let mut swizzle = ['?'; 4];
                if let Some(param) = gl.param.filter(|_| video) {
                    param(0x0de1, 0x813c, &mut base); // GL_TEXTURE_BASE_LEVEL
                    for (i, dst) in swizzle.iter_mut().enumerate() {
                        let mut value = -1;
                        param(0x0de1, 0x8e42 + i as u32, &mut value);
                        *dst = video_planes::component(value);
                    }
                }
                let mut info = [0; 3];
                for (pname, value) in [0x1000, 0x1001, 0x1003].into_iter().zip(&mut info) {
                    level(0x0de1, 0, pname, value);
                }
                (gl.active)(previous as u32);
                let _ = write!(out, "[{}x{}:{:#x}]", info[0], info[1], info[2]);
                if video {
                    let swizzle: String = swizzle.into_iter().collect();
                    let _ = write!(out, "[plane:base={base},swizzle={swizzle},");
                    let plane = (base == 0)
                        .then(|| {
                            video_planes::read_plane(
                                host,
                                object as u32,
                                0,
                                info[0],
                                info[1],
                                info[2],
                            )
                        })
                        .flatten();
                    if let Some(p) = plane {
                        let _ = write!(out, "{p}]");
                    } else {
                        out.push_str("na]");
                    }
                }
            }
        }
        seen += 1;
        if seen >= 8 {
            out.push_str(",...");
            break;
        }
    }
    if count > 256 {
        out.push_str(",...");
    }
    if out.is_empty() {
        out.push('-');
    }
    out
}

pub(in crate::gl_trace) struct Draw {
    frame: Frame,
    host: &'static Host,
    before: Option<Pixels>,
    program: u32,
    samplers: String,
}

pub(in crate::gl_trace) use title_scene::{clear_call, resolve};

pub(in crate::gl_trace) struct Observation {
    draw: Option<Draw>,
    bloom: Option<super::mhy_bloom::BlackTexture>,
}

pub(in crate::gl_trace) unsafe fn observe_draw() -> Observation {
    title_scene::draw();
    let draw = before_draw();
    let bloom = title_scene::mute_bloom().or_else(|| super::mhy_bloom::mask());
    Observation { draw, bloom }
}

impl Observation {
    pub(in crate::gl_trace) unsafe fn after(self, name: &str, mode: u32) {
        drop(self.bloom);
        title_scene::after_draw(name);
        if let Some(draw) = self.draw {
            draw.after(name, mode);
        }
    }
}

unsafe fn before_draw() -> Option<Draw> {
    if !enabled() {
        return None;
    }
    let frame = STATE.with(|s| s.try_borrow().ok()?.frame)?;
    if frame.draw >= MAX_DRAWS
        || CURRENT_SURFACE.with(|s| s.get()) != frame.surface
        || CURRENT_CONTEXT.with(|c| c.get()) != frame.context
        || !super::window_requested()
    {
        return None;
    }
    let host = host().ok()?;
    if get(host, 0x8ca6) != Some(frame.fbo) {
        return None;
    }
    STATE.with(|s| s.try_borrow_mut().ok()?.frame.as_mut().map(|f| f.draw += 1))?;
    let program = get(host, 0x8b8d).unwrap_or(0) as u32;
    Some(Draw {
        frame,
        host,
        before: pixels(host, frame),
        program,
        samplers: samplers(host, program, frame.level_query),
    })
}

impl Draw {
    pub(in crate::gl_trace) unsafe fn after(self, name: &str, mode: u32) {
        let after = pixels(self.host, self.frame);
        eprintln!("[gl-pass] draw frame={} index={} api={name} mode={mode:#x} program={} before={} after={} samplers={}",
            self.frame.id, self.frame.draw + 1, self.program, describe(self.before), describe(after), self.samplers);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_gles_finds_the_sampler_and_white_writing_draw() {
        if !enabled() {
            eprintln!("skip: set both GL trace flags for the host GLES test");
            return;
        }
        use crate::*;
        macro_rules! gl_fn {
            ($name:expr, $ty:ty) => {{
                let ptr = eglGetProcAddress($name.as_ptr());
                assert!(!ptr.is_null());
                std::mem::transmute::<*mut c_void, $ty>(ptr)
            }};
        }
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
            (*surface.cast::<SurfaceRec>()).surface_view = Some(SurfaceView {
                parent: 0,
                control: 1,
                layout: Default::default(),
            });
            glBindFramebuffer(0x8d40, 0);
            glClearColor(0., 0., 0., 1.);
            glClear(0x4000);
            let create_shader = gl_fn!(c"glCreateShader", unsafe extern "C" fn(u32) -> u32);
            let source = gl_fn!(
                c"glShaderSource",
                unsafe extern "C" fn(u32, i32, *const *const c_char, *const i32)
            );
            let compile = gl_fn!(c"glCompileShader", unsafe extern "C" fn(u32));
            let create_program = gl_fn!(c"glCreateProgram", unsafe extern "C" fn() -> u32);
            let attach = gl_fn!(c"glAttachShader", unsafe extern "C" fn(u32, u32));
            let link = gl_fn!(c"glLinkProgram", unsafe extern "C" fn(u32));
            let use_program = gl_fn!(c"glUseProgram", unsafe extern "C" fn(u32));
            let uniform = gl_fn!(c"glUniform1i", unsafe extern "C" fn(i32, i32));
            let gl = Gl::load(host).unwrap();
            let make_program = |frag: &CStr| {
                let program = create_program();
                for (kind, src) in [
                    (0x8b31, c"#version 300 es\nvoid main(){gl_Position=vec4((gl_VertexID==1?3.:-1.),(gl_VertexID==2?3.:-1.),0.,1.);}"),
                    (0x8b30, frag),
                ] {
                    let shader = create_shader(kind);
                    source(shader, 1, &src.as_ptr(), std::ptr::null());
                    compile(shader);
                    attach(program, shader);
                }
                link(program);
                let mut ok = 0;
                (gl.program)(program, 0x8b82, &mut ok);
                assert_eq!(ok, 1);
                program
            };
            let program = make_program(c"#version 300 es\nprecision mediump float;uniform sampler2D _TextureY;out vec4 c;void main(){c=vec4(vec3(texture(_TextureY,vec2(.5)).r),1.);}");
            use_program(program);
            uniform((gl.location)(program, c"_TextureY".as_ptr()), 2);
            (gl.active)(0x84c2);
            let mut texture = 0;
            host.gl_gen_textures.unwrap()(1, &mut texture);
            host.gl_bind_texture.unwrap()(0x0de1, texture);
            let rgba = [255u8; 4];
            host.gl_tex_image_2d.unwrap()(
                0x0de1,
                0,
                0x8058,
                1,
                1,
                0,
                0x1908,
                0x1401,
                rgba.as_ptr().cast(),
            );
            host.gl_tex_parameter_i.unwrap()(0x0de1, 0x2801, 0x2600);
            (gl.active)(0x84c1); // observer must restore this, not leave unit 2 active
            assert_eq!(
                samplers(host, program, false),
                format!("_TextureY@2:{texture}:0x8b5e")
            );
            assert_eq!(get(host, 0x84e0), Some(0x84c1));
            at_swap(surface, host);
            let frame = STATE.with(|s| s.borrow().frame.unwrap());
            assert_eq!(describe(pixels(host, frame)), "0/5");
            let draw = gl_fn!(c"glDrawArrays", unsafe extern "C" fn(u32, i32, i32));
            draw(4, 0, 3);
            assert_eq!(STATE.with(|s| s.borrow().frame.unwrap().draw), 1);
            assert_eq!(describe(pixels(host, frame)), "5/5");
            assert_eq!(get(host, 0x84e0), Some(0x84c1));
            title_scene::verify_live_targets(host, frame.fbo);
            title_scene::verify_live_bloom_guard(host, frame.fbo, texture);
            if crate::gl_trace::mhy_bloom::enabled() {
                let composite = make_program(c"#version 300 es\nprecision mediump float;uniform sampler2D _MainTex,_SceneScaledBuffer,_MHYBloomTex;out vec4 c;void main(){vec2 uv=vec2(.5);c=vec4(.35*(texture(_MainTex,uv)+texture(_SceneScaledBuffer,uv)+texture(_MHYBloomTex,uv)).rgb,1.);}");
                use_program(composite);
                uniform((gl.location)(composite, c"_MainTex".as_ptr()), 0);
                let scaled = (gl.location)(composite, c"_SceneScaledBuffer".as_ptr());
                uniform((gl.location)(composite, c"_MHYBloomTex".as_ptr()), 2);
                for unit in 0x84c0..=0x84c2 {
                    (gl.active)(unit);
                    host.gl_bind_texture.unwrap()(0x0de1, texture);
                }
                (gl.active)(0x84c1);
                uniform(scaled, 2); // shared unit: do not modify the draw
                draw(4, 0, 3);
                assert_eq!(describe(pixels(host, frame)), "5/5");
                uniform(scaled, 1); // only bloom unit 2 can be replaced
                draw(4, 0, 3);
                assert_eq!(describe(pixels(host, frame)), "0/5");
                assert_eq!(get(host, 0x84e0), Some(0x84c1));
                (gl.active)(0x84c2);
                assert_eq!(get(host, 0x8069), Some(texture as i32));
                (gl.active)(0x84c1);
                use_program(program);
            }
            let video_fixture = [
                10u8, 30, 60, 90, 10, 30, 60, 90, 10, 30, 60, 90, 10, 30, 60, 90,
            ];
            (gl.active)(0x84c2);
            host.gl_tex_image_2d.unwrap()(
                0x0de1,
                0,
                0x8229,
                4,
                4,
                0,
                0x1903,
                0x1401,
                video_fixture.as_ptr().cast(),
            );
            (gl.active)(0x84c1);
            let before = get(host, 0x8caa);
            let stats = video_planes::read_plane(host, texture, 0, 4, 4, 0x8229)
                .unwrap()
                .to_string();
            assert!(
                stats.starts_with("min=10,max=90,sum=480,uniq=3,center=60,"),
                "{stats}"
            );
            if video_planes::wanted(b"_TextureY") {
                let traced = samplers(host, program, true);
                assert!(
                    traced.contains("[4x4:0x8229][plane:base=0,swizzle=rgba,min=10,max=90,"),
                    "{traced}"
                );
            }
            assert_eq!(get(host, 0x8caa), before);
            assert_eq!(get(host, 0x8ca6), Some(frame.fbo));
            assert_eq!(get(host, 0x84e0), Some(0x84c1));
            assert_eq!(glGetError(), 0);
            at_swap(surface, host);
            eglMakeCurrent(dpy, null, null, null);
            eglDestroySurface(dpy, surface);
            eglDestroyContext(dpy, ctx);
        }
    }

    #[test]
    fn sampler_types_map_to_their_own_binding_target() {
        assert_eq!(sampler_target(0x8b5e).unwrap().binding, 0x8069);
        assert_eq!(sampler_target(0x8dc1).unwrap().binding, 0x8c1d);
        assert_eq!(sampler_target(0x8d66).unwrap().binding, 0x8d67);
        assert!(sampler_target(0x1406).is_none()); // GL_FLOAT
    }
}
