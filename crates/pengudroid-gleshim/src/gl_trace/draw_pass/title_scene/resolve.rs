//! Opt-in deferred rendering census. Do not retain shader text, binaries,
//! buffers or guest log messages. Only inspect a bounded number of links and
//! commands in the first triggered scene frame.
use super::{get, Host, ACTIVE, CURRENT_CONTEXT};
use std::ffi::c_char;
use std::sync::{
    atomic::{AtomicUsize, Ordering::Relaxed},
    OnceLock,
};

pub(in crate::gl_trace) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        crate::env_truthy("PENGUDROID_TRACE_GL_RESOLVE") && super::trigger().is_some()
    })
}

macro_rules! function {
    ($h:ident, $name:expr, $ty:ty) => {{
        let addr = $h.get_proc_address?($name.as_ptr());
        if addr.is_null() {
            return None;
        }
        std::mem::transmute::<_, $ty>(addr)
    }};
}

unsafe fn names(host: &Host, program: u32) -> Option<String> {
    let gl = super::super::Gl::load(host)?;
    let mut count = 0;
    (gl.program)(program, 0x8b86, &mut count);
    let mut out = Vec::new();
    for i in 0..count.clamp(0, 512) as u32 {
        let mut name = [0u8; 128];
        let (mut length, mut size, mut ty) = (0, 0, 0);
        (gl.uniform)(
            program,
            i,
            128,
            &mut length,
            &mut size,
            &mut ty,
            name.as_mut_ptr().cast(),
        );
        if !(1..127).contains(&length) {
            continue;
        }
        let n = &name[..length as usize];
        if !n
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"_.[]".contains(b))
        {
            continue;
        }
        let n = std::str::from_utf8(n).ok()?;
        if super::super::is_sampler(ty)
            || (0x904c..=0x906c).contains(&ty)
            || ["GBuffer", "Gbuffer", "LightBuffer", "LightList", "Deferred"]
                .iter()
                .any(|key| n.contains(key))
        {
            out.push(format!("{n}:{ty:x}"));
            if out.len() == 24 {
                break;
            }
        }
    }
    Some(format!("{count}:{}", out.join(",")))
}

pub(in crate::gl_trace) unsafe fn built(id: u32, kind: &str) -> Option<()> {
    static LINKS: AtomicUsize = AtomicUsize::new(0);
    if !enabled() || id == 0 || LINKS.fetch_add(1, Relaxed) >= 1200 {
        return None;
    }
    let h = crate::host().ok()?;
    let shader = kind == "compile";
    let ctx = CURRENT_CONTEXT.with(|v| v.get());
    let query = function!(
        h,
        if shader {
            c"glGetShaderiv"
        } else {
            c"glGetProgramiv"
        },
        unsafe extern "C" fn(u32, u32, *mut i32)
    );
    let mut status = -1;
    query(id, if shader { 0x8b81 } else { 0x8b82 }, &mut status);
    if status == 1 {
        if !shader {
            let uniforms = names(h, id).unwrap_or_default();
            eprintln!("[gl-resolve] ctx={ctx} {kind} id={id} ok uniforms={uniforms}");
        }
    } else {
        let info = function!(
            h,
            if shader {
                c"glGetShaderInfoLog"
            } else {
                c"glGetProgramInfoLog"
            },
            unsafe extern "C" fn(u32, i32, *mut i32, *mut c_char)
        );
        let mut bytes = [0u8; 2048];
        let mut n = 0;
        info(id, bytes.len() as i32, &mut n, bytes.as_mut_ptr().cast());
        let msg = String::from_utf8_lossy(&bytes[..n.clamp(0, 2048) as usize]).to_ascii_lowercase();
        let tags = [
            "unsupported",
            "limit",
            "too many",
            "syntax",
            "precision",
            "version",
            "extension",
            "undeclared",
            "uniform",
            "image",
            "sampler",
            "mismatch",
            "varying",
            "resource",
            "binary",
            "invalid",
            "binding",
            "location",
            "memory",
            "format",
            "local_size",
            "output",
            "input",
            "error",
        ]
        .into_iter()
        .filter(|s| msg.contains(s))
        .collect::<Vec<_>>()
        .join(",");
        eprintln!("[gl-resolve] ctx={ctx} {kind} id={id} status={status} bytes={n} tags={tags}");
        static FAILED: AtomicUsize = AtomicUsize::new(0);
        if FAILED.fetch_add(1, Relaxed) < 4 {
            stack("failed", id, 0);
        }
    }
    Some(())
}

