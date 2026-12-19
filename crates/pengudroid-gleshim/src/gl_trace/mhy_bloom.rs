//! Opt-in Genshin composition compatibility. Replace only the named bloom
//! sampler for the duration of a draw, leaving source textures, tone mapping
//! and the caller's GL state alone. Do not rely on program or texture names
//! being assigned the same numeric ID on another run.

use std::cell::RefCell;
use std::ffi::c_char;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Once, OnceLock};

use super::super::{Host, CURRENT_CONTEXT};

static GENERATION: AtomicUsize = AtomicUsize::new(0);
const MAX_PROGRAMS: usize = 256;

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !cfg!(target_arch = "arm") && crate::env_truthy("PENGUDROID_GI_DISABLE_BLOOM")
    })
}

pub(super) fn invalidate() {
    if enabled() {
        GENERATION.fetch_add(1, Relaxed);
    }
}

unsafe fn get(host: &Host, pname: u32) -> Option<i32> {
    let mut value = -1;
    host.gl_get_integerv?(pname, &mut value);
    (value >= 0).then_some(value)
}

struct Api {
    get_program: unsafe extern "C" fn(u32, u32, *mut i32),
    location: unsafe extern "C" fn(u32, *const c_char) -> i32,
    uniform: unsafe extern "C" fn(u32, u32, i32, *mut i32, *mut i32, *mut u32, *mut c_char),
    value: unsafe extern "C" fn(u32, i32, *mut i32),
}

impl Api {
    unsafe fn load(host: &Host) -> Option<Self> {
        let proc = host.get_proc_address?;
        macro_rules! function {
            ($name:expr) => {{
                let ptr = proc($name.as_ptr());
                if ptr.is_null() {
                    return None;
                }
                std::mem::transmute(ptr)
            }};
        }
        Some(Self {
            get_program: function!(c"glGetProgramiv"),
            location: function!(c"glGetUniformLocation"),
            uniform: function!(c"glGetActiveUniform"),
            value: function!(c"glGetUniformiv"),
        })
    }
}

#[derive(Clone, Copy)]
struct Plan {
    bloom: i32,
    others: [i32; 16],
    n: usize,
}

unsafe fn classify(api: &Api, program: u32) -> Option<Plan> {
    let mut linked = 0;
    (api.get_program)(program, 0x8b82, &mut linked);
    if linked != 1 {
        return None;
    }
    let bloom = (api.location)(program, c"_MHYBloomTex".as_ptr());
    // Limit this to the tested Genshin composition path, not video planes or
    // similarly named uniforms in unrelated apps/post-processing passes.
    if bloom < 0
        || (api.location)(program, c"_MainTex".as_ptr()) < 0
        || (api.location)(program, c"_SceneScaledBuffer".as_ptr()) < 0
    {
        return None;
    }
    let mut uniforms = 0;
    (api.get_program)(program, 0x8b86, &mut uniforms);
    if !(1..=256).contains(&uniforms) {
        return None;
    }
    let mut plan = Plan {
        bloom,
        others: [-1; 16],
        n: 0,
    };
    let mut bloom_type_ok = false;
    for i in 0..uniforms as u32 {
        let mut name = [0u8; 128];
        let (mut length, mut size, mut ty) = (0, 0, 0);
        (api.uniform)(
            program,
            i,
            name.len() as i32,
            &mut length,
            &mut size,
            &mut ty,
            name.as_mut_ptr().cast(),
        );
        if !super::draw_pass::is_sampler(ty) {
            continue;
        }
        if !(1..127).contains(&length) || size != 1 {
            return None;
        }
        let loc = (api.location)(program, name.as_ptr().cast());
        if loc < 0 {
            return None;
        }
        if loc == bloom {
            bloom_type_ok = ty == 0x8b5e; // sampler2D, not a cube, int or external sampler
        } else {
            *plan.others.get_mut(plan.n)? = loc;
            plan.n += 1;
        }
    }
    bloom_type_ok.then_some(plan)
}

#[derive(Default)]
struct Programs {
    context: usize,
    generation: usize,
    candidates: Vec<(u32, Option<Plan>)>,
}

thread_local! { static PROGRAMS: RefCell<Programs> = RefCell::new(Programs::default()); }

