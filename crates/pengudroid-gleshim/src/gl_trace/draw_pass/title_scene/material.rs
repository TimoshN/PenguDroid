//! Bounded inspection of what a material sampler actually returns on GLES.
//! ASTC textures cannot be attached to a read FBO. Instead, sample them using
//! the guest's own texture and sampler binding in a small diagnostic compute
//! shader. No shader code from the guest or compressed payload is saved.
use std::ffi::{c_char, c_void, CStr};
use std::sync::OnceLock;

use super::{get, Host};

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::env_truthy("PENGUDROID_TRACE_GL_TITLE_MATERIALS"))
}

macro_rules! proc_fn {
    ($host:ident, $name:literal, ($($arg:ty),*) $(-> $out:ty)?) => {{
        let address = $host.get_proc_address?($name.as_ptr());
        if address.is_null() { return None }
        std::mem::transmute::<_, unsafe extern "C" fn($($arg),*) $(-> $out)?>(address)
    }};
}

const N: usize = 32;
const SSBO: u32 = 0x90d2;
const BUFFER_BYTES: isize = (N * N * 8) as isize;
const MATERIAL: &CStr = c"#version 310 es
layout(local_size_x=8,local_size_y=8) in;
layout(std430,binding=0) writeonly buffer Data { uint samples[]; };
uniform highp sampler2D material;
void main() {
  highp ivec2 i=ivec2(gl_GlobalInvocationID.xy);
  highp vec2 uv=(vec2(i)+vec2(.5))/32.;
  int offset=(i.y*32+i.x)*2;
  samples[offset]=packUnorm4x8(textureLod(material,uv,0.));
  samples[offset+1]=packUnorm4x8(textureLod(material,uv,2.));
}";

unsafe fn inspect(host: &Host, unit: i32) -> Option<[[u32; 2]; N * N]> {
    // Avoid modifying indexed state owned by the guest. The non-indexed
    // binding can be safely restored (it is affected by BindBufferBase too).
    let indexed = proc_fn!(host, c"glGetIntegeri_v", (u32, u32, *mut i32));
    let binding = get(host, 0x90d3)?;
    let mut slot = -1;
    indexed(0x90d3, 0, &mut slot);
    if slot != 0 || get(host, 0x8e24) != Some(0) {
        return None;
    } // transform feedback
    let original = get(host, 0x8b8d)?;
    let create_shader = proc_fn!(host,c"glCreateShader",(u32)->u32);
    let source = proc_fn!(
        host,
        c"glShaderSource",
        (u32, i32, *const *const c_char, *const i32)
    );
    let compile = proc_fn!(host, c"glCompileShader", (u32));
    let check_shader = proc_fn!(host, c"glGetShaderiv", (u32, u32, *mut i32));
    let del_shader = proc_fn!(host, c"glDeleteShader", (u32));
    let create_program = proc_fn!(host,c"glCreateProgram",()->u32);
    let attach = proc_fn!(host, c"glAttachShader", (u32, u32));
    let link = proc_fn!(host, c"glLinkProgram", (u32));
    let check_program = proc_fn!(host, c"glGetProgramiv", (u32, u32, *mut i32));
    let use_program = proc_fn!(host, c"glUseProgram", (u32));
    let location = proc_fn!(host,c"glGetUniformLocation",(u32,*const c_char)->i32);
    let uniform = proc_fn!(host, c"glUniform1i", (i32, i32));
    let del_program = proc_fn!(host, c"glDeleteProgram", (u32));
    let gen = proc_fn!(host, c"glGenBuffers", (i32, *mut u32));
    let bind = proc_fn!(host, c"glBindBuffer", (u32, u32));
    let base = proc_fn!(host, c"glBindBufferBase", (u32, u32, u32));
    let allocate = proc_fn!(host, c"glBufferData", (u32, isize, *const c_void, u32));
    let del_buffer = proc_fn!(host, c"glDeleteBuffers", (i32, *const u32));
    let dispatch = proc_fn!(host, c"glDispatchCompute", (u32, u32, u32));
    let barrier = proc_fn!(host, c"glMemoryBarrier", (u32));
    let map = proc_fn!(host,c"glMapBufferRange",(u32,isize,isize,u32)->*const c_void);
    let unmap = proc_fn!(host,c"glUnmapBuffer",(u32)->u8);
    let version = host.gl_get_string?(0x1f02);
    if version.is_null()
        || !CStr::from_ptr(version.cast())
            .to_bytes()
            .starts_with(b"OpenGL ES 3.")
    {
        return None;
    }
    let shader = create_shader(0x91b9);
    if shader == 0 {
        return None;
    }
    source(shader, 1, &MATERIAL.as_ptr(), std::ptr::null());
    compile(shader);
    let mut ok = 0;
    check_shader(shader, 0x8b81, &mut ok);
    if ok != 1 {
        del_shader(shader);
        return None;
    }
    let program = create_program();
    if program == 0 {
        del_shader(shader);
        return None;
    }
    attach(program, shader);
    del_shader(shader);
    link(program);
    check_program(program, 0x8b82, &mut ok);
    let loc = (ok == 1)
        .then(|| location(program, c"material".as_ptr()))
        .unwrap_or(-1);
    let mut buffer = 0;
    let result = (|| {
        if loc < 0 {
            return None;
        }
        gen(1, &mut buffer);
        if buffer == 0 {
            return None;
        }
        base(SSBO, 0, buffer);
        allocate(SSBO, BUFFER_BYTES, std::ptr::null(), 0x88e1); // GL_STREAM_READ
        use_program(program);
        uniform(loc, unit);
        dispatch(4, 4, 1);
        barrier(0x0200); // GL_BUFFER_UPDATE_BARRIER_BIT, for glMapBufferRange
        let ptr = map(SSBO, 0, BUFFER_BYTES, 1);
        if ptr.is_null() {
            return None;
        }
        let values = ptr.cast::<[[u32; 2]; N * N]>().read_unaligned();
        (unmap(SSBO) != 0).then_some(values)
    })();
    use_program(original as u32);
    if buffer != 0 {
        base(SSBO, 0, 0);
        bind(SSBO, binding as u32);
        del_buffer(1, &buffer);
    }
    del_program(program);
    result
}