// Restrict unwinding output to renderer module names and return offsets.
// A second EGL context may be compiling a completely unrelated UI shader.
#[cfg(target_os = "linux")]
unsafe fn stack(kind: &str, id: u32, phase: u32) {
    use std::ffi::{c_void, CStr};
    unsafe extern "C" {
        fn backtrace(buf: *mut *mut c_void, count: i32) -> i32;
    }
    let mut buffer = [std::ptr::null_mut(); 40];
    let n = backtrace(buffer.as_mut_ptr(), buffer.len() as i32);
    let mut frames = Vec::new();
    for &pc in &buffer[..n.clamp(0, 40) as usize] {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(pc, &mut info) == 0 || info.dli_fname.is_null() || info.dli_fbase.is_null()
        {
            continue;
        }
        let path = CStr::from_ptr(info.dli_fname).to_bytes();
        let name = path.rsplit(|&c| c == b'/').next().unwrap_or_default();
        let module = match name {
            b"libyuanshen.so" => "unity",
            b"libhwui.so" => "hwui",
            b"libEGL.so" => "egl",
            b"libGLESv2.so" => "gles",
            b"libGLESv3.so" => "gles3",
            b"libwebviewchromium.so" => "webview",
            b"libmonochrome.so" => "chrome",
            _ => continue,
        };
        frames.push(format!(
            "{module}:{:x}",
            (pc as usize).wrapping_sub(info.dli_fbase as usize)
        ));
    }
    let ctx = CURRENT_CONTEXT.with(|v| v.get());
    eprintln!(
        "[gl-origin] kind={kind} ctx={ctx} id={id} phase={phase} depth={n} frames={}",
        frames.join(",")
    );
}
#[cfg(not(target_os = "linux"))]
unsafe fn stack(_: &str, _: u32, _: u32) {}

pub(in crate::gl_trace) unsafe fn mark_clear(host: &Host, mask: u32) -> Option<[f32; 4]> {
    if !enabled() || mask != 0x4000 || !crate::env_truthy("PENGUDROID_TRACE_GL_CLEAR_MARKER") {
        return None;
    }
    ACTIVE.with(|state| {
        let state = state.try_borrow().ok()?;
        let s = state
            .as_ref()
            .filter(|s| s.current() && s.n == 1 && s.pass == 6 && s.current.is_none())?;
        let target = get(host, 0x8ca6)?;
        if target <= 0 || target == s.window_fbo || get(host, 0x8826)? != 0x8ce1 {
            return None;
        }
        let mut color = [0.; 4];
        host.gl_get_floatv?(0x0c22, color.as_mut_ptr());
        if color != [1.; 4] {
            return None;
        }
        host.gl_clear_color?(0.125, 0.5, 0.25, 1.);
        eprintln!(
            "[gl-origin] mark frame={} phase={} fbo={target}",
            s.n, s.pass
        );
        Some(color)
    })
}

pub(in crate::gl_trace) unsafe fn event(op: &str, args: &[u32]) {
    static EVENTS: AtomicUsize = AtomicUsize::new(0);
    if !enabled() || EVENTS.load(Relaxed) >= 600 {
        return;
    }
    ACTIVE.with(|state| {
        let Ok(state)=state.try_borrow() else { return };
        let Some(s)=state.as_ref().filter(|s| s.n==0 && s.current()) else {return};
        let Ok(h)=crate::host() else {return};
        let draw=s.current.as_ref().map_or(0,|p|p.draws);
        if op=="draw" && draw>12 {return}
        let id=get(h,0x8b8d).unwrap_or(0);
        let fbo=get(h,0x8ca6).unwrap_or(-1);
        let extra=if op.starts_with("dispatch") || op=="use" && s.pass==6 {
            super::samplers(h,id as u32,true)
        } else {String::new()};
        let seq=EVENTS.fetch_add(1,Relaxed);
        if op=="clear" && s.pass<=8 || op=="draw" && draw==1 && matches!(s.pass,1|3|6) {
            stack(op,fbo as u32,s.pass);
        }
        eprintln!("[gl-resolve] seq={seq} phase={} draw={draw} fbo={fbo} op={op} args={args:?} current={id} inputs={extra}",s.pass);
    });
}
