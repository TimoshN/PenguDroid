//! Opt-in, one-shot receiver for the SMPTE-bars StreamCamera fd diagnostic.
//! No guest graphics buffers are replaced and no pixels are read back.
use super::{open_host_gralloc, probe_noop_ref, ProbeNativeBase, ProbeNativeWindowBuffer};
use crate::{cast_fn, host_get_integer, sym_ptr, Host};
use libc::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Once;

pub(crate) unsafe fn maybe_run(host: &Host) {
    static RUN: Once = Once::new();
    let Some(path) = std::env::var_os("PENGUDROID_PROBE_STREAMCAMERA_FD") else { return };
    RUN.call_once(|| {
        let result = run(host, std::path::Path::new(&path));
        eprintln!("[streamcamera-fd-probe] pid={} {result:?}", libc::getpid());
    });
}

unsafe fn run(host: &Host, path: &std::path::Path) -> Result<(), String> {
    let conn = pengudroid_socket::Connection::connect(path).map_err(|e| e.to_string())?;
    conn.set_read_timeout(Some(std::time::Duration::from_secs(2))).map_err(|e| e.to_string())?;
    let (body, fds) = conn.recv_frame().map_err(|e| e.to_string())?;
    let fds: Vec<_> = fds.into_iter().map(|fd| OwnedFd::from_raw_fd(fd)).collect();
    // Header fields: width, height, stride, HAL format, usage, then handle ints.
    if !(24..=24 + 256 * 4).contains(&body.len()) || body.len() % 4 != 0 || fds.is_empty() || fds.len() > 16 {
        return Err("invalid fixture descriptor".into());
    }
    let word = |at| u32::from_le_bytes(body[at..at + 4].try_into().unwrap());
    let (width, height, stride, format) = (word(0), word(4), word(8), word(12));
    let usage = u64::from_le_bytes(body[16..24].try_into().unwrap());
    if width != 320 || height != 192 || stride < width || stride > 8192 {
        return Err("unexpected fixture dimensions".into());
    }
    let mut identities = Vec::new();
    for fd in &fds {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(fd.as_raw_fd(), &mut st) != 0 { return Err("bad received fd".into()); }
        identities.push((st.st_dev, st.st_ino));
    }
    eprintln!("[streamcamera-fd-probe] received {}x{} stride={stride} format={format:#x} fd identities={identities:?}", width, height);
    let mut words = vec![12, fds.len() as i32, ((body.len() - 24) / 4) as i32];
    words.extend(fds.iter().map(AsRawFd::as_raw_fd));
    words.extend((24..body.len()).step_by(4).map(|i| word(i) as i32));

    let gralloc = open_host_gralloc(host);
    if gralloc.is_null() { return Err("no host gralloc".into()); }
    type Import = unsafe extern "C" fn(*const c_void, *mut *mut c_void) -> i32;
    type Release = unsafe extern "C" fn(*mut c_void, i32) -> i32;
    type Alloc = unsafe extern "C" fn(usize) -> *mut c_void;
    let import = sym_ptr(gralloc, "hybris_gralloc_import_buffer").and_then(cast_fn::<Import>).ok_or("no gralloc import")?;
    let release = sym_ptr(gralloc, "hybris_gralloc_release").and_then(cast_fn::<Release>).ok_or("no gralloc release")?;
    let malloc = sym_ptr(gralloc, "malloc").and_then(cast_fn::<Alloc>).ok_or("no gralloc allocator")?;
    let bytes = words.len() * size_of::<i32>();
    let raw = malloc(bytes);
    if raw.is_null() { return Err("native_handle allocation failed".into()); }
    std::ptr::copy_nonoverlapping(words.as_ptr(), raw.cast(), words.len());
    let mut imported = std::ptr::null_mut();
    let rc = import(raw, &mut imported);
    if rc != 0 || imported.is_null() { return Err(format!("gralloc import failed: {rc}")); }
    // As in attach_gralloc_texture: keep this descriptor alive for late Mali dec_ref.
    let native = Box::leak(Box::new(ProbeNativeWindowBuffer {
        common: ProbeNativeBase {
            magic: i32::from_be_bytes(*b"_bfr"),
            version: size_of::<ProbeNativeWindowBuffer>() as i32,
            reserved: [std::ptr::null_mut(); 4],
            inc_ref: probe_noop_ref as *mut () as *mut c_void,
            dec_ref: probe_noop_ref as *mut () as *mut c_void,
        },
        width: width as i32, height: height as i32, stride: stride as i32, format: format as i32,
        usage_deprecated: 0, layer_count: 1, reserved: std::ptr::null_mut(), handle: imported,
        usage, reserved_proc: [std::ptr::null_mut(); 7],
    }));
    let result = (|| {
        let display = crate::eglGetCurrentDisplay();
        let create = host.create_image_khr.ok_or("no EGLImage creation")?;
        let destroy = host.destroy_image_khr.ok_or("no EGLImage destruction")?;
        let image = create(display, std::ptr::null_mut(), 0x3140, (native as *mut ProbeNativeWindowBuffer).cast(), std::ptr::null());
        if image.is_null() { return Err(crate::host_error(host)); }
        let result = check_samples(host, image);
        destroy(display, image);
        result
    })();
    let status = release(imported, 0);
    if status != 0 { return Err(format!("gralloc release: {status}")); }
    result?;
    conn.send_frame(b"GPU_DONE", &[]).map_err(|e| e.to_string())
}

