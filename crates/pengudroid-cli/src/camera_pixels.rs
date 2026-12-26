//! Convert one tight I420 camera frame straight into a strided RGBA producer
//! buffer. The Android consumer owns rotation/mirroring via its queue transform.

use crate::jni::{JClass, JNativeMethod, JObject, JniEnv};
use std::ffi::c_void;

pub(super) fn register(env: &JniEnv, class: JClass) -> bool {
    env.register_natives(
        class,
        &[JNativeMethod::new(
            c"writeRgba",
            c"(Ljava/nio/ByteBuffer;Ljava/nio/ByteBuffer;III)Z",
            write_rgba as *mut c_void,
        )],
    )
}

extern "C" fn write_rgba(
    raw_env: *mut c_void,
    _: JClass,
    src: JObject,
    dst: JObject,
    width: i32,
    height: i32,
    stride: i32,
) -> u8 {
    if !(2..=1280).contains(&width)
        || !(2..=960).contains(&height)
        || width % 2 != 0
        || height % 2 != 0
        || !(width * 4..=65536).contains(&stride)
    {
        return 0;
    }
    let (width, height, stride) = (width as usize, height as usize, stride as usize);
    let env = JniEnv(raw_env);
    let src_len = width * height * 3 / 2;
    let dst_len = (height - 1) * stride + width * 4;
    if env.direct_buffer_capacity(src) < src_len as i64
        || env.direct_buffer_capacity(dst) < dst_len as i64
    {
        return 0;
    }
    let Some(class) = env.object_class(dst) else {
        return 0;
    };
    let Some(read_only) = env.method_id(class, "isReadOnly", "()Z") else {
        return 0;
    };
    if env.call_boolean(dst, read_only, &[]) != Some(false) {
        return 0;
    }
    let src = env.direct_buffer_address(src);
    let dst = env.direct_buffer_address(dst);
    if src.is_null() || dst.is_null() {
        return 0;
    }
    let (a, b) = (src as usize, dst as usize);
    if a.saturating_add(src_len) > b && b.saturating_add(dst_len) > a {
        return 0;
    }
    // SAFETY: both direct ByteBuffer arguments remain live, capacities are
    // checked, and the camera worker has exclusive ownership while converting.
    let src = unsafe { std::slice::from_raw_parts(src, src_len) };
    let dst = unsafe { std::slice::from_raw_parts_mut(dst, dst_len) };
    let (luma, chroma) = src.split_at(width * height);
    let corrected = shadow_curve(luma, width).map(|curve| {
        luma.iter().map(|&y| curve[y as usize]).collect::<Vec<_>>()
    });
    let y = corrected.as_deref().unwrap_or(luma);
    // Both planes and destination were checked above. libyuv dispatches
    // to NEON on the phone; the scalar path also supports older RPMs.
    if !unsafe { fast_convert(y, chroma, dst, width, height, stride) } {
        convert(y, chroma, dst, width, height, stride);
    }
    1
}

// StreamCamera has no portable exposure control. An opt-in preview curve
// lifts shadows before both the local preview and video encoder sample them.
// Keep the original I420 input (including still photos) and chroma untouched.
fn shadow_curve(luma: &[u8], width: usize) -> Option<[u8; 256]> {
    enum Mode {
        Fixed(Option<[u8; 256]>),
        Auto,
    }
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    let mode = MODE.get_or_init(|| {
        let value = std::env::var("PENGUDROID_CAMERA_SHADOWS").unwrap_or_default();
        if value == "auto" {
            eprintln!("camera2-preview: adaptive shadow correction");
            return Mode::Auto;
        }
        let curve = value.parse().ok().and_then(preview_curve);
        if curve.is_some() {
            eprintln!("camera2-preview: shadow correction {value}%");
        }
        Mode::Fixed(curve)
    });
    if let Mode::Fixed(curve) = mode {
        return *curve;
    }

    // One Camera2 worker per preview service. Keep only the smoothed gain,
    // never a frame or histogram. A gap resets it instead of fading in from
    // the previous session's lighting.
    use std::time::{Duration, Instant};
    thread_local! {
        static LAST: std::cell::Cell<Option<(Instant, u32)>> = const { std::cell::Cell::new(None) };
    }
    let target = metered_gain(luma, width);
    let gain = LAST.with(|last| {
        let now = Instant::now();
        let gain = match last.get() {
            Some((time, previous)) if now.duration_since(time) < Duration::from_secs(1) => {
                smooth_gain(previous, target)
            }
            _ => target,
        };
        last.set(Some((now, gain)));
        gain
    });
    (gain > 0).then(|| adaptive_curve(gain))
}

