//! On-demand trace of a few complete frames of a game title scene. Sample a
//! grid of colors before the game leaves each draw FBO; no raw pixels or
//! shader sources are written. Report the first observed draw's sampler
//! bindings and the last observed draw's program in each pass.

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;

use super::{
    get, pack_safe, samplers, EGLSurface, Host, SurfaceRec, CURRENT_CONTEXT, CURRENT_SURFACE,
};

mod material;
pub(in crate::gl_trace) mod resolve;

static FRAMES: AtomicUsize = AtomicUsize::new(0);
const MAX_FRAMES: usize = 3;
const MAX_PASSES: u32 = 36;
const READ: u32 = 0x8ca8;
const DRAW: u32 = 0x8ca9;
const COLOR: u32 = 0x8ce0;

fn trigger() -> Option<&'static PathBuf> {
    static TRIGGER: OnceLock<Option<PathBuf>> = OnceLock::new();
    TRIGGER
        .get_or_init(|| std::env::var_os("PENGUDROID_TRACE_GL_TITLE_TRIGGER").map(PathBuf::from))
        .as_ref()
}

#[derive(Default)]
struct Pass {
    fbo: i32,
    attachment: i32,
    samples: i32,
    viewport: [i32; 4],
    first: i32,
    last: i32,
    draws: u32,
    samplers: String,
}

struct Shot {
    n: usize,
    surface: usize,
    context: usize,
    window_fbo: i32,
    pass: u32,
    current: Option<Pass>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Shot>> = const { RefCell::new(None) };
}

pub(super) unsafe fn start(surface: EGLSurface, rec: &SurfaceRec, host: &Host) {
    let Some(path) = trigger() else { return };
    if FRAMES.load(Relaxed) >= MAX_FRAMES || !path.exists() {
        return;
    }
    let Some(version) = host.gl_get_string else {
        return;
    };
    let version = version(0x1f02);
    if version.is_null()
        || !std::ffi::CStr::from_ptr(version.cast())
            .to_bytes()
            .starts_with(b"OpenGL ES 3.")
    {
        return;
    }
    let Some(window_fbo) = get(host, 0x8ca6).filter(|n| *n > 0) else {
        return;
    };
    let n = FRAMES.fetch_add(1, Relaxed);
    if n >= MAX_FRAMES {
        return;
    }
    let context = CURRENT_CONTEXT.with(|c| c.get());
    ACTIVE.with(|active| {
        *active.borrow_mut() = Some(Shot {
            n,
            surface: surface as usize,
            context,
            window_fbo,
            pass: 0,
            current: None,
        })
    });
    eprintln!(
        "[gl-title] begin frame={n} ms={} surface={} control={} egl={} window_fbo={window_fbo}",
        crate::input_trace_now_ms(),
        rec.surface_id,
        rec.surface_view.map_or(0, |v| v.control),
        rec.presenter_serial
    );
}

unsafe fn attachment(host: &Host, target: u32, kind: u32) -> Option<i32> {
    type Get = unsafe extern "C" fn(u32, u32, u32, *mut i32);
    let p = host.get_proc_address?(c"glGetFramebufferAttachmentParameteriv".as_ptr());
    if p.is_null() {
        return None;
    }
    let get: Get = std::mem::transmute(p);
    let mut value = -1;
    get(target, COLOR, kind, &mut value);
    (value != -1).then_some(value)
}

impl Shot {
    fn current(&self) -> bool {
        CURRENT_SURFACE.with(|c| c.get()) == self.surface
            && CURRENT_CONTEXT.with(|c| c.get()) == self.context
    }
}

