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
    convert(src, dst, width, height, stride);
    1
}

fn convert(src: &[u8], dst: &mut [u8], width: usize, height: usize, stride: usize) {
    let (y, uv) = src.split_at(width * height);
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
    fn rgba_preserves_top_left_scan_order_and_padding() {
        let i420 = [16, 235, 81, 81, 128, 128];
        let mut out = [99; 20];
        convert(&i420, &mut out, 2, 2, 12);
        assert_eq!(
            out,
            [
                0, 0, 0, 255, 255, 255, 255, 255, 99, 99, 99, 99, 76, 76, 76, 255, 76, 76, 76, 255
            ]
        );
    }
}
