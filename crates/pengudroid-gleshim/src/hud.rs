//! MangoHud-style in-frame performance and touch diagnostics.
//!
//! Every rectangle of the card (backdrop, glyph pixels, frametime bars) is
//! submitted in one `glDrawArrays(GL_TRIANGLES)` through a private shader
//! program, vertex array and streaming buffer. The first implementation
//! issued one scissored `glClear` per glyph pixel instead, about 340 per
//! frame. On the Dialog-S (Mali-G68) each of those clears splits the guest's
//! render pass, which cost roughly 5 ms of GPU time per frame and lowered MAX
//! from 58 to 46 FPS *because the meter was switched on*. A meter must not
//! change what it measures.
//!
//! The batched draw queries every piece of GL state it touches and restores
//! it afterwards, so HWUI's program, VAO, buffer binding, viewport, scissor,
//! masks and enabled tests are untouched. Contexts without GLES 3 (no vertex
//! array objects) or a driver that rejects the tiny program keep the
//! historical clear path, which `PENGUDROID_HUD_CLEAR=1` also selects
//! explicitly for side-by-side comparison.

use std::ffi::{c_char, c_int, c_void, CString};
use std::sync::{Mutex, OnceLock};

use super::{
    cast_fn, context_info, env_truthy, host_get_integer, input_trace_now_ms, sym_ptr, EGLSurface,
    Host, SurfaceRec, TouchDebugState, CURRENT_CONTEXT, TOUCH_DEBUG_STATE,
};

const GL_TRIANGLES: u32 = 0x0004;
const GL_ARRAY_BUFFER: u32 = 0x8892;
const GL_STREAM_DRAW: u32 = 0x88E0;
const GL_FLOAT: u32 = 0x1406;
const GL_VERTEX_SHADER: u32 = 0x8B31;
const GL_FRAGMENT_SHADER: u32 = 0x8B30;
const GL_COMPILE_STATUS: u32 = 0x8B81;
const GL_LINK_STATUS: u32 = 0x8B82;
const GL_MAJOR_VERSION: u32 = 0x821B;
const GL_CURRENT_PROGRAM: u32 = 0x8B8D;
const GL_VERTEX_ARRAY_BINDING: u32 = 0x85B5;
const GL_ARRAY_BUFFER_BINDING: u32 = 0x8962;
const GL_VIEWPORT: u32 = 0x0BA2;
const GL_SCISSOR_BOX: u32 = 0x0C10;
const GL_COLOR_WRITEMASK: u32 = 0x0C23;

/// Tests that could discard or alter the rectangles. They are disabled for
/// the batched draw and re-enabled afterwards only where they were on.
const TOGGLED_TESTS: [u32; 8] = [
    0x0C11, // GL_SCISSOR_TEST
    0x0BE2, // GL_BLEND
    0x0B71, // GL_DEPTH_TEST
    0x0B90, // GL_STENCIL_TEST
    0x0B44, // GL_CULL_FACE
    0x8C1B, // GL_RASTERIZER_DISCARD
    0x809E, // GL_SAMPLE_ALPHA_TO_COVERAGE
    0x80A0, // GL_SAMPLE_COVERAGE
];