/// Record entry to a draw pass before any draws in it (bind-only churn with no
/// draws is ignored). Calls to the host driver do not come back through here.
pub(super) unsafe fn draw() {
    if trigger().is_none() {
        return;
    }
    ACTIVE.with(|state| {
        let Ok(mut state) = state.try_borrow_mut() else {
            return;
        };
        let Some(shot) = state
            .as_mut()
            .filter(|s| s.current() && s.pass < MAX_PASSES)
        else {
            return;
        };
        let Ok(host) = crate::host() else { return };
        let Some(fbo) = get(host, 0x8ca6).filter(|id| *id != 0) else {
            return;
        };
        let program = get(host, 0x8b8d).unwrap_or(0);
        if let Some(pass) = shot.current.as_mut().filter(|p| p.fbo == fbo) {
            pass.last = program;
            pass.draws += 1;
            return;
        }
        // If a nonwrapped driver path changed the target, don't read stale
        // attachments under an assumption that they are still attached.
        let mut viewport = [0; 4];
        if let Some(get) = host.gl_get_integerv {
            get(0x0ba2, viewport.as_mut_ptr());
        }
        let object = match attachment(host, DRAW, 0x8cd0) {
            // OBJECT_TYPE
            Some(0x1702) | Some(0x8d41) => attachment(host, DRAW, 0x8cd1).unwrap_or(0),
            _ => 0,
        };
        let samplers = samplers(host, program as u32, true);
        if shot.n == 0 && shot.pass < 4 && material::enabled() && samplers.contains("_BumpMap@") {
            if let Some(dir) = trigger().and_then(|p| p.parent()) {
                material::trace(host, &samplers, shot.n, program, dir);
            }
        }
        shot.current = Some(Pass {
            fbo,
            attachment: object,
            samples: get(host, 0x80a9).unwrap_or(-1),
            viewport,
            first: program,
            last: program,
            draws: 1,
            samplers,
        });
        if shot.n == 0 && shot.pass == 6 && material::enabled() {
            if let Some(pass) = &shot.current {
                log_light(host, pass, "before", "entry");
            }
        }
    });
}

pub(super) unsafe fn after_draw(call: &str) {
    resolve::event("draw", &[]);
    if trigger().is_none() || !material::enabled() {
        return;
    }
    ACTIVE.with(|state| {
        let Ok(state) = state.try_borrow() else {
            return;
        };
        let Some(shot) = state.as_ref().filter(|s| s.n == 0 && s.current()) else {
            return;
        };
        let Some(pass) = shot.current.as_ref().filter(|p| p.draws <= 12) else {
            return;
        };
        if matches!(shot.pass, 2 | 3 | 6) {
            if let Ok(host) = crate::host() {
                log_light(host, pass, "after", call);
            }
        }
    });
}

unsafe fn log_light(host: &Host, pass: &Pass, phase: &str, call: &str) {
    let input = samplers(host, pass.last as u32, true);
    let draw0 = get(host, 0x8825).unwrap_or(-1);
    let draw1 = get(host, 0x8826).unwrap_or(-1);
    let stats = sample(host, pass)
        .map(|(_, _, s)| {
            format!(
                "n={} white={} unity={} max={:.4} mean={:.4}",
                s.n,
                s.white,
                s.unity,
                s.peak,
                s.sum / s.n.max(1) as f32
            )
        })
        .unwrap_or_else(|| "na".into());
    let mut flags = [false; 4];
    if let Some(proc) = host.get_proc_address {
        let addr = proc(c"glIsEnabled".as_ptr());
        if !addr.is_null() {
            let is_enabled: unsafe extern "C" fn(u32) -> u8 = std::mem::transmute(addr);
            flags = [0x0b71, 0x0b90, 0x0be2, 0x0c11].map(|p| is_enabled(p) != 0);
        }
    }
    eprintln!("[gl-light] {phase} fbo={} output={} draw={} program={} call={call} buffers={draw0:x},{draw1:x} depth={} stencil={} blend={} scissor={} stats={stats} inputs={input}",pass.fbo,pass.attachment,pass.draws,pass.last,flags[0],flags[1],flags[2],flags[3]);
}