unsafe fn check_samples(host: &Host, image: crate::EGLImageKHR) -> Result<(), String> {
    let get = host.get_proc_address.ok_or("no eglGetProcAddress")?;
    macro_rules! gl {
        ($name:literal, ($($arg:ty),*) $(-> $ret:ty)?) => {{
            type F = unsafe extern "C" fn($($arg),*) $(-> $ret)?;
            cast_fn::<F>(get(concat!("gl", $name, "\0").as_ptr().cast())).ok_or(concat!("missing gl", $name))?
        }};
    }
    let create_shader = gl!("CreateShader", (u32) -> u32);
    let source = gl!("ShaderSource", (u32, i32, *const *const libc::c_char, *const i32));
    let compile = gl!("CompileShader", (u32));
    let get_shader = gl!("GetShaderiv", (u32, u32, *mut i32));
    let delete_shader = gl!("DeleteShader", (u32));
    let create_program = gl!("CreateProgram", () -> u32);
    let attach = gl!("AttachShader", (u32, u32));
    let link = gl!("LinkProgram", (u32));
    let get_program = gl!("GetProgramiv", (u32, u32, *mut i32));
    let use_program = gl!("UseProgram", (u32));
    let delete_program = gl!("DeleteProgram", (u32));
    let uniform = gl!("GetUniformLocation", (u32, *const libc::c_char) -> i32);
    let point = gl!("Uniform2f", (i32, f32, f32));
    let colour = gl!("Uniform3f", (i32, f32, f32, f32));
    let gen_queries = gl!("GenQueries", (i32, *mut u32));
    let begin = gl!("BeginQuery", (u32, u32));
    let end = gl!("EndQuery", (u32));
    let query = gl!("GetQueryObjectuiv", (u32, u32, *mut u32));
    let delete_queries = gl!("DeleteQueries", (i32, *const u32));
    let draw = gl!("DrawArrays", (u32, i32, i32));
    let finish = host.gl_finish.ok_or("missing glFinish")?;
    let active = gl!("ActiveTexture", (u32));
    let color_mask = host.gl_color_mask.ok_or("missing glColorMask")?;
    let get_i = host.gl_get_integerv.ok_or("missing glGetIntegerv")?;
    let is_enabled = host.gl_is_enabled.ok_or("missing glIsEnabled")?;
    let enable = host.gl_enable.ok_or("missing glEnable")?;
    let disable = host.gl_disable.ok_or("missing glDisable")?;
    let gen = host.gl_gen_textures.ok_or("missing glGenTextures")?;
    let bind = host.gl_bind_texture.ok_or("missing glBindTexture")?;
    let param = host.gl_tex_parameter_i.ok_or("missing glTexParameteri")?;
    let delete = host.gl_delete_textures.ok_or("missing glDeleteTextures")?;
    let bind_image = host.gl_egl_image_target_texture_2d.ok_or("missing glEGLImageTargetTexture2DOES")?;
    let error = host.gl_get_error.ok_or("missing glGetError")?;

    let vs = create_shader(0x8b31);
    let fs = create_shader(0x8b30);
    let program = create_program();
    let mut texture = 0;
    let mut q = 0;
    let previous_program = host_get_integer(host, 0x8b8d) as u32;
    let previous_active = host_get_integer(host, 0x84e0) as u32;
    active(0x84c0); // Default sampler value is unit zero.
    let previous_external = host_get_integer(host, 0x8d67) as u32;
    let mut mask = [0; 4];
    get_i(0x0c23, mask.as_mut_ptr());
    let states = [0x0c11, 0x0b71, 0x0b90, 0x0b44, 0x8c89].map(|state| (state, is_enabled(state)));
    let result = (|| {
        let vertex = c"#version 300 es\nvoid main(){ vec2 p=vec2((gl_VertexID << 1) & 2, gl_VertexID & 2); gl_Position=vec4(p*2.-1.,0.,1.); }";
        let fragment = c"#version 300 es\n#extension GL_OES_EGL_image_external_essl3 : require\nprecision mediump float; uniform samplerExternalOES image; uniform vec2 point; uniform vec3 expected; out vec4 result; void main(){ vec3 v=texture(image,point).rgb; if(any(greaterThan(abs(v-expected),vec3(.11)))) discard; result=vec4(v,1.); }";
        for (shader, src) in [(vs, vertex), (fs, fragment)] {
            source(shader, 1, &src.as_ptr(), std::ptr::null());
            compile(shader);
            let mut ok = 0;
            get_shader(shader, 0x8b81, &mut ok);
            if ok == 0 { return Err(format!("test shader compile failed ({shader})")); }
            attach(program, shader);
        }
        link(program);
        let mut linked = 0;
        get_program(program, 0x8b82, &mut linked);
        if linked == 0 { return Err("test shader link failed".into()); }
        use_program(program);
        let a = uniform(program, c"point".as_ptr());
        let b = uniform(program, c"expected".as_ptr());
        let target = 0x8d65; // GL_TEXTURE_EXTERNAL_OES
        gen(1, &mut texture);
        bind(target, texture);
        bind_image(target, image);
        let err = error();
        if err != 0 { return Err(format!("external texture import: GL {err:#x}")); }
        for (key, value) in [(0x2800,0x2601), (0x2801,0x2601), (0x2802,0x812f), (0x2803,0x812f)] { param(target, key, value); }
        color_mask(0, 0, 0, 0);
        for (state, prev) in states { if prev != 0 { disable(state); } }
        gen_queries(1, &mut q);
        let bars = [[190,190,190], [192,190,0], [0,190,189], [0,188,0], [190,0,191], [191,0,0], [0,0,191], [0,0,0]];
        let mut matches = [false; 8];
        for (i, [r,g,bval]) in bars.into_iter().enumerate() {
            point(a, ((if i == 7 { 0 } else { i }) as f32 + 0.5)/7.0, 0.25);
            colour(b, r as f32/255.0, g as f32/255.0, bval as f32/255.0);
            begin(0x8c2f, q); // Only read a boolean occlusion-query result.
            draw(4, 0, 3);
            end(0x8c2f);
            let mut value = 0;
            query(q, 0x8866, &mut value);
            let err = error();
            if err != 0 { return Err(format!("GPU sample query: GL {err:#x}")); }
            matches[i] = value != 0;
        }
        eprintln!("[streamcamera-fd-probe] in-guest SMPTE samples: {matches:?} (last is negative control)");
        if matches != [true, true, true, true, true, true, true, false] {
            return Err("SMPTE samples did not match".into());
        }
        Ok(())
    })();
    finish();
    if q != 0 { delete_queries(1, &q); }
    use_program(previous_program);
    bind(0x8d65, previous_external);
    active(previous_active);
    if texture != 0 { delete(1, &texture); }
    delete_program(program);
    delete_shader(vs);
    delete_shader(fs);
    color_mask(mask[0] as u8, mask[1] as u8, mask[2] as u8, mask[3] as u8);
    for (state, prev) in states { if prev != 0 { enable(state); } }
    result
}
