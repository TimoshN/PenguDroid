//! Opt-in statistics of a sampled video plane, read directly from GL_R8
//! storage before the guest shader sees it. Never write image data to disk.

use std::fmt;
use std::sync::OnceLock;

use super::{get, pack_safe, Host};

const READ_FRAMEBUFFER: u32 = 0x8ca8;
const TEXTURE_2D: u32 = 0x0de1;
const R8: i32 = 0x8229;
const ATTACHMENT0: u32 = 0x8ce0;
const GRID: [i32; 3] = [2, 5, 8];

pub(super) fn wanted(name: &[u8]) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::env_truthy("PENGUDROID_TRACE_GL_VIDEO_PLANES"))
        && matches!(name, b"_TextureY" | b"_TextureU" | b"_TextureV")
}

pub(super) struct Stats {
    min: u8,
    max: u8,
    sum: u16,
    unique: usize,
    center: u8,
    grid_hash: u32,
}

impl Stats {
    fn grid(grid: [u8; 9]) -> Self {
        let mut seen = [false; 256];
        let mut min = u8::MAX;
        let mut max = 0;
        let mut sum = 0;
        let mut grid_hash = 0x811c9dc5u32;
        for value in grid {
            seen[value as usize] = true;
            min = min.min(value);
            max = max.max(value);
            sum += u16::from(value);
            grid_hash = (grid_hash ^ u32::from(value)).wrapping_mul(0x01000193);
        }
        Self {
            min,
            max,
            sum,
            unique: seen.into_iter().filter(|v| *v).count(),
            center: grid[4],
            grid_hash,
        }
    }
}

impl fmt::Display for Stats {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "min={},max={},sum={},uniq={},center={},grid={:08x}",
            self.min, self.max, self.sum, self.unique, self.center, self.grid_hash
        )
    }
}

pub(super) fn component(value: i32) -> char {
    match value {
        0x1903 => 'r',
        0x1904 => 'g',
        0x1905 => 'b',
        0x1906 => 'a',
        0 => '0',
        1 => '1',
        _ => '?',
    }
}

/// Binding a read-only FBO does not change the draw framebuffer, viewport,
/// texture contents, or the guest read-buffer selection on its framebuffer.
struct Scratch<'a> {
    host: &'a Host,
    old: u32,
    id: u32,
}

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        unsafe {
            self.host.gl_bind_framebuffer.unwrap()(READ_FRAMEBUFFER, self.old);
            self.host.gl_delete_framebuffers.unwrap()(1, &self.id);
        }
    }
}

pub(super) unsafe fn read_plane(
    host: &Host,
    object: u32,
    level: i32,
    width: i32,
    height: i32,
    format: i32,
) -> Option<Stats> {
    if format != R8 || level < 0 || width < 1 || height < 1 || !pack_safe(host) {
        return None;
    }
    let bind = host.gl_bind_framebuffer?;
    let attach = host.gl_framebuffer_texture_2d?;
    let status = host.gl_check_framebuffer_status?;
    let read = host.gl_read_pixels?;
    host.gl_delete_framebuffers?;
    let old = get(host, 0x8caa)? as u32;
    let mut id = 0;
    host.gl_gen_framebuffers?(1, &mut id);
    if id == 0 {
        return None;
    }
    let _scratch = Scratch { host, old, id };
    bind(READ_FRAMEBUFFER, id);
    attach(READ_FRAMEBUFFER, ATTACHMENT0, TEXTURE_2D, object, level);
    if status(READ_FRAMEBUFFER) != 0x8cd5 || get(host, 0x0c02) != Some(ATTACHMENT0 as i32) {
        return None;
    }
    // RGBA/UNSIGNED_BYTE is allowed for normalized fixed-point attachments;
    // on an R8 target the missing alpha is one. Check it as a sanity sentinel.
    let mut samples = [0; 9];
    for (row, y) in GRID.into_iter().enumerate() {
        for (col, x) in GRID.into_iter().enumerate() {
            let mut p = [0u8; 8];
            read(
                width * x / 10,
                height * y / 10,
                1,
                1,
                0x1908,
                0x1401,
                p.as_mut_ptr().cast(),
            );
            if p[3] != 255 {
                return None;
            }
            samples[row * 3 + col] = p[0];
        }
    }
    Some(Stats::grid(samples))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_constant_planes_and_spatial_variation() {
        let white = Stats::grid([235; 9]);
        let chroma = Stats::grid([128; 9]);
        let varied = Stats::grid([25, 55, 25, 66, 75, 66, 25, 55, 25]);
        assert_eq!(
            (white.min, white.max, white.sum, white.unique),
            (235, 235, 2115, 1)
        );
        assert_eq!((chroma.min, chroma.max, chroma.unique), (128, 128, 1));
        assert_eq!(
            (varied.min, varied.max, varied.center, varied.unique),
            (25, 75, 75, 4)
        );
        assert_ne!(white.grid_hash, chroma.grid_hash);
    }
}