pub(in crate::gl_trace) unsafe fn clear_call(call: &str, mask: u32, index: i32, value: *const f32) {
    resolve::event("clear", &[mask]);
    if trigger().is_none() || !material::enabled() {
        return;
    }
    ACTIVE.with(|state| {
        let Ok(state) = state.try_borrow() else { return };
        let Some(shot) = state.as_ref().filter(|s| s.n==0 && s.current() && s.pass<10) else { return };
        if let Ok(host) = crate::host() {
            let fbo = get(host,0x8ca6).unwrap_or(-1);
            if (0..=2).contains(&fbo) { return }
            let mut color = [0.;4];
            let rgba = if call == "glClearBufferfv" && mask == 0x1800 && !value.is_null() {
                Some(value.cast::<[f32;4]>().read_unaligned())
            } else { None }.or_else(|| {
                if call != "glClear" || mask & 0x4000 == 0 { return None }
                let ptr = host.get_proc_address?(c"glGetFloatv".as_ptr());
                if ptr.is_null() { return None }
                let get: unsafe extern "C" fn(u32,*mut f32) = std::mem::transmute(ptr);
                get(0x0c22,color.as_mut_ptr());
                Some(color)
            });
            eprintln!("[gl-light] clear phase={} fbo={fbo} call={call} mask={mask:x} index={index} rgba={rgba:?}",shot.pass);
        }
    });
}

/// One-frame A/B control. Substitute black only for the bloom sampler of
/// the composition draw, then restore the binding before the app continues.
/// Nothing is written to app settings, textures, or shader sources.
pub(super) unsafe fn mute_bloom() -> Option<super::super::mhy_bloom::BlackTexture> {
    static ON: OnceLock<bool> = OnceLock::new();
    if trigger().is_none()
        || !*ON.get_or_init(|| crate::env_truthy("PENGUDROID_TRACE_GL_TITLE_MUTE_BLOOM"))
    {
        return None;
    }
    let (frame, fbo, unit) = ACTIVE.with(|state| {
        let state = state.try_borrow().ok()?;
        let shot = state.as_ref().filter(|s| s.n == 1 && s.current())?;
        let pass = shot
            .current
            .as_ref()
            .filter(|p| p.draws == 1 && p.fbo != shot.window_fbo)?;
        if !pass.samplers.contains("_SceneScaledBuffer@") || !pass.samplers.contains("_MainTex@") {
            return None;
        }
        let unit: u32 = pass
            .samplers
            .split(',')
            .find_map(|s| s.strip_prefix("_MHYBloomTex@"))?
            .split(':')
            .next()?
            .parse()
            .ok()?;
        let matching = pass
            .samplers
            .split(',')
            .filter(|s| {
                s.split_once('@')
                    .and_then(|(_, tail)| tail.split(':').next())
                    .and_then(|v| v.parse::<u32>().ok())
                    == Some(unit)
            })
            .count();
        (matching == 1).then_some((shot.n, pass.fbo, unit))
    })?;
    let mask = super::super::mhy_bloom::black_texture(crate::host().ok()?, unit)?;
    eprintln!(
        "[gl-title] bloom-muted frame={frame} fbo={fbo} unit={unit} source={}",
        mask.object
    );
    Some(mask)
}

pub(super) unsafe fn before_bind(host: &Host, target: u32) {
    if !matches!(target, DRAW | 0x8d40) || trigger().is_none() {
        return;
    }
    finish_pass(host, None);
}

pub(super) unsafe fn finish_swap(surface: EGLSurface, host: &Host) {
    if trigger().is_none() {
        return;
    }
    finish_pass(host, Some(surface as usize));
}