// Meter the central two thirds of the image. A bright window at the edge
// or a small patch of black should not determine the exposure of the scene.
fn metered_gain(y: &[u8], width: usize) -> u32 {
    let height = y.len() / width;
    let mut hist = [0u32; 256];
    let mut count = 0u32;
    for row in (height / 6..height - height / 6).step_by(8) {
        for col in (width / 6..width - width / 6).step_by(8) {
            hist[y[row * width + col] as usize] += 1;
            count += 1;
        }
    }
    let mut rank = (count * 3 + 4) / 5; // 60th percentile
    let level = hist.iter().position(|&n| {
        rank = rank.saturating_sub(n);
        rank == 0
    }).unwrap_or(0) as u32;
    // Solve the curve for a target of 2/3 of the 16..208 range. Cap the
    // boost near black, where the sensor may be delivering mostly noise.
    let x = level.saturating_sub(16).max(1);
    (2 * 192 * 100 / x).saturating_sub(300).min(600)
}

fn smooth_gain(previous: u32, target: u32) -> u32 {
    // Back off faster than we brighten so a change to daylight settles quickly.
    if target < previous {
        (2 * previous + target) / 3
    } else {
        (7 * previous + target + 7) / 8
    }
}

fn adaptive_curve(gain: u32) -> [u8; 256] {
    std::array::from_fn(|index| {
        if !(17..208).contains(&index) {
            return index as u8;
        }
        let x = index as u32 - 16;
        // Blend 80% of the lift with the original signal to retain contrast.
        let denominator = 5 * (100 * 192 + gain * x);
        let lift = (4 * gain * x * (192 - x) + denominator / 2) / denominator;
        index as u8 + lift as u8
    })
}

fn preview_curve(amount: u8) -> Option<[u8; 256]> {
    if !(1..=100).contains(&amount) {
        return None;
    }
    let gain = u32::from(amount);
    Some(std::array::from_fn(|index| {
        // Limited-range BT.601. For normalized luma x, use
        // x * (1 + gain) / (1 + gain * x), preserving black and white.
        if !(17..235).contains(&index) {
            return index as u8;
        }
        let x = index as u32 - 16;
        let denominator = 100 * 219 + gain * x;
        (16 + (x * (100 + gain) * 219 + denominator / 2) / denominator) as u8
    }))
}

type I420ToAbgr = unsafe extern "C" fn(
    *const u8, i32, *const u8, i32, *const u8, i32, *mut u8, i32, i32, i32,
) -> i32;

fn libyuv() -> Option<I420ToAbgr> {
    use std::os::unix::ffi::OsStrExt;
    use std::sync::OnceLock;
    static CONVERT: OnceLock<Option<I420ToAbgr>> = OnceLock::new();
    *CONVERT.get_or_init(|| {
        let path = std::path::PathBuf::from(std::env::var_os("PENGUDROID_ART_LIBS")?)
            .join("libsfplugin_ccodec_utils.so");
        if !path.is_absolute() {
            return None;
        }
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        // Use the packaged Android platform library, not the APK's symbols.
        // Keep one reference for the lifetime of the cached entry point.
        unsafe {
            let handle = libc::dlopen(path.as_ptr(), libc::RTLD_LOCAL | libc::RTLD_NOW);
            if handle.is_null() {
                return None;
            }
            let entry = libc::dlsym(handle, c"I420ToABGR".as_ptr());
            if entry.is_null() {
                libc::dlclose(handle);
                return None;
            }
            eprintln!("camera2-preview: using platform libyuv I420 to RGBA");
            Some(std::mem::transmute::<*mut c_void, I420ToAbgr>(entry))
        }
    })
}

// Caller checks even dimensions, stride, capacities and non-overlap.
// libyuv names channels by packed word: ABGR is R,G,B,A in memory on ARM.
unsafe fn fast_convert(y: &[u8], uv: &[u8], dst: &mut [u8], width: usize, height: usize, stride: usize) -> bool {
    let Some(run) = libyuv() else { return false };
    let area = width * height;
    let pitch = width as i32;
    unsafe {
        run(
            y.as_ptr(), pitch,
            uv.as_ptr(), pitch / 2,
            uv.as_ptr().add(area / 4), pitch / 2,
            dst.as_mut_ptr(), stride as i32, pitch, height as i32,
        ) == 0
    }
}