unsafe fn plan(api: &Api, context: usize, program: u32) -> Option<Plan> {
    PROGRAMS.with(|programs| {
        let mut cache = programs.try_borrow_mut().ok()?;
        let generation = GENERATION.load(Relaxed);
        if (cache.context, cache.generation) != (context, generation) {
            cache.candidates.clear();
            cache.context = context;
            cache.generation = generation;
        }
        if let Some((_, entry)) = cache.candidates.iter().find(|(id, _)| *id == program) {
            return *entry;
        }
        let found = classify(api, program);
        if cache.candidates.len() >= MAX_PROGRAMS {
            cache.candidates.clear();
        }
        cache.candidates.push((program, found));
        found
    })
}

pub(super) unsafe fn mask() -> Option<BlackTexture> {
    if !enabled() {
        return None;
    }
    let ctx = CURRENT_CONTEXT.with(|c| c.get());
    if ctx == 0 {
        return None;
    }
    let host = crate::host().ok()?;
    static API: OnceLock<Option<Api>> = OnceLock::new();
    let api = API.get_or_init(|| Api::load(host)).as_ref()?;
    let id = get(host, 0x8b8d)? as u32; // current program
    if id == 0 {
        return None;
    }
    let plan = plan(api, ctx, id)?;
    // The guest may change the sampler unit without changing the program.
    // A generous output buffer is safe even if it unexpectedly relinked.
    let mut value = [-1; 16];
    (api.value)(id, plan.bloom, value.as_mut_ptr());
    let unit = u32::try_from(value[0]).ok()?;
    for loc in &plan.others[..plan.n] {
        value[0] = -1;
        (api.value)(id, *loc, value.as_mut_ptr());
        if value[0] < 0 || value[0] as u32 == unit {
            return None;
        }
    }
    let mask = black_texture(host, unit)?;
    static REPORTED: Once = Once::new();
    REPORTED.call_once(|| {
        eprintln!(
            "[gi-bloom] disabled _MHYBloomTex composition sampler (program={id}, unit={unit})"
        )
    });
    Some(mask)
}

/// The temporary texture is used for one draw only. Keeping it local avoids
/// leaking or reusing a texture across EGL contexts/share groups and leaves
/// the source texture entirely untouched.
pub(in crate::gl_trace) struct BlackTexture {
    host: &'static Host,
    active: unsafe extern "C" fn(u32),
    unit: u32,
    previous: u32,
    pub(in crate::gl_trace) object: u32,
    pub(in crate::gl_trace) substitute: u32,
}

impl Drop for BlackTexture {
    fn drop(&mut self) {
        unsafe {
            (self.active)(self.unit);
            self.host.gl_bind_texture.unwrap()(0x0de1, self.object);
            (self.active)(self.previous);
            self.host.gl_delete_textures.unwrap()(1, &self.substitute);
        }
    }
}

pub(in crate::gl_trace) unsafe fn black_texture(
    host: &'static Host,
    unit: u32,
) -> Option<BlackTexture> {
    type Active = unsafe extern "C" fn(u32);
    let proc = host.get_proc_address?(c"glActiveTexture".as_ptr());
    if proc.is_null() {
        return None;
    }
    let active: Active = std::mem::transmute(proc);
    let previous = get(host, 0x84e0)? as u32;
    let max = get(host, 0x8b4d)? as u32;
    if unit >= max
        || ![0x88ef, 0x0cf2, 0x0cf3, 0x0cf4]
            .into_iter()
            .all(|p| get(host, p) == Some(0))
    {
        return None;
    }
    let gen = host.gl_gen_textures?;
    let bind = host.gl_bind_texture?;
    let image = host.gl_tex_image_2d?;
    let param = host.gl_tex_parameter_i?;
    host.gl_delete_textures?;
    let unit = 0x84c0 + unit;
    active(unit);
    let object = get(host, 0x8069).unwrap_or(0) as u32;
    if object == 0 {
        active(previous);
        return None;
    }
    let mut substitute = 0;
    gen(1, &mut substitute);
    if substitute == 0 {
        active(previous);
        return None;
    }
    bind(0x0de1, substitute);
    let zero = [0u8; 8];
    image(
        0x0de1,
        0,
        0x8058,
        1,
        1,
        0,
        0x1908,
        0x1401,
        zero.as_ptr().cast(),
    );
    // A guest sampler may override texture filtering. A 1x1 base image with
    // the max level fixed at zero remains complete for mipmapped samplers.
    param(0x0de1, 0x813d, 0);
    for pname in [0x2800, 0x2801] {
        param(0x0de1, pname, 0x2600);
    }
    active(previous);
    Some(BlackTexture {
        host,
        active,
        unit,
        previous,
        object,
        substitute,
    })
}