unsafe fn finish_pass(host: &Host, final_surface: Option<usize>) {
    ACTIVE.with(|state| {
        let Ok(mut state) = state.try_borrow_mut() else { return };
        let Some(shot) = state.as_mut().filter(|s| s.current() && final_surface.is_none_or(|key| key==s.surface)) else { return };
        if let Some(pass) = shot.current.take().filter(|_| shot.pass < MAX_PASSES) {
            shot.pass += 1;
            if shot.n == 0 && material::enabled() && shot.window_fbo != pass.fbo
                && matches!(shot.pass, 2 | 7 | 9 | 19) {
                if let Some(dir) = trigger().and_then(|p| p.parent()) {
                    thumbnails(host, &pass, shot.pass, dir);
                }
            }
            let observed = sample(host, &pass);
            if resolve::enabled() && shot.pass == 7 {
                if let Some((_,_,s)) = &observed {
                    eprintln!("[gl-origin] hdr frame={} fbo={} total={} unity={} marked={}",shot.n,pass.fbo,s.n,s.unity,s.marked);
                }
            }
            let stats = observed.map_or_else(|| "na".into(), |(fmt, kind, stats)| format!(
                "format:{fmt:x},type:{kind:x},n:{},canclip:{},white:{},over1:{},maxluma:{:.3},meanluma:{:.3}",
                stats.n, stats.near_clip, stats.white, stats.over, stats.peak, stats.sum / stats.n.max(1) as f32));
            eprintln!("[gl-title] pass frame={} step={} fbo={} output={} samples={} win={} viewport={:?} first={} last={} draws={} stats={} inputs={}",
                shot.n, shot.pass, pass.fbo, pass.attachment, pass.samples, u8::from(shot.window_fbo==pass.fbo),
                pass.viewport,pass.first,pass.last,pass.draws,stats,pass.samplers);
        }
        if final_surface.is_some() {
            eprintln!("[gl-title] end frame={} passes={}",shot.n,shot.pass);
            *state = None;
        }
    });
}

#[derive(Default)]
struct Stats {
    n: u32,
    near_clip: u32,
    white: u32,
    unity: u32,
    marked: u32,
    over: u32,
    peak: f32,
    sum: f32,
}

impl Stats {
    fn add(&mut self, rgb: [f32; 3]) {
        if !rgb.iter().all(|v| v.is_finite()) {
            return;
        }
        self.n += 1;
        self.near_clip += u32::from(rgb.iter().any(|&v| v >= 248. / 255.));
        self.white += u32::from(rgb.iter().all(|&v| v >= 248. / 255.));
        self.over += u32::from(rgb.iter().all(|&v| v > 1.01));
        self.unity += u32::from(rgb == [1.; 3]);
        self.marked += u32::from(rgb == [0.125, 0.5, 0.25]);
        let y = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
        self.peak = self.peak.max(y);
        self.sum += y;
    }
}

fn half(bits: u16) -> f32 {
    let exp = (bits >> 10) & 31;
    let val = (bits & 1023) as f32;
    let s = if bits & 0x8000 != 0 { -1. } else { 1. };
    match exp {
        0 => s * val * (1. / 16_777_216.),
        31 if val == 0. => s * f32::INFINITY,
        31 => f32::NAN,
        _ => s * (1. + val / 1024.) * 2f32.powi(i32::from(exp) - 15),
    }
}

// GL_UNSIGNED_INT_10F_11F_11F_REV stores unsigned floats with five
// exponent bits and six (R/G) or five (B) mantissa bits.
fn unpack_r11(packed: u32) -> [f32; 3] {
    fn unsigned_float(bits: u32, mantissa: i32) -> f32 {
        let exp = bits >> mantissa;
        let frac = (bits & ((1 << mantissa) - 1)) as f32 * 2f32.powi(-mantissa);
        match exp {
            0 => frac * 2f32.powi(-14),
            31 if frac == 0. => f32::INFINITY,
            31 => f32::NAN,
            _ => (1. + frac) * 2f32.powi(exp as i32 - 15),
        }
    }
    [
        unsigned_float(packed & 0x7ff, 6),
        unsigned_float((packed >> 11) & 0x7ff, 6),
        unsigned_float(packed >> 22, 5),
    ]
}