pub(super) unsafe fn trace(
    host: &Host,
    samplers: &str,
    frame: usize,
    program: i32,
    dir: &std::path::Path,
) {
    for elem in samplers.split(',') {
        let Some((name, values)) = elem.split_once('@') else {
            continue;
        };
        if !matches!(name, "_MainTex" | "_BumpMap" | "_DetailMask") {
            continue;
        }
        let mut words = values.split(':');
        let (Some(unit), Some(tex)) = (
            words.next().and_then(|i| i.parse::<i32>().ok()),
            words.next().and_then(|i| i.parse::<u32>().ok()),
        ) else {
            continue;
        };
        if !words.next().is_some_and(|s| s.starts_with("0x8b5e[")) {
            continue;
        }
        let Some(values) = inspect(host, unit) else {
            eprintln!("[gl-material] frame={frame} program={program} name={name} texture={tex} sample=unavailable");
            continue;
        };
        for (mip, slot) in [(0, 0), (2, 1)] {
            let mut min = [255u8; 4];
            let mut max = [0u8; 4];
            let mut rgb = Vec::from(format!("P6\n{N} {N}\n255\n").into_bytes());
            let mut uniq = std::collections::BTreeSet::new();
            for i in (0..N).rev().flat_map(|y| y * N..(y + 1) * N) {
                let p = values[i][slot].to_le_bytes();
                for c in 0..4 {
                    min[c] = min[c].min(p[c]);
                    max[c] = max[c].max(p[c]);
                }
                rgb.extend_from_slice(&p[..3]);
                uniq.insert(p);
            }
            eprintln!("[gl-material] frame={frame} program={program} name={name} texture={tex} lod={mip} unique={} min={min:?} max={max:?}",uniq.len());
            let _ = std::fs::write(dir.join(format!("material-{name}-{tex}-{mip}.ppm")), rgb);
        }
    }
}

#[cfg(test)]
pub(super) unsafe fn verify(host: &Host, unit: i32) {
    let version = host.gl_get_string.unwrap()(0x1f02);
    if !CStr::from_ptr(version.cast())
        .to_bytes()
        .starts_with(b"OpenGL ES 3.2")
    {
        return;
    }
    let original = get(host, 0x8b8d);
    let binding = get(host, 0x90d3);
    let pixels = inspect(host, unit).expect("compute material sampling");
    assert!(pixels.iter().all(|p| *p == [u32::MAX; 2]));
    assert_eq!(get(host, 0x8b8d), original);
    assert_eq!(get(host, 0x90d3), binding);
}
