//! Opt-in, one-shot receiver for the SMPTE-bars StreamCamera fd diagnostic.
//! No guest graphics buffers are replaced and no pixels are read back.
use super::{open_host_gralloc, probe_noop_ref, ProbeNativeBase, ProbeNativeWindowBuffer};
use crate::{cast_fn, host_get_integer, sym_ptr, Host};
use libc::c_void;
use pengudroid_proto::{default_socket_path, Message, Role, PROTO_VERSION};
use pengudroid_socket::Connection;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Once;

pub(crate) unsafe fn maybe_run(host: &Host) {
    static RUN: Once = Once::new();
    let fixture = std::env::var_os("PENGUDROID_PROBE_STREAMCAMERA_RELAY");
    let direct = std::env::var_os("PENGUDROID_PROBE_STREAMCAMERA_FD");
    if fixture.is_none() && direct.is_none() {
        return;
    }
    RUN.call_once(|| {
        let result = if let Some(path) = fixture {
            run_relay(host, std::path::Path::new(&path))
        } else {
            run(host, std::path::Path::new(direct.as_ref().unwrap()))
        };
        eprintln!("[streamcamera-fd-probe] pid={} {result:?}", libc::getpid());
    });
}

unsafe fn run(host: &Host, path: &std::path::Path) -> Result<(), String> {
    let conn = pengudroid_socket::Connection::connect(path).map_err(|e| e.to_string())?;
    conn.set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    let (body, fds) = conn.recv_frame().map_err(|e| e.to_string())?;
    let fds: Vec<_> = fds.into_iter().map(|fd| OwnedFd::from_raw_fd(fd)).collect();
    import_and_sample(host, &body, &fds, None, true)?;
    conn.send_frame(b"GPU_DONE", &[]).map_err(|e| e.to_string())
}