fn convert(y: &[u8], uv: &[u8], dst: &mut [u8], width: usize, height: usize, stride: usize) {
    let (u, v) = uv.split_at(uv.len() / 2);
    for row in (0..height).step_by(2) {
        let luma = &y[row * width..][..width * 2];
        let (top, lower) = dst[row * stride..].split_at_mut(stride);
        let chroma_start = (row / 2) * (width / 2);
        for (pair, (&u, &v)) in u[chroma_start..][..width / 2]
            .iter()
            .zip(&v[chroma_start..][..width / 2])
            .enumerate()
        {
            let u = i32::from(u) - 128;
            let v = i32::from(v) - 128;
            let (r, g, b) = (409 * v + 128, -100 * u - 208 * v + 128, 516 * u + 128);
            let rgba = |sample: u8| {
                let y = 298 * (i32::from(sample) - 16).max(0);
                let clip = |n: i32| (n >> 8).clamp(0, 255) as u8;
                [clip(y + r), clip(y + g), clip(y + b), 255]
            };
            let x = pair * 2;
            for i in x..x + 2 {
                top[i * 4..i * 4 + 4].copy_from_slice(&rgba(luma[i]));
                lower[i * 4..i * 4 + 4].copy_from_slice(&rgba(luma[width + i]));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_lifts_shadows_only_when_requested() {
        assert!(preview_curve(0).is_none());
        assert!(preview_curve(101).is_none());
        for amount in 1..=100 {
            let curve = preview_curve(amount).unwrap();
            assert!(curve.windows(2).all(|pair| pair[0] <= pair[1]));
            assert_eq!((curve[0], curve[16], curve[235], curve[255]), (0, 16, 235, 255));
            assert!(curve.iter().enumerate().all(|(i, &v)| v as usize >= i));
        }
        let curve = preview_curve(100).unwrap();
        assert_eq!((curve[48], curve[96], curve[192]), (72, 133, 211));
        let mut pixels = [0; 16];
        convert(&[curve[48]; 4], &[128, 128], &mut pixels, 2, 2, 8);
        assert_eq!(&pixels[..4], &[65, 65, 65, 255]);
    }

    #[test]
    fn adaptive_preview_brightens_dim_frames_without_clipping_highlights() {
        let mut frame = vec![48; 640 * 480];
        for row in frame.chunks_exact_mut(640) {
            row[..96].fill(235);
            row[544..].fill(16);
        }
        let gain = metered_gain(&frame, 640);
        assert_eq!(gain, 600);
        let curve = adaptive_curve(gain);
        assert_eq!(curve[48], 112);
        assert!(curve[48] > preview_curve(100).unwrap()[48]);
        assert_eq!(metered_gain(&[160; 16], 4), 0);
        assert_eq!(metered_gain(&[0; 4], 2), 600);
        for gain in 0..=600 {
            let curve = adaptive_curve(gain);
            assert!(curve.windows(2).all(|pair| pair[0] <= pair[1]));
            for (input, &output) in curve.iter().enumerate() {
                assert!(output as usize >= input);
                if gain == 0 || input <= 16 || input >= 208 {
                    assert_eq!(output as usize, input);
                }
            }
        }
    }

    #[test]
    fn adaptive_preview_smooths_light_changes_and_returns_to_neutral() {
        assert_eq!(smooth_gain(0, 600), 75);
        assert_eq!(smooth_gain(600, 0), 400);
        let mut gain = 600;
        for _ in 0..20 {
            gain = smooth_gain(gain, 0);
        }
        assert_eq!(gain, 0);
    }

    #[test]
    fn platform_conversion_preserves_rgba_order_and_padding() {
        // The guest runtime is optional on build hosts. The ARM QEMU test
        // supplies a provisioned ART directory and exercises the real DSO.
        if std::env::var_os("PENGUDROID_ART_LIBS").is_none() {
            return;
        }
        let (w, h, stride) = (18, 4, 80);
        let mut i420 = vec![81; w * h * 3 / 2];
        i420[w * h..w * h * 5 / 4].fill(90);
        i420[w * h * 5 / 4..].fill(240);
        let mut pixels = vec![99; h * stride];
        assert!(unsafe { fast_convert(&i420[..w * h], &i420[w * h..], &mut pixels, w, h, stride) });
        for row in pixels.chunks_exact(stride) {
            for p in row[..w * 4].chunks_exact(4) {
                assert!(p[0] >= 250 && p[1] < 4 && p[2] < 4 && p[3] == 255, "{p:?}");
            }
            assert!(row[w * 4..].iter().all(|&b| b == 99));
        }
    }

    #[test]
    fn rgba_preserves_top_left_scan_order_and_padding() {
        let i420 = [16, 235, 81, 81, 128, 128];
        let mut out = [99; 20];
        convert(&i420[..4], &i420[4..], &mut out, 2, 2, 12);
        assert_eq!(
            out,
            [
                0, 0, 0, 255, 255, 255, 255, 255, 99, 99, 99, 99, 76, 76, 76, 255, 76, 76, 76, 255
            ]
        );
    }
}