// FBOs belonging to the scene alone; never the window/login/video surface.
// Save only small previews during the explicit material trace, then remove
// the device copies. For the HDR preview show an unclipped (x0.5) version.
unsafe fn thumbnails(host: &Host, pass: &Pass, step: u32, dir: &std::path::Path) -> Option<()> {
    let [x, y, w, h] = pass.viewport;
    if pass.samples != 0
        || get(host, 0x8ca6) != Some(pass.fbo)
        || !pack_safe(host)
        || x != 0
        || y != 0
        || !(128..=1024).contains(&w)
        || !(64..=768).contains(&h)
    {
        return None;
    }
    let bind = host.gl_bind_framebuffer?;
    let check = host.gl_check_framebuffer_status?;
    let read = host.gl_read_pixels?;
    let addr = host.get_proc_address?(c"glReadBuffer".as_ptr());
    if addr.is_null() {
        return None;
    }
    let select: unsafe extern "C" fn(u32) = std::mem::transmute(addr);
    let previous = get(host, 0x8caa)?;
    bind(READ, pass.fbo as u32);
    if let Some(restore) = get(host, 0x0c02) {
        let count = get(host, 0x8cdf).unwrap_or(1).clamp(0, 4) as u32;
        for n in 0..count {
            let att = COLOR + n;
            // Query each color attachment independently (the helper below
            // normally assumes COLOR_ATTACHMENT0).
            let Some(proc) = host.get_proc_address else {
                break;
            };
            let ptr = proc(c"glGetFramebufferAttachmentParameteriv".as_ptr());
            if ptr.is_null() {
                break;
            }
            let info: unsafe extern "C" fn(u32, u32, u32, *mut i32) = std::mem::transmute(ptr);
            let (mut object, mut ty) = (0, 0);
            info(READ, att, 0x8cd0, &mut ty);
            if !matches!(ty, 0x1702 | 0x8d41) {
                continue;
            }
            info(READ, att, 0x8cd1, &mut object);
            select(att);
            if check(READ) != 0x8cd5 {
                continue;
            }
            let fmt = get(host, 0x8b9b).unwrap_or(0);
            let kind = get(host, 0x8b9a).unwrap_or(0);
            if !matches!(
                (fmt, kind),
                (0x1908 | 0x80e1, 0x1401) | (0x1907, 0x8c3b) | (0x1908, 0x8368)
            ) {
                continue;
            }
            let mut px = vec![0u32; (w * h) as usize];
            read(0, 0, w, h, fmt as u32, kind as u32, px.as_mut_ptr().cast());
            let (tw, th) = (180, 108);
            let mut ppm = format!("P6\n{tw} {th}\n255\n").into_bytes();
            for i in (0..th).rev() {
                for j in 0..tw {
                    let p = px[((i * h / th) * w + j * w / tw) as usize];
                    let rgb = match (fmt, kind) {
                        (0x80e1, 0x1401) => {
                            let [b, g, r, _] = p.to_ne_bytes();
                            [r, g, b]
                        }
                        (_, 0x1401) => {
                            let [r, g, b, _] = p.to_ne_bytes();
                            [r, g, b]
                        }
                        (_, 0x8c3b) => unpack_r11(p).map(|v| (v * 127.5).clamp(0., 255.) as u8),
                        _ => [0, 10, 20]
                            .map(|s| ((p >> s) & 1023u32) as u32)
                            .map(|v| ((v * 255) / 1023) as u8),
                    };
                    ppm.extend_from_slice(&rgb);
                }
            }
            let file = format!("pass-{step}-color-{n}.ppm");
            if std::fs::write(dir.join(&file), ppm).is_ok() {
                eprintln!("[gl-material] target step={step} color={n} texture={object} format={fmt:x} type={kind:x}");
            }
        }
        select(restore as u32);
    }
    bind(READ, previous as u32);
    Some(())
}

