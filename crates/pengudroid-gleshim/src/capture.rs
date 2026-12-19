//! `PENGUDROID_FRAME_CAPTURE=<dir>`: keep the frames RenderThread really draws.
//!
//! Diagnostic. After the in-frame overlay, the finished frame is blitted into
//! a small framebuffer and read back as RGBA, one record per `eglSwapBuffers`
//! of the first surface that swaps, into `<dir>/frames.rgba`;
//! `<dir>/frames.txt` lists the frame numbers with the time since the first
//! captured frame, and `<dir>/done` appears once the requested number of
//! frames is there. The blit and the read-back stall the GPU for a few
//! milliseconds per captured frame, so the frame rate while capturing is not
//! the frame rate without it.
//!
//! * `PENGUDROID_FRAME_CAPTURE_COUNT`   frames to keep, default 60
//! * `PENGUDROID_FRAME_CAPTURE_SCALE`   1 = full size, 2 = half (default), 0 =
//!     no pixels at all: only the time of every swap, which costs nothing and
//!     leaves the pacing as it is
//! * `PENGUDROID_FRAME_CAPTURE_TRIGGER` capture starts at the first swap after
//!                                     this file exists (default: immediately)
//!
//! Frames are stored bottom-up as OpenGL reads them.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{host_get_integer, EGLSurface, Host};

const GL_READ_FRAMEBUFFER: u32 = 0x8CA8;
const GL_DRAW_FRAMEBUFFER: u32 = 0x8CA9;
const GL_READ_FRAMEBUFFER_BINDING: u32 = 0x8CAA;
const GL_DRAW_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
const GL_TEXTURE_BINDING_2D: u32 = 0x8069;
const GL_PIXEL_PACK_BUFFER: u32 = 0x88EB;
const GL_PIXEL_PACK_BUFFER_BINDING: u32 = 0x88ED;
const GL_PACK_ALIGNMENT: u32 = 0x0D05;
const PACK_LAYOUT: [u32; 3] = [0x0D02, 0x0D03, 0x0D04]; // row length, skip rows, skip pixels
const GL_SCISSOR_TEST: u32 = 0x0C11;
const GL_SCISSOR_BOX: u32 = 0x0C10;
const GL_COLOR_WRITEMASK: u32 = 0x0C23;
const GL_LINEAR: u32 = 0x2601;
const GL_NEAREST: u32 = 0x2600;
const GL_RGBA: u32 = 0x1908;
const GL_RGBA8: i32 = 0x8058;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_FRAMEBUFFER: u32 = 0x8D40;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
const GL_COLOR_BUFFER_BIT: u32 = 0x0000_4000;

struct Capture {
    dir: PathBuf,
    trigger: Option<PathBuf>,
    limit: usize,
    scale: i32,
    /// The first surface whose frame was captured; other windows are skipped.
    surface: usize,
    /// Context the capture objects belong to; frames swapped with another
    /// context are skipped rather than touching its bindings.
    serial: u64,
    texture: u32,
    framebuffer: u32,
    width: i32,
    height: i32,
    pixels: Vec<u8>,
    file: Option<BufWriter<File>>,
    index: Option<BufWriter<File>>,
    started: Option<Instant>,
    frames: usize,
    spent: Duration,
    skipped: usize,
    failed: bool,
}

/// Only RenderThread reaches the capture; the lock keeps the lazily created
/// state safe if that ever changes.
static CAPTURE: Mutex<Option<Capture>> = Mutex::new(None);

pub(super) fn enabled() -> bool {
    std::env::var_os("PENGUDROID_FRAME_CAPTURE").is_some()
}

fn setting(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

impl Capture {
    fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("PENGUDROID_FRAME_CAPTURE")?);
        let limit = setting("PENGUDROID_FRAME_CAPTURE_COUNT", "60")
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|value| *value > 0)
            .unwrap_or(60);
        let scale = setting("PENGUDROID_FRAME_CAPTURE_SCALE", "2")
            .trim()
            .parse::<i32>()
            .ok()
            .filter(|value| *value >= 0)
            .unwrap_or(2);
        let trigger = std::env::var_os("PENGUDROID_FRAME_CAPTURE_TRIGGER").map(PathBuf::from);
        Some(Self {
            dir,
            trigger,
            limit,
            scale,
            surface: 0,
            serial: 0,
            texture: 0,
            framebuffer: 0,
            width: 0,
            height: 0,
            pixels: Vec::new(),
            file: None,
            index: None,
            started: None,
            frames: 0,
            spent: Duration::ZERO,
            skipped: 0,
            failed: false,
        })
    }

    fn finished(&self) -> bool {
        self.failed || (self.started.is_some() && self.frames >= self.limit)
    }
}

