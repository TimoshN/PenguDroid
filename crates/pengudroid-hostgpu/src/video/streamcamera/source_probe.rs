//! Sample the decoder's original native buffer before any handle transport.
//! The 1×1 pbuffer never presents. Only occlusion-query bits reach the CPU.
use super::{Library, NativeFrame};
use crate::ffi::EglLib;
use libc::{c_char, c_void};
use std::ptr::{null, null_mut};

type Ptr = *mut c_void;
type DestroySurface = unsafe extern "C" fn(Ptr, Ptr) -> u32;

fn symbol_as<T: Copy>(ptr: Ptr) -> Option<T> {
    assert_eq!(size_of::<T>(), size_of::<Ptr>());
    (!ptr.is_null()).then(|| unsafe { std::mem::transmute_copy(&ptr) })
}
const EXTERNAL: u32 = 0x8d65;
const ANY_SAMPLES: u32 = 0x8c2f;

macro_rules! gl_api {
    ($($field:ident: $name:literal($($arg:ty),*) $(-> $ret:ty)?;)+) => {
        struct Gl { $($field: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)+ }
        impl Gl {
            unsafe fn load(egl: &EglLib) -> Result<Self, String> {
                let get = egl.get_proc_address.ok_or("no eglGetProcAddress")?;
                unsafe { Ok(Self { $($field: symbol_as(get(concat!($name, "\0").as_ptr().cast()))
                    .ok_or(concat!("missing ", $name))?,)+ }) }
            }
        }
    };
}

gl_api! {
    create_shader: "glCreateShader"(u32) -> u32;
    source: "glShaderSource"(u32, i32, *const *const c_char, *const i32);
    compile: "glCompileShader"(u32);
    shader_status: "glGetShaderiv"(u32, u32, *mut i32);
    delete_shader: "glDeleteShader"(u32);
    create_program: "glCreateProgram"() -> u32;
    attach: "glAttachShader"(u32, u32);
    link: "glLinkProgram"(u32);
    program_status: "glGetProgramiv"(u32, u32, *mut i32);
    use_program: "glUseProgram"(u32);
    delete_program: "glDeleteProgram"(u32);
    uniform: "glGetUniformLocation"(u32, *const c_char) -> i32;
    value: "glUniform1f"(i32, f32);
    gen: "glGenTextures"(i32, *mut u32);
    bind: "glBindTexture"(u32, u32);
    delete: "glDeleteTextures"(i32, *const u32);
    param: "glTexParameteri"(u32, u32, i32);
    bind_image: "glEGLImageTargetTexture2DOES"(u32, Ptr);
    gen_query: "glGenQueries"(i32, *mut u32);
    delete_query: "glDeleteQueries"(i32, *const u32);
    begin: "glBeginQuery"(u32, u32);
    end: "glEndQuery"(u32);
    result: "glGetQueryObjectuiv"(u32, u32, *mut u32);
    draw: "glDrawArrays"(u32, i32, i32);
    finish: "glFinish"();
    error: "glGetError"() -> u32;
}

/// One private context per diagnostic session, used only by the serving thread.
pub struct SourceProbe {
    egl: EglLib,
    display: Ptr,
    context: Ptr,
    surface: Ptr,
    destroy_surface: DestroySurface,
    gl: Option<Gl>,
    program: u32,
    query: u32,
    _library: Library,
}

impl SourceProbe {
    pub fn open() -> Result<Self, String> {
        // Hybris loads vendor EGL modules with process-lifetime state. Do not
        // unload EGL or terminate its shared display when our context closes.
        unsafe {
            let raw = libc::dlopen(
                c"libEGL.so.1".as_ptr(),
                libc::RTLD_NOW | libc::RTLD_NODELETE,
            );
            if raw.is_null() {
                return Err("no system EGL".into());
            }
            let library = Library(raw);
            let egl = EglLib::load(raw)?;
            let pbuffer = library.symbol::<unsafe extern "C" fn(Ptr, Ptr, *const i32) -> Ptr>(
                c"eglCreatePbufferSurface",
            )?;
            let destroy_surface = library.symbol::<DestroySurface>(c"eglDestroySurface")?;
            let display = (egl.get_display)(null_mut());
            if display.is_null() || (egl.initialize)(display, null_mut(), null_mut()) == 0 {
                return Err(format!("source EGL initialize: {:#x}", (egl.get_error)()));
            }
            let mut probe = Self {
                egl,
                display,
                context: null_mut(),
                surface: null_mut(),
                destroy_surface,
                gl: None,
                program: 0,
                query: 0,
                _library: library,
            };
            let mut cfg = null_mut();
            let mut n = 0;
            if (probe.egl.bind_api)(0x30a0) == 0
                || (probe.egl.choose_config)(
                    display,
                    [0x3033, 1, 0x3040, 0x40, 0x3038].as_ptr(),
                    &mut cfg,
                    1,
                    &mut n,
                ) == 0
                || n == 0
            {
                return Err(probe.egl_error("choose ES3 pbuffer config"));
            }
            probe.context =
                (probe.egl.create_context)(display, cfg, null_mut(), [0x3098, 3, 0x3038].as_ptr());
            probe.surface = pbuffer(display, cfg, [0x3057, 1, 0x3056, 1, 0x3038].as_ptr());
            if probe.context.is_null()
                || probe.surface.is_null()
                || (probe.egl.make_current)(display, probe.surface, probe.surface, probe.context)
                    == 0
            {
                return Err(probe.egl_error("make source pbuffer current"));
            }
            probe.gl = Some(Gl::load(&probe.egl)?);
            probe.build_shader()?;
            Ok(probe)
        }
    }