unsafe fn sample(host: &Host, pass: &Pass) -> Option<(i32, i32, Stats)> {
    let [x, y, w, h] = pass.viewport;
    if pass.samples != 0
        || pass.attachment == 0
        || get(host, 0x8ca6) != Some(pass.fbo)
        || w < 32
        || h < 32
        || x < 0
        || y < 0
        || !pack_safe(host)
    {
        return None;
    }
    let bind = host.gl_bind_framebuffer?;
    let previous = get(host, 0x8caa)?;
    let check = host.gl_check_framebuffer_status?;
    bind(READ, pass.fbo as u32);
    let observed = (|| {
        if check(READ) != 0x8cd5 || get(host, 0x0c02) != Some(COLOR as i32) {
            return None;
        }
        let fmt = get(host, 0x8b9b)?; // GL_IMPLEMENTATION_COLOR_READ_FORMAT
        let kind = get(host, 0x8b9a)?; // GL_IMPLEMENTATION_COLOR_READ_TYPE
        if !matches!(
            (fmt, kind),
            (0x1907 | 0x1908, 0x1401 | 0x1406 | 0x140b)
                | (0x80e1, 0x1401)
                | (0x1907, 0x8c3b)
                | (0x1908, 0x8368)
        ) {
            eprintln!(
                "[gl-title] unsupported fbo={} output={} format={fmt:x} type={kind:x}",
                pass.fbo, pass.attachment
            );
            return None;
        }
        let read = host.gl_read_pixels?;
        let mut stats = Stats::default();
        for b in [1, 3, 5, 7, 9] {
            for a in [1, 3, 5, 7, 9] {
                let mut data = [u32::MAX; 4];
                read(
                    x + w * a / 10,
                    y + h * b / 10,
                    1,
                    1,
                    fmt as u32,
                    kind as u32,
                    data.as_mut_ptr().cast::<c_void>(),
                );
                let rgb = match kind {
                    0x8c3b => unpack_r11(data[0]),
                    0x8368 => {
                        [0, 10, 20].map(|shift| (((data[0] >> shift) & 1023u32) as f32) / 1023.)
                    }
                    0x1406 => [0, 1, 2].map(|i| f32::from_bits(data[i])),
                    0x140b => [
                        half(data[0] as u16),
                        half((data[0] >> 16) as u16),
                        half(data[1] as u16),
                    ],
                    0x1401 => {
                        let [r, g, b, _] = data[0].to_ne_bytes();
                        (if fmt == 0x80e1 { [b, g, r] } else { [r, g, b] })
                            .map(|p| f32::from(p) / 255.)
                    }
                    _ => return None,
                };
                stats.add(rgb);
            }
        }
        Some((fmt, kind, stats))
    })();
    bind(READ, previous as u32);
    observed
}

#[cfg(test)]
pub(super) unsafe fn verify_live_targets(host: &Host, window: i32) {
    assert_eq!(get(host, 0x8caa), Some(window));
    let mut t = Pass {
        fbo: window,
        attachment: attachment(host, DRAW, 0x8cd1).unwrap(),
        viewport: [0, 0, 640, 480],
        ..Pass::default()
    };
    let (_, _, lit) = sample(host, &t).expect("live window FBO sample");
    assert_eq!((lit.n, lit.white, lit.over), (25, 25, 0));
    material::verify(host, 2);

    let mut tex = 0;
    let mut hdr = 0;
    host.gl_gen_textures.unwrap()(1, &mut tex);
    host.gl_bind_texture.unwrap()(0x0de1, tex);
    let hdr_pixels = vec![[0x4000u16; 4]; 64 * 64]; // four half-floats of value 2
    host.gl_tex_image_2d.unwrap()(
        0x0de1,
        0,
        0x881a,
        64,
        64,
        0,
        0x1908,
        0x140b,
        hdr_pixels.as_ptr().cast(),
    );
    host.gl_gen_framebuffers.unwrap()(1, &mut hdr);
    host.gl_bind_framebuffer.unwrap()(DRAW, hdr);
    host.gl_framebuffer_texture_2d.unwrap()(DRAW, COLOR, 0x0de1, tex, 0);
    if host.gl_check_framebuffer_status.unwrap()(DRAW) == 0x8cd5 {
        t.fbo = hdr as i32;
        t.attachment = tex as i32;
        t.viewport = [0, 0, 64, 64];
        let (_, ty, lit) = sample(host, &t).expect("live float FBO sample");
        assert!(matches!(ty, 0x1406 | 0x140b));
        assert_eq!((lit.n, lit.white, lit.over), (25, 25, 25));
        assert!((lit.peak - 2.).abs() < 0.001);
        if resolve::enabled() && crate::env_truthy("PENGUDROID_TRACE_GL_CLEAR_MARKER") {
            let mut aux = 0;
            host.gl_gen_textures.unwrap()(1, &mut aux);
            host.gl_bind_texture.unwrap()(0x0de1, aux);
            host.gl_tex_image_2d.unwrap()(
                0x0de1,
                0,
                0x881a,
                64,
                64,
                0,
                0x1908,
                0x140b,
                std::ptr::null(),
            );
            host.gl_framebuffer_texture_2d.unwrap()(DRAW, COLOR + 1, 0x0de1, aux, 0);
            let buffers: unsafe extern "C" fn(i32, *const u32) =
                std::mem::transmute(host.get_proc_address.unwrap()(c"glDrawBuffers".as_ptr()));
            buffers(2, [COLOR, COLOR + 1].as_ptr());
            assert_eq!(host.gl_check_framebuffer_status.unwrap()(DRAW), 0x8cd5);
            let mut original = [0.; 4];
            host.gl_get_floatv.unwrap()(0x0c22, original.as_mut_ptr());
            let old = ACTIVE.with(|s| s.take());
            for n in 0..3 {
                ACTIVE.with(|s| {
                    s.replace(Some(Shot {
                        n,
                        surface: CURRENT_SURFACE.with(|c| c.get()),
                        context: CURRENT_CONTEXT.with(|c| c.get()),
                        window_fbo: window,
                        pass: 6,
                        current: None,
                    }))
                });
                crate::glClearColor(1., 1., 1., 1.);
                crate::glClear(0x4000);
                let mut color = [0.; 4];
                host.gl_get_floatv.unwrap()(0x0c22, color.as_mut_ptr());
                assert_eq!(color, [1.; 4]);
                let (_, _, s) = sample(host, &t).unwrap();
                assert_eq!((s.unity, s.marked), if n == 1 { (0, 25) } else { (25, 0) });
            }
            ACTIVE.with(|s| s.replace(old));
            crate::glClearColor(original[0], original[1], original[2], original[3]);
            host.gl_delete_textures.unwrap()(1, &aux);
        }
        assert_eq!(get(host, 0x8ca6), Some(hdr as i32));
        assert_eq!(get(host, 0x8caa), Some(window));
    }
    host.gl_bind_framebuffer.unwrap()(DRAW, window as u32);
    host.gl_delete_framebuffers.unwrap()(1, &hdr);
    host.gl_delete_textures.unwrap()(1, &tex);
}