/// The fixture has 48 all-progressive frames and alternating runs of 12
/// normal/mirrored SMPTE bars. Six black/white patches independently encode
/// the source frame number. Every access unit starts with an AUD.
unsafe fn run_relay(host: &Host, path: &std::path::Path) -> Result<(), String> {
    use std::io::Read;
    let mut bytes = vec![];
    std::fs::File::open(path)
        .map_err(|e| e.to_string())?
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 64 * 1024 {
        return Err("oversized relay fixture".into());
    }
    let mut nal = vec![];
    let mut i = 0;
    while i + 4 < bytes.len() {
        let len = if bytes[i..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if bytes[i..].starts_with(&[0, 0, 1]) {
            3
        } else {
            i += 1;
            continue;
        };
        nal.push((i, bytes[i + len] & 31));
        i += len + 1;
    }
    nal.push((bytes.len(), 0));
    let starts: Vec<_> = nal
        .iter()
        .filter_map(|(i, kind)| (*kind == 9).then_some(*i))
        .chain(std::iter::once(bytes.len()))
        .collect();
    let extra: Vec<_> = nal
        .windows(2)
        .take_while(|n| n[0].0 < starts.get(1).copied().unwrap_or(0))
        .filter(|n| matches!(n[0].1, 7 | 8))
        .flat_map(|n| bytes[n[0].0..n[1].0].iter().copied())
        .collect();
    if starts.len() != 49 || extra.is_empty() {
        return Err("unexpected relay fixture structure".into());
    }
    // A scratch daemon can be selected for this probe without moving the
    // guest's ordinary graphics, audio or Codec2 connections.
    let socket = std::env::var_os("PENGUDROID_PROBE_STREAMCAMERA_RELAY_SOCKET")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(default_socket_path);
    let trace_ready = std::env::var_os("PENGUDROID_PROBE_STREAMCAMERA_TRACE_READY");
    if trace_ready.is_some() && socket == default_socket_path() {
        return Err("trace sync requires a private relay endpoint".into());
    }
    let scratch = socket != default_socket_path();
    let conn = Connection::connect_endpoint(&socket).map_err(|e| e.to_string())?;
    conn.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let exchange = |msg: Message| -> Result<(Message, Vec<OwnedFd>), String> {
        conn.send_message(&msg, &[]).map_err(|e| e.to_string())?;
        let (body, fds) = conn.recv_frame().map_err(|e| e.to_string())?;
        let fds: Vec<_> = fds.into_iter().map(|fd| OwnedFd::from_raw_fd(fd)).collect();
        let msg = Message::from_body(&body).map_err(|e| e.to_string())?;
        Ok((msg, fds))
    };
    let (hello, fds) = exchange(Message::Hello {
        version: PROTO_VERSION,
        // A scratch daemon must not register the app for lifecycle teardown:
        // the launcher and scratch daemon live in different PID namespaces.
        role: if scratch { Role::Cli } else { Role::Guest },
        pid: std::process::id() as i32,
    })?;
    if !matches!(
        hello,
        Message::Welcome {
            version: PROTO_VERSION,
            ..
        }
    ) || !fds.is_empty()
    {
        return Err(format!("relay handshake: {hello:?}"));
    }
    let reply = |msg, kind| match exchange(msg)? {
        (reply, fds) if reply.kind() == kind && fds.is_empty() => Ok(()),
        (reply, _) => Err(format!("unexpected relay response: {reply:?}")),
    };
    use pengudroid_proto::MsgKind;
    let sample_source = std::env::var_os("PENGUDROID_PROBE_STREAMCAMERA_SOURCE").is_some();
    for generation in 0..2 {
        reply(
            Message::StreamCameraNativeOpen {
                width: 320,
                height: 192,
                fps: 25,
                extra: extra.clone(),
                sample_source,
            },
            MsgKind::VideoDecoderReady,
        )?;
        if generation == 0 {
            if let Some(ready) = trace_ready.as_ref() {
                let ready = std::path::Path::new(ready);
                let start = std::time::Instant::now();
                while !ready.is_file() {
                    if start.elapsed() >= std::time::Duration::from_secs(8) {
                        return Err("scratch relay trace did not become ready".into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
        let base = 1_000_000 + generation * 10_000_000;
        let mut previous = None;
        let mut seen = 0;
        let mut pts_mismatches = 0;
        let mut identities = std::collections::BTreeSet::new();
        let mut checked_pressure = false;
        let mut drained = false;
        for input in 0..=96 {
            let data = starts
                .get(input..input + 2)
                .map(|w| bytes[w[0]..w[1]].to_vec())
                .unwrap_or_default();
            let keyframe = !data.is_empty()
                && nal
                    .iter()
                    .any(|&(i, kind)| kind == 5 && (starts[input]..starts[input + 1]).contains(&i));
            let (response, fds) = exchange(Message::StreamCameraDecode {
                pts_us: base + input as u64 * 40_000,
                keyframe,
                eos: input == 48,
                data,
            })?;
            let Message::StreamCameraNativeFrame {
                frame,
                drained: eos,
            } = response
            else {
                return Err(format!("native decode: {response:?}"));
            };
            if let Some((id, pts, desc)) = frame {
                if id != seen + 1 || seen >= 48 {
                    return Err(format!(
                        "unexpected native release ID {id}, expected index={seen}"
                    ));
                }
                let expected_pts = base + seen * 40_000;
                if pts != expected_pts {
                    if pts_mismatches < 4 {
                        eprintln!("[streamcamera-fd-probe] generation {generation} frame {id}: vendor pts={pts}, expected {expected_pts}");
                    }
                    pts_mismatches += 1;
                }
                // Validate order from GPU-visible frame codes, not the vendor PTS.
                let fd_ids = import_and_sample(host, &desc, &fds, Some(seen), sample_source)
                    .map_err(|e| format!("generation {generation} frame {id}: {e}"))?;
                if trace_ready.is_some() {
                    // import_and_sample returns after glFinish, EGLImage
                    // destruction and destruction of the imported handle.
                    let mut ts = std::mem::zeroed::<libc::timespec>();
                    if libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) != 0 {
                        return Err("guest GPU completion clock unavailable".into());
                    }
                    let t_ns = ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64;
                    eprintln!("[streamcamera-fd-probe] GPU_COMPLETE generation={generation} id={id} pts={pts} t_ns={t_ns} fds={fd_ids:?}");
                }
                identities.insert(fd_ids);
                if let Some(old) = previous.replace(id) {
                    if !checked_pressure {
                        let (response, fds) = exchange(Message::StreamCameraDecode {
                            pts_us: 0,
                            keyframe: false,
                            eos: false,
                            data: vec![],
                        })?;
                        if !matches!(response, Message::Error { ref message, .. } if message.starts_with("release a StreamCamera"))
                            || !fds.is_empty()
                        {
                            return Err("native hold limit did not reject a third frame".into());
                        }
                    }
                    reply(Message::StreamCameraRelease { id: old }, MsgKind::Ack)?;
                    if !checked_pressure {
                        let (response, fds) = exchange(Message::StreamCameraRelease { id: old })?;
                        if !matches!(response, Message::Error { ref message, .. } if message.starts_with("unknown native"))
                            || !fds.is_empty()
                        {
                            return Err("duplicate release was not rejected".into());
                        }
                        checked_pressure = true;
                    }
                }
                seen += 1;
            } else if !fds.is_empty() {
                return Err("FDs on empty native response".into());
            }
            if eos {
                drained = true;
                break;
            }
            if input >= 48 && seen == 0 {
                return Err("no native output after EOS".into());
            }
        }
        if let Some(id) = previous {
            reply(Message::StreamCameraRelease { id }, MsgKind::Ack)?;
        }
        reply(Message::VideoDecoderClose, MsgKind::Ack)?;
        if seen != 48 || !drained || !checked_pressure || identities.len() >= seen as usize {
            return Err(format!("relay generation {generation} incomplete: {seen} frames, drained={drained}, distinct FD sets {}", identities.len()));
        }
        eprintln!("[streamcamera-fd-probe] relay generation {generation}: {seen} ordered frames verified on GPU, {} distinct FD sets, EOS, backpressure and duplicate release verified; vendor PTS mismatches={pts_mismatches}", identities.len());
        if pts_mismatches != 0 {
            return Err(format!(
                "relay generation {generation} had {pts_mismatches} mismatched PTS"
            ));
        }
    }
    Ok(())
}

unsafe fn import_and_sample(
    host: &Host,
    body: &[u8],
    fds: &[OwnedFd],
    index: Option<u64>,
    verbose: bool,
) -> Result<Vec<(u64, u64)>, String> {
    // Header fields: width, height, stride, HAL format, usage, then handle ints.
    if !(24..=24 + 256 * 4).contains(&body.len())
        || body.len() % 4 != 0
        || fds.is_empty()
        || fds.len() > 16
    {
        return Err("invalid fixture descriptor".into());
    }
    let word = |at| u32::from_le_bytes(body[at..at + 4].try_into().unwrap());
    let (width, height, stride, format) = (word(0), word(4), word(8), word(12));
    let usage = u64::from_le_bytes(body[16..24].try_into().unwrap());
    if width != 320 || height != 192 || stride < width || stride > 8192 {
        return Err("unexpected fixture dimensions".into());
    }
    let mut identities = Vec::new();
    for fd in fds {
        let mut st: libc::stat = std::mem::zeroed();
        if !crate::native_stat::fstat(fd.as_raw_fd(), &mut st) {
            return Err("bad received fd".into());
        }
        identities.push((st.st_dev, st.st_ino));
    }
    if verbose {
        eprintln!("[streamcamera-fd-probe] received {width}x{height} stride={stride} format={format:#x} fd identities={identities:?}");
    }
    let mut words = vec![12, fds.len() as i32, ((body.len() - 24) / 4) as i32];
    words.extend(fds.iter().map(AsRawFd::as_raw_fd));
    words.extend((24..body.len()).step_by(4).map(|i| word(i) as i32));

    let gralloc = open_host_gralloc(host);
    if gralloc.is_null() {
        return Err("no host gralloc".into());
    }
    type Import = unsafe extern "C" fn(*const c_void, *mut *mut c_void) -> i32;
    type Release = unsafe extern "C" fn(*mut c_void, i32) -> i32;
    let import = sym_ptr(gralloc, "hybris_gralloc_import_buffer")
        .and_then(cast_fn::<Import>)
        .ok_or("no gralloc import")?;
    let release = sym_ptr(gralloc, "hybris_gralloc_release")
        .and_then(cast_fn::<Release>)
        .ok_or("no gralloc release")?;
    // The .110 Hybris importer (mapper, or clone+retain) borrows the
    // raw handle and returns an independent handle owned by the caller.
    let mut imported = std::ptr::null_mut();
    let rc = import(words.as_ptr().cast(), &mut imported);
    if rc != 0 || imported.is_null() {
        return Err(format!("gralloc import failed: {rc}"));
    }
    // As in attach_gralloc_texture: keep this descriptor alive for late Mali dec_ref.
    let native = Box::leak(Box::new(ProbeNativeWindowBuffer {
        common: ProbeNativeBase {
            magic: i32::from_be_bytes(*b"_bfr"),
            version: size_of::<ProbeNativeWindowBuffer>() as i32,
            reserved: [std::ptr::null_mut(); 4],
            inc_ref: probe_noop_ref as *mut () as *mut c_void,
            dec_ref: probe_noop_ref as *mut () as *mut c_void,
        },
        width: width as i32,
        height: height as i32,
        stride: stride as i32,
        format: format as i32,
        usage_deprecated: 0,
        layer_count: 1,
        reserved: std::ptr::null_mut(),
        handle: imported,
        usage,
        reserved_proc: [std::ptr::null_mut(); 7],
    }));
    let result = (|| {
        let display = crate::eglGetCurrentDisplay();
        let create = host.create_image_khr.ok_or("no EGLImage creation")?;
        let destroy = host.destroy_image_khr.ok_or("no EGLImage destruction")?;
        let image = create(
            display,
            std::ptr::null_mut(),
            0x3140,
            (native as *mut ProbeNativeWindowBuffer).cast(),
            std::ptr::null(),
        );
        if image.is_null() {
            return Err(crate::host_error(host));
        }
        let result = check_samples(host, image, index, verbose);
        destroy(display, image);
        result
    })();
    let status = release(imported, 0);
    if status != 0 {
        return Err(format!("gralloc release: {status}"));
    }
    result.map(|()| identities)
}

unsafe fn check_samples(
    host: &Host,
    image: crate::EGLImageKHR,
    index: Option<u64>,
    verbose: bool,
) -> Result<(), String> {
    let get = host.get_proc_address.ok_or("no eglGetProcAddress")?;
    macro_rules! gl {
        ($name:literal, ($($arg:ty),*) $(-> $ret:ty)?) => {{
            type F = unsafe extern "C" fn($($arg),*) $(-> $ret)?;
            cast_fn::<F>(get(concat!("gl", $name, "\0").as_ptr().cast())).ok_or(concat!("missing gl", $name))?
        }};
    }
    let create_shader = gl!("CreateShader", (u32) -> u32);
    let source = gl!(
        "ShaderSource",
        (u32, i32, *const *const libc::c_char, *const i32)
    );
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
    let bind_image = host
        .gl_egl_image_target_texture_2d
        .ok_or("missing glEGLImageTargetTexture2DOES")?;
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
    let viewport = host.gl_viewport.ok_or("missing glViewport")?;
    let mut area = [0; 4];
    get_i(0x0ba2, area.as_mut_ptr());
    let states = [0x0c11, 0x0b71, 0x0b90, 0x0b44, 0x8c89].map(|state| (state, is_enabled(state)));
    let result = (|| {
        let vertex = c"#version 300 es\nvoid main(){ vec2 p=vec2((gl_VertexID << 1) & 2, gl_VertexID & 2); gl_Position=vec4(p*2.-1.,0.,1.); }";
        let fragment = c"#version 300 es\n#extension GL_OES_EGL_image_external_essl3 : require\nprecision mediump float; uniform samplerExternalOES image; uniform vec2 point; uniform vec3 expected; out vec4 result; void main(){ vec3 v=texture(image,point).rgb; if(any(greaterThan(abs(v-expected),vec3(.11)))) discard; result=vec4(v,1.); }";
        for (shader, src) in [(vs, vertex), (fs, fragment)] {
            source(shader, 1, &src.as_ptr(), std::ptr::null());
            compile(shader);
            let mut ok = 0;
            get_shader(shader, 0x8b81, &mut ok);
            if ok == 0 {
                return Err(format!("test shader compile failed ({shader})"));
            }
            attach(program, shader);
        }
        link(program);
        let mut linked = 0;
        get_program(program, 0x8b82, &mut linked);
        if linked == 0 {
            return Err("test shader link failed".into());
        }
        use_program(program);
        let a = uniform(program, c"point".as_ptr());
        let b = uniform(program, c"expected".as_ptr());
        let target = 0x8d65; // GL_TEXTURE_EXTERNAL_OES
        gen(1, &mut texture);
        bind(target, texture);
        bind_image(target, image);
        let err = error();
        if err != 0 {
            return Err(format!("external texture import: GL {err:#x}"));
        }
        for (key, value) in [
            (0x2800, 0x2601),
            (0x2801, 0x2601),
            (0x2802, 0x812f),
            (0x2803, 0x812f),
        ] {
            param(target, key, value);
        }
        color_mask(0, 0, 0, 0);
        viewport(0, 0, 1, 1);
        for (state, prev) in states {
            if prev != 0 {
                disable(state);
            }
        }
        gen_queries(1, &mut q);
        let bars = [
            [190, 190, 190],
            [192, 190, 0],
            [0, 190, 189],
            [0, 188, 0],
            [190, 0, 191],
            [191, 0, 0],
            [0, 0, 191],
            [0, 0, 0],
        ];
        let mut matches = [false; 8];
        let mirrored = index.is_some_and(|i| (i / 12) % 2 == 1);
        let sample = |x, y, [r, g, bval]: [u8; 3]| {
            point(a, x, y);
            colour(b, r as f32 / 255.0, g as f32 / 255.0, bval as f32 / 255.0);
            begin(0x8c2f, q); // Only read a boolean occlusion-query result.
            draw(4, 0, 3);
            end(0x8c2f);
            let mut value = 0;
            query(q, 0x8866, &mut value);
            let err = error();
            if err != 0 {
                return Err(format!("GPU sample query: GL {err:#x}"));
            }
            Ok(value != 0)
        };
        for (i, rgb) in bars.into_iter().enumerate() {
            let x = if i == 7 { 0 } else { i };
            let x = if mirrored { 6 - x } else { x };
            matches[i] = sample((x as f32 + 0.5) / 7.0, 0.25, rgb)?;
        }
        if verbose || matches != [true, true, true, true, true, true, true, false] {
            eprintln!("[streamcamera-fd-probe] in-guest SMPTE samples: {matches:?} (mirrored={mirrored}; last is negative control)");
        }
        if let Some(index) = index {
            let mut marker = 0;
            for bit in 0..6 {
                let x = (30 + bit * 50) as f32 / 320.0;
                match (sample(x, 0.9, [0; 3])?, sample(x, 0.9, [255; 3])?) {
                    (true, false) => {}
                    (false, true) => marker |= 1 << bit,
                    _ => return Err(format!("guest marker bit {bit} neither black nor white")),
                }
            }
            if verbose || marker != index + 1 {
                eprintln!(
                    "[streamcamera-fd-probe] guest after import: id={} marker={marker}",
                    index + 1
                );
            }
            if marker != index + 1 {
                return Err(format!("expected marker {}, got {marker}", index + 1));
            }
        }
        if matches != [true, true, true, true, true, true, true, false] {
            return Err("SMPTE samples did not match".into());
        }
        Ok(())
    })();
    finish();
    if q != 0 {
        delete_queries(1, &q);
    }
    use_program(previous_program);
    bind(0x8d65, previous_external);
    active(previous_active);
    if texture != 0 {
        delete(1, &texture);
    }
    delete_program(program);
    delete_shader(vs);
    delete_shader(fs);
    viewport(area[0], area[1], area[2], area[3]);
    color_mask(mask[0] as u8, mask[1] as u8, mask[2] as u8, mask[3] as u8);
    for (state, prev) in states {
        if prev != 0 {
            enable(state);
        }
    }
    result
}