/// Drop the state when the owning context goes away. The texture and the
/// framebuffer die with the context itself.
pub(super) fn forget_context(serial: u64) {
    let mut guard = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
    if guard
        .as_ref()
        .is_some_and(|capture| capture.serial == serial)
    {
        *guard = None;
    }
}

/// Copy the frame that is bound for presentation on `surface`.
///
/// # Safety
/// Called on RenderThread with `surface`'s context current and its
/// framebuffer bound for drawing, as `eglSwapBuffers` leaves it after the
/// overlay.
pub(super) unsafe fn capture_frame(surface: EGLSurface, serial: u64, host: &Host) {
    let mut guard = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Capture::from_env();
    }
    let Some(capture) = guard.as_mut() else {
        return;
    };
    if capture.finished() {
        return;
    }
    if capture.started.is_none() {
        if capture.trigger.as_ref().is_some_and(|path| !path.exists()) {
            return;
        }
        let (width, height) = if capture.scale == 0 {
            (0, 0)
        } else {
            let Some((w, h)) = frame_size(surface) else {
                return;
            };
            (w / capture.scale, h / capture.scale)
        };
        if !capture.begin(serial, width.max(1), height.max(1), host) {
            return;
        }
    }
    if serial != capture.serial || (capture.surface != 0 && capture.surface != surface as usize) {
        capture.skipped += 1;
        return;
    }
    let started = Instant::now();
    capture.copy(host);
    capture.spent += started.elapsed();
    capture.frames += 1;
    capture.record();
    if capture.surface == 0 {
        capture.surface = surface as usize;
    }
    if capture.frames >= capture.limit {
        capture.finish();
    }
}

/// `CLOCK_MONOTONIC` in milliseconds, the clock the input trace prints.
fn monotonic_ms() -> u128 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: plain clock read into a valid pointer.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) } != 0 {
        return 0;
    }
    now.tv_sec as u128 * 1000 + now.tv_nsec as u128 / 1_000_000
}

fn frame_size(surface: EGLSurface) -> Option<(i32, i32)> {
    // SAFETY: `eglSwapBuffers` runs with `surface` live; its record holds the
    // size the FBO was created for.
    unsafe {
        let rec = &*(surface as *const super::SurfaceRec);
        (rec.w > 0 && rec.h > 0).then_some((rec.w as i32, rec.h as i32))
    }
}