#[cfg(test)]
pub(super) unsafe fn verify_live_bloom_guard(host: &Host, window: i32, texture: u32) {
    if trigger().is_none() || !crate::env_truthy("PENGUDROID_TRACE_GL_TITLE_MUTE_BLOOM") {
        return;
    }
    let previous = get(host, 0x84e0).unwrap();
    let active = super::Gl::load(host).unwrap().active;
    let old = ACTIVE.with(|s| {
        s.replace(Some(Shot {
            n: 1,
            surface: CURRENT_SURFACE.with(|c| c.get()),
            context: CURRENT_CONTEXT.with(|c| c.get()),
            window_fbo: window,
            pass: 0,
            current: Some(Pass {
                fbo: window + 1,
                draws: 1,
                samplers: format!("_MainTex@0:1,_MHYBloomTex@2:{texture},_SceneScaledBuffer@3:4"),
                ..Pass::default()
            }),
        }))
    });
    let muted = mute_bloom().expect("isolated bloom sampler substitution");
    assert_eq!(get(host, 0x84e0), Some(previous));
    active(0x84c2);
    assert_eq!(get(host, 0x8069), Some(muted.substitute as i32));
    assert_ne!(muted.substitute, texture);
    active(previous as u32);
    drop(muted);
    assert_eq!(get(host, 0x84e0), Some(previous));
    active(0x84c2);
    assert_eq!(get(host, 0x8069), Some(texture as i32));
    active(previous as u32);
    ACTIVE.with(|s| {
        s.replace(old);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_stats_distinguish_ldr_white_from_hdr_highlights() {
        assert_eq!(half(0x3c00), 1.);
        assert_eq!(half(0x4000), 2.);
        assert_eq!(half(0xbc00), -1.);
        assert_eq!(
            unpack_r11((15 << 6) | ((16 << 6) << 11) | ((14 << 5) << 22)),
            [1., 2., 0.5]
        );
        let mut s = Stats::default();
        s.add([1., 1., 1.]);
        s.add([2., 2., 2.]);
        s.add([0.3, 1., 0.2]);
        assert_eq!(
            (s.n, s.near_clip, s.white, s.over, s.peak),
            (3, 3, 2, 1, 2.)
        );
    }
}