    fn egl_error(&self, what: &str) -> String {
        format!("{what}: EGL {:#x}", unsafe { (self.egl.get_error)() })
    }

    unsafe fn build_shader(&mut self) -> Result<(), String> {
        let gl = self.gl.as_ref().unwrap();
        let vs = c"#version 300 es\nvoid main(){ vec2 p=vec2((gl_VertexID << 1) & 2, gl_VertexID & 2); gl_Position=vec4(p*2.-1.,0.,1.); }";
        let fs = c"#version 300 es\n#extension GL_OES_EGL_image_external_essl3 : require\nprecision mediump float; uniform samplerExternalOES image; uniform float x, expected; out vec4 colour; void main(){ vec3 v=texture(image,vec2(x,.9)).rgb; if(any(greaterThan(abs(v-vec3(expected)),vec3(.11)))) discard; colour=vec4(v,1.); }";
        unsafe {
            self.program = (gl.create_program)();
            for (kind, src) in [(0x8b31, vs), (0x8b30, fs)] {
                let shader = (gl.create_shader)(kind);
                (gl.source)(shader, 1, &src.as_ptr(), null());
                (gl.compile)(shader);
                let mut ok = 0;
                (gl.shader_status)(shader, 0x8b81, &mut ok);
                if ok != 0 {
                    (gl.attach)(self.program, shader);
                }
                (gl.delete_shader)(shader);
                if ok == 0 {
                    return Err(format!("source shader compile failed ({kind:#x})"));
                }
            }
            (gl.link)(self.program);
            let mut ok = 0;
            (gl.program_status)(self.program, 0x8b82, &mut ok);
            if ok == 0 {
                return Err("source shader link failed".into());
            }
            (gl.use_program)(self.program);
            (gl.gen_query)(1, &mut self.query);
            if self.query == 0 {
                return Err("no source occlusion query".into());
            }
            Ok(())
        }
    }

    pub fn sample(&self, frame: &NativeFrame) -> Result<u8, String> {
        if (frame.width, frame.height) != (320, 192) {
            return Err("source probe requires the stamped 320x192 fixture".into());
        }
        let create = self
            .egl
            .create_image_khr
            .ok_or("no source EGLImage creation")?;
        let destroy = self
            .egl
            .destroy_image_khr
            .ok_or("no source EGLImage destruction")?;
        let gl = self.gl.as_ref().unwrap();
        unsafe {
            // No re-import through gralloc, raw handle reconstruction or SCM_RIGHTS.
            let image = create(
                self.display,
                null_mut(),
                0x3140,
                frame.client_buffer as Ptr,
                null(),
            );
            if image.is_null() {
                return Err(self.egl_error("source EGLImage"));
            }
            let mut tex = 0;
            (gl.gen)(1, &mut tex);
            (gl.bind)(EXTERNAL, tex);
            (gl.bind_image)(EXTERNAL, image);
            for (key, value) in [
                (0x2800, 0x2601),
                (0x2801, 0x2601),
                (0x2802, 0x812f),
                (0x2803, 0x812f),
            ] {
                (gl.param)(EXTERNAL, key, value);
            }
            let result = self.sample_bits(gl);
            (gl.finish)();
            (gl.delete)(1, &tex);
            destroy(self.display, image);
            result
        }
    }

    unsafe fn sample_bits(&self, gl: &Gl) -> Result<u8, String> {
        let mut code = 0;
        unsafe {
            let x = (gl.uniform)(self.program, c"x".as_ptr());
            let expected = (gl.uniform)(self.program, c"expected".as_ptr());
            for bit in 0..6 {
                (gl.value)(x, (30 + bit * 50) as f32 / 320.0);
                let mut matches = [false; 2];
                for v in [1, 0] {
                    (gl.value)(expected, v as f32);
                    (gl.begin)(ANY_SAMPLES, self.query);
                    (gl.draw)(4, 0, 3);
                    (gl.end)(ANY_SAMPLES);
                    let mut passed = 0;
                    (gl.result)(self.query, 0x8866, &mut passed);
                    let err = (gl.error)();
                    if err != 0 {
                        return Err(format!("source query: GL {err:#x}"));
                    }
                    matches[v] = passed != 0;
                }
                match matches {
                    [true, false] => {}
                    [false, true] => code |= 1 << bit,
                    _ => {
                        return Err(format!(
                            "source frame marker bit {bit} neither black nor white"
                        ))
                    }
                }
            }
        }
        Ok(code)
    }
}

impl Drop for SourceProbe {
    fn drop(&mut self) {
        unsafe {
            if let Some(gl) = &self.gl {
                (gl.delete_query)(1, &self.query);
                (gl.delete_program)(self.program);
            }
            (self.egl.make_current)(self.display, null_mut(), null_mut(), null_mut());
            if !self.surface.is_null() {
                (self.destroy_surface)(self.display, self.surface);
            }
            if !self.context.is_null() {
                (self.egl.destroy_context)(self.display, self.context);
            }
        }
    }
}