pub(super) fn mangohud_config_value(key: &str) -> Option<String> {
    let raw = std::env::var("MANGOHUD_CONFIG").ok()?;
    for item in raw.split(',') {
        let item = item.trim();
        if item == key {
            return Some(String::new());
        }
        if let Some((k, v)) = item.split_once('=') {
            if k.trim() == key {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

pub(super) fn mangohud_enabled() -> bool {
    if mangohud_config_value("no_display").is_some() {
        return false;
    }
    env_truthy("PENGUDROID_FPS_METER")
        || env_truthy("MANGOHUD")
        || std::env::var_os("MANGOHUD_CONFIG").is_some_and(|v| !v.is_empty())
}

struct MangoHudStats {
    last_frame: std::time::Instant,
    window_start: std::time::Instant,
    frames: u32,
    fps: f32,
    last_ms: f32,
    history: [f32; 24],
    cursor: usize,
}

fn record_mangohud_sample(surface: usize) -> (u32, f32, [f32; 24], usize) {
    use std::time::Instant;
    static STATS: OnceLock<Mutex<std::collections::HashMap<usize, MangoHudStats>>> =
        OnceLock::new();
    let now = Instant::now();
    let mut map = STATS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() > 64 {
        map.clear();
    }
    let entry = map.entry(surface).or_insert_with(|| MangoHudStats {
        last_frame: now,
        window_start: now,
        frames: 0,
        fps: 60.0,
        last_ms: 16.7,
        history: [16.7; 24],
        cursor: 0,
    });
    let dt_ms = (now.duration_since(entry.last_frame).as_secs_f32() * 1000.0).clamp(0.1, 250.0);
    entry.last_frame = now;
    entry.last_ms = dt_ms;
    entry.history[entry.cursor] = dt_ms;
    entry.cursor = (entry.cursor + 1) % entry.history.len();
    entry.frames += 1;
    let elapsed = now.duration_since(entry.window_start).as_secs_f32();
    if elapsed >= 0.5 {
        entry.fps = entry.frames as f32 / elapsed;
        entry.frames = 0;
        entry.window_start = now;
    } else if entry.fps <= 0.0 {
        entry.fps = 1000.0 / dt_ms;
    }
    (
        entry.fps.round().clamp(0.0, 9999.0) as u32,
        entry.last_ms,
        entry.history,
        entry.cursor,
    )
}

/// 3x5 glyph rows, most significant bit = leftmost pixel.
pub(super) fn glyph_3x5(ch: char) -> [u8; 5] {
    match ch.to_ascii_uppercase() {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        'A' => [0b010, 0b101, 0b111, 0b101, 0b101],
        'D' => [0b110, 0b101, 0b101, 0b101, 0b110],
        'E' => [0b111, 0b100, 0b110, 0b100, 0b111],
        'F' => [0b111, 0b100, 0b110, 0b100, 0b100],
        'G' => [0b111, 0b100, 0b101, 0b101, 0b111],
        'H' => [0b101, 0b101, 0b111, 0b101, 0b101],
        'M' => [0b101, 0b111, 0b111, 0b101, 0b101],
        'N' => [0b111, 0b101, 0b101, 0b101, 0b101],
        'O' => [0b111, 0b101, 0b101, 0b101, 0b111],
        'P' => [0b111, 0b101, 0b111, 0b100, 0b100],
        'S' => [0b111, 0b100, 0b111, 0b001, 0b111],
        'U' => [0b101, 0b101, 0b101, 0b101, 0b111],
        '.' => [0b000, 0b000, 0b000, 0b000, 0b010],
        ':' => [0b000, 0b010, 0b000, 0b010, 0b000],
        _ => [0; 5],
    }
}

/// One opaque rectangle in surface pixels, origin at the top left.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: [f32; 3],
}

/// Rectangle list for one frame. It is drawn either as a single batched draw
/// or, on the fallback path, as one scissored clear per rectangle.
#[derive(Default)]
struct Canvas {
    w: i32,
    h: i32,
    /// Present path flips the image, so GL's row 0 is the bottom edge.
    flipped: bool,
    rects: Vec<Rect>,
}

impl Canvas {
    fn new(width: u32, height: u32, flipped: bool) -> Self {
        Self {
            w: width.max(1) as i32,
            h: height.max(1) as i32,
            flipped,
            rects: Vec::new(),
        }
    }

    /// Clip to the surface and append the rectangle if anything is left.
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: [f32; 3]) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        self.rects.push(Rect {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
            color,
        });
    }

    /// `gl_y` of a rectangle's top row as the clear path scissored it.
    fn clear_y(&self, rect: &Rect) -> i32 {
        if self.flipped {
            self.h - rect.y - rect.h
        } else {
            rect.y
        }
    }

    /// Two triangles per rectangle in clip space.
    fn vertices(&self) -> Vec<HudVertex> {
        let mut verts = Vec::with_capacity(self.rects.len() * 6);
        let (w, h) = (self.w as f32, self.h as f32);
        for rect in &self.rects {
            let x0 = 2.0 * rect.x as f32 / w - 1.0;
            let x1 = 2.0 * (rect.x + rect.w) as f32 / w - 1.0;
            let top = self.h as f32 - rect.y as f32;
            let bottom = self.h as f32 - (rect.y + rect.h) as f32;
            let (y_low, y_high) = if self.flipped {
                (2.0 * bottom / h - 1.0, 2.0 * top / h - 1.0)
            } else {
                (
                    2.0 * rect.y as f32 / h - 1.0,
                    2.0 * (rect.y + rect.h) as f32 / h - 1.0,
                )
            };
            let [r, g, b] = rect.color;
            for (x, y) in [
                (x0, y_low),
                (x1, y_low),
                (x0, y_high),
                (x1, y_low),
                (x1, y_high),
                (x0, y_high),
            ] {
                verts.push(HudVertex {
                    x,
                    y,
                    r,
                    g,
                    b,
                    a: 1.0,
                });
            }
        }
        verts
    }

    /// Draw one line of 3x5 text; adjacent lit pixels of a glyph row share a
    /// rectangle.
    fn text(&mut self, text: &str, tx: i32, ty: i32, scale: i32, color: [f32; 3]) {
        let char_step = 4 * scale;
        for (index, ch) in text.chars().enumerate() {
            let rows = glyph_3x5(ch);
            let gx = tx + index as i32 * char_step;
            for (row, bits) in rows.iter().enumerate() {
                let mut run = 0;
                for column in 0..3 {
                    if (bits >> (2 - column)) & 1 != 0 {
                        run += 1;
                        continue;
                    }
                    if run > 0 {
                        self.rect(
                            gx + (column - run) * scale,
                            ty + row as i32 * scale,
                            run * scale,
                            scale,
                            color,
                        );
                        run = 0;
                    }
                }
                if run > 0 {
                    self.rect(
                        gx + (3 - run) * scale,
                        ty + row as i32 * scale,
                        run * scale,
                        scale,
                        color,
                    );
                }
            }
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HudVertex {
    x: f32,
    y: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
}

const VERTEX_STRIDE: c_int = std::mem::size_of::<HudVertex>() as c_int;
const POSITION_LOCATION: u32 = 0;
const COLOR_LOCATION: u32 = 1;

#[derive(Clone, Copy)]
struct HudApi {
    get_integerv: unsafe extern "C" fn(u32, *mut c_int),
    get_booleanv: unsafe extern "C" fn(u32, *mut u8),
    is_enabled: unsafe extern "C" fn(u32) -> u8,
    enable: unsafe extern "C" fn(u32),
    disable: unsafe extern "C" fn(u32),
    create_shader: unsafe extern "C" fn(u32) -> u32,
    shader_source: unsafe extern "C" fn(u32, c_int, *const *const c_char, *const c_int),
    compile_shader: unsafe extern "C" fn(u32),
    get_shader_iv: unsafe extern "C" fn(u32, u32, *mut c_int),
    get_shader_info_log: unsafe extern "C" fn(u32, c_int, *mut c_int, *mut c_char),
    create_program: unsafe extern "C" fn() -> u32,
    attach_shader: unsafe extern "C" fn(u32, u32),
    bind_attrib_location: unsafe extern "C" fn(u32, u32, *const c_char),
    link_program: unsafe extern "C" fn(u32),
    get_program_iv: unsafe extern "C" fn(u32, u32, *mut c_int),
    get_program_info_log: unsafe extern "C" fn(u32, c_int, *mut c_int, *mut c_char),
    get_attrib_location: unsafe extern "C" fn(u32, *const c_char) -> c_int,
    use_program: unsafe extern "C" fn(u32),
    gen_vertex_arrays: unsafe extern "C" fn(c_int, *mut u32),
    bind_vertex_array: unsafe extern "C" fn(u32),
    gen_buffers: unsafe extern "C" fn(c_int, *mut u32),
    bind_buffer: unsafe extern "C" fn(u32, u32),
    buffer_data: unsafe extern "C" fn(u32, isize, *const c_void, u32),
    enable_vertex_attrib_array: unsafe extern "C" fn(u32),
    vertex_attrib_pointer: unsafe extern "C" fn(u32, c_int, u32, u8, c_int, *const c_void),
    draw_arrays: unsafe extern "C" fn(u32, c_int, c_int),
    viewport: unsafe extern "C" fn(c_int, c_int, c_int, c_int),
    scissor: unsafe extern "C" fn(c_int, c_int, c_int, c_int),
    color_mask: unsafe extern "C" fn(u8, u8, u8, u8),
}

static BATCHED_USED: std::sync::Once = std::sync::Once::new();

/// Program, VAO and streaming buffer of one guest context.
#[derive(Clone, Copy)]
struct HudState {
    api: HudApi,
    program: u32,
    vao: u32,
    buffer: u32,
}

fn hud_states() -> &'static Mutex<std::collections::HashMap<u64, Option<HudState>>> {
    static STATES: OnceLock<Mutex<std::collections::HashMap<u64, Option<HudState>>>> =
        OnceLock::new();
    STATES.get_or_init(Default::default)
}

/// The context is gone: its context-local VAO and the program name are void.
pub(super) fn forget_context(serial: u64) {
    hud_states()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&serial);
}

fn hud_state(host: &Host, serial: u64) -> Option<HudState> {
    let mut states = hud_states().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = states.get(&serial) {
        return *state;
    }
    let state = unsafe { create_hud_state(host) }
        .map_err(|error| {
            eprintln!("[gleshim:hud] batched overlay unavailable, using glClear: {error}");
            error
        })
        .ok();
    // Contexts of retired popups are evicted on destruction; the bound only
    // covers contexts destroyed behind this shim's back.
    if states.len() > 32 {
        states.clear();
    }
    states.insert(serial, state);
    state
}

unsafe fn resolve_hud_proc(host: &Host, name: &str) -> Option<*mut c_void> {
    let get = host.get_proc_address?;
    let name = CString::new(name).ok()?;
    let pointer = get(name.as_ptr());
    if pointer.is_null() {
        sym_ptr(host.gles_handle as *mut c_void, name.to_str().ok()?)
    } else {
        Some(pointer)
    }
}

unsafe fn load_hud_api(host: &Host) -> Result<HudApi, String> {
    macro_rules! load {
        ($name:literal, $ty:ty) => {
            resolve_hud_proc(host, $name)
                .and_then(cast_fn::<$ty>)
                .ok_or_else(|| concat!($name, " is unavailable").to_string())?
        };
    }
    Ok(HudApi {
        get_integerv: load!("glGetIntegerv", unsafe extern "C" fn(u32, *mut c_int)),
        get_booleanv: load!("glGetBooleanv", unsafe extern "C" fn(u32, *mut u8)),
        is_enabled: load!("glIsEnabled", unsafe extern "C" fn(u32) -> u8),
        enable: load!("glEnable", unsafe extern "C" fn(u32)),
        disable: load!("glDisable", unsafe extern "C" fn(u32)),
        create_shader: load!("glCreateShader", unsafe extern "C" fn(u32) -> u32),
        shader_source: load!(
            "glShaderSource",
            unsafe extern "C" fn(u32, c_int, *const *const c_char, *const c_int)
        ),
        compile_shader: load!("glCompileShader", unsafe extern "C" fn(u32)),
        get_shader_iv: load!("glGetShaderiv", unsafe extern "C" fn(u32, u32, *mut c_int)),
        get_shader_info_log: load!(
            "glGetShaderInfoLog",
            unsafe extern "C" fn(u32, c_int, *mut c_int, *mut c_char)
        ),
        create_program: load!("glCreateProgram", unsafe extern "C" fn() -> u32),
        attach_shader: load!("glAttachShader", unsafe extern "C" fn(u32, u32)),
        bind_attrib_location: load!(
            "glBindAttribLocation",
            unsafe extern "C" fn(u32, u32, *const c_char)
        ),
        link_program: load!("glLinkProgram", unsafe extern "C" fn(u32)),
        get_program_iv: load!("glGetProgramiv", unsafe extern "C" fn(u32, u32, *mut c_int)),
        get_program_info_log: load!(
            "glGetProgramInfoLog",
            unsafe extern "C" fn(u32, c_int, *mut c_int, *mut c_char)
        ),
        get_attrib_location: load!(
            "glGetAttribLocation",
            unsafe extern "C" fn(u32, *const c_char) -> c_int
        ),
        use_program: load!("glUseProgram", unsafe extern "C" fn(u32)),
        gen_vertex_arrays: load!("glGenVertexArrays", unsafe extern "C" fn(c_int, *mut u32)),
        bind_vertex_array: load!("glBindVertexArray", unsafe extern "C" fn(u32)),
        gen_buffers: load!("glGenBuffers", unsafe extern "C" fn(c_int, *mut u32)),
        bind_buffer: load!("glBindBuffer", unsafe extern "C" fn(u32, u32)),
        buffer_data: load!(
            "glBufferData",
            unsafe extern "C" fn(u32, isize, *const c_void, u32)
        ),
        enable_vertex_attrib_array: load!("glEnableVertexAttribArray", unsafe extern "C" fn(u32)),
        vertex_attrib_pointer: load!(
            "glVertexAttribPointer",
            unsafe extern "C" fn(u32, c_int, u32, u8, c_int, *const c_void)
        ),
        draw_arrays: load!("glDrawArrays", unsafe extern "C" fn(u32, c_int, c_int)),
        viewport: load!(
            "glViewport",
            unsafe extern "C" fn(c_int, c_int, c_int, c_int)
        ),
        scissor: load!(
            "glScissor",
            unsafe extern "C" fn(c_int, c_int, c_int, c_int)
        ),
        color_mask: load!("glColorMask", unsafe extern "C" fn(u8, u8, u8, u8)),
    })
}

unsafe fn shader_log(api: &HudApi, object: u32, program: bool) -> String {
    let mut bytes = [0u8; 1024];
    let mut length = 0;
    if program {
        (api.get_program_info_log)(
            object,
            bytes.len() as c_int,
            &mut length,
            bytes.as_mut_ptr().cast(),
        );
    } else {
        (api.get_shader_info_log)(
            object,
            bytes.len() as c_int,
            &mut length,
            bytes.as_mut_ptr().cast(),
        );
    }
    String::from_utf8_lossy(&bytes[..length.max(0) as usize])
        .trim()
        .to_string()
}

unsafe fn compile_hud_shader(api: &HudApi, kind: u32, source: &str) -> Result<u32, String> {
    let shader = (api.create_shader)(kind);
    if shader == 0 {
        return Err("glCreateShader returned 0".into());
    }
    let source = CString::new(source).unwrap();
    let pointer = source.as_ptr();
    (api.shader_source)(shader, 1, &pointer, std::ptr::null());
    (api.compile_shader)(shader);
    let mut ok = 0;
    (api.get_shader_iv)(shader, GL_COMPILE_STATUS, &mut ok);
    if ok == 0 {
        return Err(format!(
            "overlay shader compilation failed: {}",
            shader_log(api, shader, false)
        ));
    }
    Ok(shader)
}

unsafe fn create_hud_state(host: &Host) -> Result<HudState, String> {
    // Vertex array objects are core in GLES 3. HWUI's context always is;
    // an application's GLES 2 context keeps the clear path.
    if host_get_integer(host, GL_MAJOR_VERSION) < 3 {
        return Err("the current context is not GLES 3".into());
    }
    let api = load_hud_api(host)?;
    // GLES 1.00 syntax also compiles inside a GLES 3 context.
    let vertex = compile_hud_shader(
        &api,
        GL_VERTEX_SHADER,
        "attribute vec2 a_pos; attribute vec4 a_color; varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }",
    )?;
    let fragment = compile_hud_shader(
        &api,
        GL_FRAGMENT_SHADER,
        "precision mediump float; varying vec4 v_color;
void main() { gl_FragColor = v_color; }",
    )?;
    let program = (api.create_program)();
    (api.attach_shader)(program, vertex);
    (api.attach_shader)(program, fragment);
    (api.bind_attrib_location)(program, POSITION_LOCATION, c"a_pos".as_ptr());
    (api.bind_attrib_location)(program, COLOR_LOCATION, c"a_color".as_ptr());
    (api.link_program)(program);
    let mut ok = 0;
    (api.get_program_iv)(program, GL_LINK_STATUS, &mut ok);
    if ok == 0 {
        return Err(format!(
            "overlay program link failed: {}",
            shader_log(&api, program, true)
        ));
    }
    let mut vao = 0;
    (api.gen_vertex_arrays)(1, &mut vao);
    let mut buffer = 0;
    (api.gen_buffers)(1, &mut buffer);
    if vao == 0 || buffer == 0 {
        return Err("overlay vertex array allocation failed".into());
    }
    Ok(HudState {
        api,
        program,
        vao,
        buffer,
    })
}

/// Submit every rectangle with one draw call into the bound framebuffer.
///
/// Returns `false` without touching anything when the current context cannot
/// host the batched path, so the caller can use the clear fallback.
unsafe fn draw_batched(canvas: &Canvas, host: &Host) -> bool {
    if canvas.rects.is_empty() {
        return true;
    }
    let current = host
        .get_current_context
        .map(|f| f() as usize)
        .filter(|context| *context != 0)
        .unwrap_or_else(|| CURRENT_CONTEXT.with(|context| context.get()));
    if current == 0 {
        return false;
    }
    let serial = context_info(current).serial;
    let Some(mut state) = hud_state(host, serial) else {
        return false;
    };
    let api = state.api;
    // A recycled context address can inherit a dead program name, or a live
    // name that now belongs to one of HWUI's programs: only a linked program
    // that still binds both overlay attributes where this shim put them is
    // ours. Everything else is rebuilt before it is used.
    let mut linked = 0;
    (api.get_program_iv)(state.program, GL_LINK_STATUS, &mut linked);
    let color_location = (api.get_attrib_location)(state.program, c"a_color".as_ptr());
    if linked == 0 || color_location != COLOR_LOCATION as c_int {
        forget_context(serial);
        let Some(rebuilt) = hud_state(host, serial) else {
            return false;
        };
        state = rebuilt;
    }
    let api = state.api;

    let previous = PreviousState::capture(&api);
    previous.suspend(&api);

    let verts = canvas.vertices();
    (api.use_program)(state.program);
    (api.bind_vertex_array)(state.vao);
    (api.bind_buffer)(GL_ARRAY_BUFFER, state.buffer);
    (api.buffer_data)(
        GL_ARRAY_BUFFER,
        (verts.len() * std::mem::size_of::<HudVertex>()) as isize,
        verts.as_ptr().cast(),
        GL_STREAM_DRAW,
    );
    (api.enable_vertex_attrib_array)(POSITION_LOCATION);
    (api.enable_vertex_attrib_array)(COLOR_LOCATION);
    (api.vertex_attrib_pointer)(
        POSITION_LOCATION,
        2,
        GL_FLOAT,
        0,
        VERTEX_STRIDE,
        std::ptr::null(),
    );
    (api.vertex_attrib_pointer)(
        COLOR_LOCATION,
        4,
        GL_FLOAT,
        0,
        VERTEX_STRIDE,
        (2 * std::mem::size_of::<f32>()) as *const c_void,
    );
    (api.viewport)(0, 0, canvas.w, canvas.h);
    (api.draw_arrays)(GL_TRIANGLES, 0, verts.len() as c_int);
    previous.restore(&api);
    BATCHED_USED.call_once(|| eprintln!("[gleshim:hud] batched overlay active"));
    true
}

/// GL state the batched draw depends on, as the guest left it.
struct PreviousState {
    program: u32,
    vao: u32,
    array_buffer: u32,
    viewport: [c_int; 4],
    scissor_box: [c_int; 4],
    color_mask: [u8; 4],
    tests: [bool; TOGGLED_TESTS.len()],
}

impl PreviousState {
    unsafe fn capture(api: &HudApi) -> Self {
        let mut state = Self {
            program: 0,
            vao: 0,
            array_buffer: 0,
            viewport: [0; 4],
            scissor_box: [0; 4],
            color_mask: [1; 4],
            tests: [false; TOGGLED_TESTS.len()],
        };
        (api.get_integerv)(
            GL_CURRENT_PROGRAM,
            &mut state.program as *mut u32 as *mut c_int,
        );
        (api.get_integerv)(
            GL_VERTEX_ARRAY_BINDING,
            &mut state.vao as *mut u32 as *mut c_int,
        );
        (api.get_integerv)(
            GL_ARRAY_BUFFER_BINDING,
            &mut state.array_buffer as *mut u32 as *mut c_int,
        );
        (api.get_integerv)(GL_VIEWPORT, state.viewport.as_mut_ptr());
        (api.get_integerv)(GL_SCISSOR_BOX, state.scissor_box.as_mut_ptr());
        (api.get_booleanv)(GL_COLOR_WRITEMASK, state.color_mask.as_mut_ptr());
        for (index, capability) in TOGGLED_TESTS.iter().enumerate() {
            state.tests[index] = (api.is_enabled)(*capability) != 0;
        }
        state
    }

    unsafe fn suspend(&self, api: &HudApi) {
        for capability in TOGGLED_TESTS {
            (api.disable)(capability);
        }
        (api.color_mask)(1, 1, 1, 1);
    }

    /// Undo [`Self::suspend`]. The box is restored with the scissor test
    /// still off, exactly as the clear path left it.
    ///
    /// The overlay's own VAO keeps pointing at the overlay's buffer object
    /// (`glBufferData` copied the vertices), never at the caller's array.
    unsafe fn restore(&self, api: &HudApi) {
        (api.bind_buffer)(GL_ARRAY_BUFFER, self.array_buffer);
        (api.bind_vertex_array)(self.vao);
        (api.use_program)(self.program);
        (api.viewport)(
            self.viewport[0],
            self.viewport[1],
            self.viewport[2],
            self.viewport[3],
        );
        (api.color_mask)(
            self.color_mask[0],
            self.color_mask[1],
            self.color_mask[2],
            self.color_mask[3],
        );
        (api.scissor)(
            self.scissor_box[0],
            self.scissor_box[1],
            self.scissor_box[2],
            self.scissor_box[3],
        );
        for (index, capability) in TOGGLED_TESTS.iter().enumerate() {
            if self.tests[index] {
                (api.enable)(*capability);
            }
        }
    }
}

/// Historical fallback: one scissored `glClear` per rectangle. Correct on
/// every GLES version, but each clear costs the guest a render-pass break.
unsafe fn draw_with_clears(canvas: &Canvas, host: &Host) {
    let (
        Some(enable),
        Some(disable),
        Some(is_enabled),
        Some(scissor),
        Some(clear_color),
        Some(clear),
        Some(get_int),
        Some(get_float),
        Some(get_bool),
        Some(color_mask),
    ) = (
        host.gl_enable,
        host.gl_disable,
        host.gl_is_enabled,
        host.gl_scissor,
        host.gl_clear_color,
        host.gl_clear,
        host.gl_get_integerv,
        host.gl_get_floatv,
        host.gl_get_booleanv,
        host.gl_color_mask,
    )
    else {
        return;
    };
    const GL_SCISSOR_TEST: u32 = 0x0C11;
    const GL_COLOR_CLEAR_VALUE: u32 = 0x0B22;
    const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
    let was_scissor = is_enabled(GL_SCISSOR_TEST) != 0;
    let mut previous_box = [0; 4];
    get_int(GL_SCISSOR_BOX, previous_box.as_mut_ptr());
    let mut previous_clear = [0f32; 4];
    get_float(GL_COLOR_CLEAR_VALUE, previous_clear.as_mut_ptr());
    let mut previous_mask = [1u8; 4];
    get_bool(GL_COLOR_WRITEMASK, previous_mask.as_mut_ptr());
    enable(GL_SCISSOR_TEST);
    color_mask(1, 1, 1, 1);
    let mut current_color = [f32::NAN; 3];
    for rect in &canvas.rects {
        if rect.color != current_color {
            clear_color(rect.color[0], rect.color[1], rect.color[2], 1.0);
            current_color = rect.color;
        }
        scissor(rect.x, canvas.clear_y(rect), rect.w, rect.h);
        clear(GL_COLOR_BUFFER_BIT);
    }
    color_mask(
        previous_mask[0],
        previous_mask[1],
        previous_mask[2],
        previous_mask[3],
    );
    clear_color(
        previous_clear[0],
        previous_clear[1],
        previous_clear[2],
        previous_clear[3],
    );
    scissor(
        previous_box[0],
        previous_box[1],
        previous_box[2],
        previous_box[3],
    );
    if !was_scissor {
        disable(GL_SCISSOR_TEST);
    }
}

/// Draw a finished frame's diagnostics into the currently bound framebuffer.
/// Returns whether the batched path was used.
unsafe fn present_canvas(canvas: &Canvas, host: &Host) -> bool {
    if canvas.rects.is_empty() {
        return true;
    }
    if !env_truthy("PENGUDROID_HUD_CLEAR") && draw_batched(canvas, host) {
        return true;
    }
    draw_with_clears(canvas, host);
    false
}

/// Render the MangoHud-style performance card.
pub(super) unsafe fn draw_mangohud_overlay(surface: EGLSurface, host: &Host) {
    if !mangohud_enabled() {
        return;
    }
    let rec = &*(surface as *const SurfaceRec);
    if rec.w < 240 || rec.h < 120 {
        return;
    }
    let (fps, ms, history, cursor) = record_mangohud_sample(surface as usize);
    let flipped = std::env::var_os("PENGUDROID_NO_PRESENT_FLIP").is_none();
    let w = rec.w as i32;
    let h = rec.h as i32;
    let mut canvas = Canvas::new(rec.w, rec.h, flipped);
    let scale: i32 = if rec.w >= 1600 { 3 } else { 2 };
    let line1 = format!("MANGOHUD {fps:3} FPS");
    let line2 = format!("MESA {ms:5.1} MS");
    let chars = line1.len().max(line2.len()) as i32;
    let pad = 4 * scale;
    let box_w = (chars * 4 * scale + pad * 2).min(w - 16);
    let graph_h = 8 * scale;
    let box_h = (5 * scale) * 2 + 4 * scale + graph_h + pad * 2;
    let pos = mangohud_config_value("position").unwrap_or_default();
    let margin = 12;
    let box_x = if pos.contains("right") {
        (w - box_w - margin).max(4)
    } else {
        margin
    };
    let box_y = if pos.contains("bottom") {
        (h - box_h - margin).max(4)
    } else {
        margin
    };

    // Panel backdrop + left MangoHud orange accent strip
    canvas.rect(box_x, box_y, box_w, box_h, [0.06, 0.07, 0.09]);
    canvas.rect(box_x, box_y, scale + 1, box_h, [0.96, 0.45, 0.12]);

    let fps_color = if fps >= 50 {
        [0.45, 0.95, 0.45]
    } else if fps >= 30 {
        [0.98, 0.78, 0.25]
    } else {
        [0.96, 0.30, 0.30]
    };
    canvas.text(&line1, box_x + pad, box_y + pad, scale, fps_color);
    canvas.text(
        &line2,
        box_x + pad,
        box_y + pad + 7 * scale,
        scale,
        [0.55, 0.86, 0.98],
    );

    // Mini frametime graph along bottom of HUD card
    let gx0 = box_x + pad;
    let gy0 = box_y + box_h - pad - graph_h;
    let bar_w = ((box_w - pad * 2) / history.len() as i32).max(2);
    for index in 0..history.len() {
        // `cursor` is the slot of the next sample: the oldest is first.
        let sample = history[(cursor + index) % history.len()];
        let bar_h = ((sample / 33.3) * graph_h as f32)
            .round()
            .clamp(1.0, graph_h as f32) as i32;
        let color = if sample <= 18.5 {
            [0.35, 0.85, 0.45]
        } else if sample <= 34.0 {
            [0.95, 0.72, 0.22]
        } else {
            [0.92, 0.28, 0.28]
        };
        canvas.rect(
            gx0 + index as i32 * bar_w,
            gy0 + (graph_h - bar_h),
            (bar_w - 1).max(1),
            bar_h,
            color,
        );
    }
    present_canvas(&canvas, host);
}

/// Render the most recent touch as a ring and crosshair.
pub(super) unsafe fn draw_touch_debug_overlay(surface: EGLSurface, host: &Host) {
    if std::env::var_os("PENGUDROID_TOUCH_DEBUG").is_none() {
        return;
    }
    let state: TouchDebugState = *TOUCH_DEBUG_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.last_ms == 0 || input_trace_now_ms().saturating_sub(state.last_ms) > 750 {
        return;
    }
    let rec = &*(surface as *const SurfaceRec);
    if rec.w == 0 || rec.h == 0 {
        return;
    }
    let mut canvas = Canvas::new(
        rec.w,
        rec.h,
        std::env::var_os("PENGUDROID_NO_PRESENT_FLIP").is_none(),
    );
    let color = if state.pressed {
        [1.0, 0.45, 0.08]
    } else {
        [0.15, 0.85, 1.0]
    };
    let cx = state.x.round() as i32;
    let cy = state.y.round() as i32;
    let radius = if state.pressed { 42 } else { 30 };
    let pixel = 4;
    for dy in (-radius..=radius).step_by(pixel as usize) {
        for dx in (-radius..=radius).step_by(pixel as usize) {
            let d2 = dx * dx + dy * dy;
            if d2 <= radius * radius && d2 >= (radius - pixel) * (radius - pixel) {
                canvas.rect(cx + dx, cy + dy, pixel, pixel, color);
            }
        }
    }
    canvas.rect(cx - 2, cy - 14, 4, 28, color);
    canvas.rect(cx - 14, cy - 2, 28, 4, color);
    present_canvas(&canvas, host);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn text_merges_glyph_pixel_runs() {
        let mut canvas = Canvas::new(1080, 2460, true);
        canvas.text("0", 100, 200, 2, [1.0, 1.0, 1.0]);
        // 111 / 101 / 101 / 101 / 111: full rows are one rectangle each and
        // the separated pixels stay separate: 2 + 3 * 2 = 8.
        assert_eq!(canvas.rects.len(), 8);
        assert_eq!(
            canvas.rects[0],
            Rect {
                x: 100,
                y: 200,
                w: 6,
                h: 2,
                color: [1.0; 3]
            }
        );
        assert_eq!(
            canvas.rects[1],
            Rect {
                x: 100,
                y: 202,
                w: 2,
                h: 2,
                color: [1.0; 3]
            }
        );
        assert_eq!(
            canvas.rects[2],
            Rect {
                x: 104,
                y: 202,
                w: 2,
                h: 2,
                color: [1.0; 3]
            }
        );
        assert_eq!(
            canvas.rects[7],
            Rect {
                x: 100,
                y: 208,
                w: 6,
                h: 2,
                color: [1.0; 3]
            }
        );
    }

    #[test]
    fn characters_advance_by_one_empty_pixel_column() {
        let mut canvas = Canvas::new(1080, 2460, true);
        canvas.text("11", 0, 0, 3, [0.0; 3]);
        // The second glyph starts one 3 px gutter after the first 3 px glyph.
        assert_eq!(canvas.rects[5].x, 4 * 3 + 3);
        assert_eq!(canvas.rects.last().unwrap().x, 4 * 3);
    }

    #[test]
    fn a_wider_card_text_never_leaves_the_surface() {
        let mut canvas = Canvas::new(240, 200, true);
        canvas.text("MANGOHUD 120 FPS", 0, 0, 3, [1.0; 3]);
        assert!(canvas.rects.iter().all(|rect| rect.x + rect.w <= 240));
    }

    #[test]
    fn rectangles_are_clipped_to_the_surface() {
        let mut canvas = Canvas::new(100, 50, true);
        canvas.rect(-10, -10, 30, 20, [0.5; 3]);
        canvas.rect(90, 40, 50, 50, [0.5; 3]);
        canvas.rect(120, 0, 10, 10, [0.5; 3]);
        canvas.rect(10, 10, 0, 5, [0.5; 3]);
        assert_eq!(
            canvas.rects,
            vec![
                Rect {
                    x: 0,
                    y: 0,
                    w: 20,
                    h: 10,
                    color: [0.5; 3]
                },
                Rect {
                    x: 90,
                    y: 40,
                    w: 10,
                    h: 10,
                    color: [0.5; 3]
                },
            ]
        );
    }

    #[test]
    fn flipped_vertices_match_the_clear_path_rows() {
        // With the present flip, a rectangle at the top of the surface covers
        // the GL rows nearest the framebuffer's bottom (low clip-space y).
        let mut canvas = Canvas::new(64, 32, true);
        canvas.rect(8, 4, 16, 8, [1.0, 0.0, 0.0]);
        assert_eq!(canvas.clear_y(&canvas.rects[0]), 20);
        let verts = canvas.vertices();
        assert_eq!(verts.len(), 6);
        for vertex in &verts {
            assert!(
                close(vertex.x, -1.0 + 2.0 * 8.0 / 64.0)
                    || close(vertex.x, -1.0 + 2.0 * 24.0 / 64.0)
            );
            // rows 20..28 of 32
            assert!(
                close(vertex.y, -1.0 + 2.0 * 20.0 / 32.0)
                    || close(vertex.y, -1.0 + 2.0 * 28.0 / 32.0)
            );
            assert_eq!([vertex.r, vertex.g, vertex.b], [1.0, 0.0, 0.0]);
        }
        let (low, high) = (verts[0].y, verts[2].y);
        assert!(low < high, "triangles must span the rectangle");
    }

    #[test]
    fn unflipped_vertices_start_at_the_top_left_in_gl_coordinates() {
        let mut canvas = Canvas::new(64, 32, false);
        canvas.rect(8, 4, 16, 8, [0.0, 1.0, 0.0]);
        assert_eq!(canvas.clear_y(&canvas.rects[0]), 4);
        for vertex in canvas.vertices() {
            assert!(
                close(vertex.y, -1.0 + 2.0 * 4.0 / 32.0)
                    || close(vertex.y, -1.0 + 2.0 * 12.0 / 32.0)
            );
        }
    }

    #[test]
    fn vertex_stride_matches_the_attribute_offsets() {
        assert_eq!(
            std::mem::size_of::<HudVertex>(),
            6 * std::mem::size_of::<f32>()
        );
        assert_eq!(VERTEX_STRIDE as usize, std::mem::size_of::<HudVertex>());
    }
}