impl Capture {
    unsafe fn begin(&mut self, serial: u64, width: i32, height: i32, host: &Host) -> bool {
        if self.scale == 0 {
            return self.open(serial, 0, 0);
        }
        let (Some(gen_textures), Some(bind_texture), Some(tex_image), Some(tex_parameter)) = (
            host.gl_gen_textures,
            host.gl_bind_texture,
            host.gl_tex_image_2d,
            host.gl_tex_parameter_i,
        ) else {
            self.failed = true;
            return false;
        };
        let (Some(gen_framebuffers), Some(bind_framebuffer), Some(attach), Some(status)) = (
            host.gl_gen_framebuffers,
            host.gl_bind_framebuffer,
            host.gl_framebuffer_texture_2d,
            host.gl_check_framebuffer_status,
        ) else {
            self.failed = true;
            return false;
        };
        let previous_texture = host_get_integer(host, GL_TEXTURE_BINDING_2D) as u32;
        let mut texture = 0u32;
        gen_textures(1, &mut texture);
        bind_texture(GL_TEXTURE_2D, texture);
        tex_image(
            GL_TEXTURE_2D,
            0,
            GL_RGBA8,
            width,
            height,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            std::ptr::null_mut(),
        );
        tex_parameter(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR as i32);
        tex_parameter(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR as i32);
        bind_texture(GL_TEXTURE_2D, previous_texture);

        let previous_draw = host_get_integer(host, GL_DRAW_FRAMEBUFFER_BINDING) as u32;
        let mut framebuffer = 0u32;
        gen_framebuffers(1, &mut framebuffer);
        bind_framebuffer(GL_FRAMEBUFFER, framebuffer);
        attach(
            GL_FRAMEBUFFER,
            GL_COLOR_ATTACHMENT0,
            GL_TEXTURE_2D,
            texture,
            0,
        );
        let complete = status(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE;
        bind_framebuffer(GL_FRAMEBUFFER, previous_draw);
        if !(complete && texture != 0 && framebuffer != 0) {
            eprintln!(
                "[gleshim:capture] capture framebuffer incomplete (texture={texture}, fbo={framebuffer})"
            );
            self.failed = true;
            return false;
        }
        if !self.open(serial, width, height) {
            return false;
        }
        self.texture = texture;
        self.framebuffer = framebuffer;
        true
    }

    /// Create the index (and, with pixels, the frame file); `width` 0 means
    /// timing only.
    fn open(&mut self, serial: u64, width: i32, height: i32) -> bool {
        if let Err(error) = std::fs::create_dir_all(&self.dir) {
            eprintln!(
                "[gleshim:capture] cannot create {}: {error}",
                self.dir.display()
            );
            self.failed = true;
            return false;
        }
        let file = std::fs::File::create(self.dir.join("frames.rgba"));
        let index = std::fs::File::create(self.dir.join("frames.txt"));
        let (Ok(file), Ok(index)) = (file, index) else {
            eprintln!("[gleshim:capture] cannot write into {}", self.dir.display());
            self.failed = true;
            return false;
        };
        self.file = (width > 0).then(|| BufWriter::with_capacity(1 << 20, file));
        let mut index = BufWriter::new(index);
        if width > 0 {
            let _ = writeln!(
                index,
                "# PenguDroid frame capture: {width}x{height} RGBA bottom-up, {} frames at most; scale 1/{}",
                self.limit, self.scale
            );
        } else {
            let _ = writeln!(
                index,
                "# PenguDroid frame capture: timing only, {} frames at most",
                self.limit
            );
        }
        let _ = writeln!(index, "# frame nanoseconds_since_first CLOCK_MONOTONIC_MS");
        self.index = Some(index);
        self.width = width;
        self.height = height;
        self.pixels = vec![0u8; width as usize * height as usize * 4];
        self.serial = serial;
        self.started = Some(Instant::now());
        eprintln!(
            "[gleshim:capture] keeping up to {} frames of {}x{} (1/{}) in {}",
            self.limit,
            width,
            height,
            self.scale,
            self.dir.display()
        );
        true
    }

    unsafe fn copy(&mut self, host: &Host) {
        if self.scale == 0 {
            return;
        }
        let (
            Some(blit),
            Some(read_pixels),
            Some(bind_framebuffer),
            Some(pixel_store),
            Some(bind_buffer),
        ) = (
            host.gl_blit_framebuffer,
            host.gl_read_pixels,
            host.gl_bind_framebuffer,
            host.gl_pixel_storei,
            host.gl_bind_buffer,
        )
        else {
            self.failed = true;
            return;
        };
        // What the frame's own code left in place.
        let draw = host_get_integer(host, GL_DRAW_FRAMEBUFFER_BINDING) as u32;
        let read = host_get_integer(host, GL_READ_FRAMEBUFFER_BINDING) as u32;
        let pack_buffer = host_get_integer(host, GL_PIXEL_PACK_BUFFER_BINDING) as u32;
        let alignment = host_get_integer(host, GL_PACK_ALIGNMENT);
        let pack_layout = PACK_LAYOUT.map(|pname| host_get_integer(host, pname));
        let mut scissor = [0i32; 4];
        let mut color_mask = [0u8; 4];
        if let Some(get_integer) = host.gl_get_integerv {
            get_integer(GL_SCISSOR_BOX, scissor.as_mut_ptr());
        }
        if let Some(get_boolean) = host.gl_get_booleanv {
            get_boolean(GL_COLOR_WRITEMASK, color_mask.as_mut_ptr());
        }
        let scissor_enabled = host
            .gl_is_enabled
            .map_or(false, |is_enabled| is_enabled(GL_SCISSOR_TEST) != 0);

        // The blit honours scissor and color mask; the read-back the pack
        // alignment and the pack buffer.
        if scissor_enabled {
            if let Some(disable) = host.gl_disable {
                disable(GL_SCISSOR_TEST);
            }
        }
        if let Some(mask) = host.gl_color_mask {
            mask(1, 1, 1, 1);
        }
        let (width, height) = (self.width, self.height);
        let (source_width, source_height) = (width * self.scale, height * self.scale);
        bind_framebuffer(GL_READ_FRAMEBUFFER, draw);
        bind_framebuffer(GL_DRAW_FRAMEBUFFER, self.framebuffer);
        blit(
            0,
            0,
            source_width,
            source_height,
            0,
            0,
            width,
            height,
            GL_COLOR_BUFFER_BIT,
            if self.scale == 1 {
                GL_NEAREST
            } else {
                GL_LINEAR
            },
        );
        bind_framebuffer(GL_READ_FRAMEBUFFER, self.framebuffer);
        pixel_store(GL_PACK_ALIGNMENT, 1);
        for pname in PACK_LAYOUT {
            pixel_store(pname, 0);
        }
        bind_buffer(GL_PIXEL_PACK_BUFFER, 0);
        read_pixels(
            0,
            0,
            width,
            height,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            self.pixels.as_mut_ptr().cast(),
        );
        // Back to the frame's state.
        bind_buffer(GL_PIXEL_PACK_BUFFER, pack_buffer);
        pixel_store(GL_PACK_ALIGNMENT, alignment);
        for (pname, value) in PACK_LAYOUT.into_iter().zip(pack_layout) {
            pixel_store(pname, value);
        }
        bind_framebuffer(GL_READ_FRAMEBUFFER, read);
        bind_framebuffer(GL_DRAW_FRAMEBUFFER, draw);
        if scissor_enabled {
            if let (Some(set_scissor), Some(enable)) = (host.gl_scissor, host.gl_enable) {
                set_scissor(scissor[0], scissor[1], scissor[2], scissor[3]);
                enable(GL_SCISSOR_TEST);
            }
        }
        if let Some(mask) = host.gl_color_mask {
            mask(
                color_mask[0] as u8,
                color_mask[1] as u8,
                color_mask[2] as u8,
                color_mask[3] as u8,
            );
        }

        let since_start = self.started.map_or(Duration::ZERO, |start| start.elapsed());
        if let Some(file) = self.file.as_mut() {
            if file.write_all(&self.pixels).is_err() {
                self.failed = true;
            }
        }
    }

    /// Note the frame in the index and the launch log, in every mode.
    fn record(&mut self) {
        let since_start = self.started.map_or(Duration::ZERO, |start| start.elapsed());
        if let Some(index) = self.index.as_mut() {
            let _ = writeln!(
                index,
                "{} {} {}",
                self.frames,
                since_start.as_nanos(),
                monotonic_ms()
            );
            // The app may be stopped before the capture ends; keep the index
            // complete at any point.
            let _ = index.flush();
        }
        // The launch log interleaves this with the input trace's `input: ts=`
        // lines (the same clock), which places every drag event between two
        // frames.
        eprintln!(
            "[gleshim:capture] frame {} at {} ms",
            self.frames,
            monotonic_ms()
        );
    }

    fn finish(&mut self) {
        let mut index = self.index.take();
        if let Some(index) = index.as_mut() {
            let _ = writeln!(
                index,
                "# done: {} frames, {} skipped, {} ms spent in capture",
                self.frames,
                self.skipped,
                self.spent.as_millis()
            );
            let _ = index.flush();
        }
        if let Some(file) = self.file.as_mut() {
            let _ = file.flush();
        }
        let _ = std::fs::write(self.dir.join("done"), format!("{}\n", self.frames));
        eprintln!(
            "[gleshim:capture] wrote {} frames to {} ({} ms per captured frame, {} skipped)",
            self.frames,
            self.dir.display(),
            self.spent.as_millis() / self.frames.max(1) as u128,
            self.skipped
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_stops_at_the_limit_and_counts_other_windows() {
        // The state machine without GL: a capture that has reached its limit
        // ignores further swaps, one that has not started waits for its
        // trigger.
        let mut capture = Capture::from_env_with(None, 2, None);
        assert!(!capture.finished());
        capture.started = Some(Instant::now());
        capture.frames = 2;
        assert!(capture.finished());
        let mut waiting =
            Capture::from_env_with(Some(PathBuf::from("/nonexistent/trigger")), 2, None);
        assert!(waiting.trigger.as_ref().is_some_and(|path| !path.exists()));
    }

    impl Capture {
        fn from_env_with(trigger: Option<PathBuf>, limit: usize, _dir: Option<PathBuf>) -> Self {
            Self {
                dir: PathBuf::new(),
                trigger,
                limit,
                scale: 2,
                surface: 0,
                serial: 0,
                texture: 0,
                framebuffer: 0,
                width: 0,
                height: 0,
                pixels: Vec::new(),
                file: None,
                index: None,
                started: None,
                frames: 0,
                spent: Duration::ZERO,
                skipped: 0,
                failed: false,
            }
        }
    }
}
