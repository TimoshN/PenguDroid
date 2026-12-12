//! Opt-in ARMv7 tracing of the API 37 guest video hand-off. These hooks do
//! not change return values, timestamps, queue policy, or buffer ownership.
use std::cell::Cell;
use std::ffi::{c_void, CStr};
use std::ptr;
use std::sync::OnceLock;

// The ARM32 guest sp<T> is one pointer. References to it are passed by pointer;
// the nontrivial return from MediaCodecBuffer::meta uses r0 for the result
// address and r1 for this. Keep its temporary and findObject's temporary at
// their original addresses for RefBase::decStrong's reference identity.
type Object = *mut c_void;
type SpRef = *const Object;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("PENGUDROID_PROFILE_VIDEO_HANDOFF").as_deref() == Some("1".as_ref())
    })
}

/// Resolve the Android original from the owning DSO, never RTLD_DEFAULT or
/// an unqualified C++ symbol. The caller already loaded that DSO. Keep the
/// handle for the duration of the process, so cached addresses remain live.
unsafe fn lookup(library: &CStr, symbol: &CStr) -> Option<usize> {
    let handle = libc::dlopen(library.as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD);
    if handle.is_null() {
        return None;
    }
    let address = libc::dlsym(handle, symbol.as_ptr());
    if address.is_null() {
        libc::dlclose(handle);
        None
    } else {
        Some(address as usize)
    }
}

macro_rules! symbol {
    ($library:literal, $name:literal, $ty:ty) => {{
        static ADDRESS: OnceLock<usize> = OnceLock::new();
        let address = ADDRESS.get().copied().or_else(|| {
            let result = lookup($library, $name)?;
            Some(*ADDRESS.get_or_init(|| result))
        });
        address.map(|address| std::mem::transmute::<usize, $ty>(address))
    }};
}

fn now_ns() -> i64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    i64::from(time.tv_sec) * 1_000_000_000 + i64::from(time.tv_nsec)
}

fn tid() -> libc::c_long {
    unsafe { libc::syscall(libc::SYS_gettid) }
}

unsafe fn find_size(message: Object, key: &CStr) -> Option<usize> {
    type Find = unsafe extern "C" fn(Object, *const libc::c_char, *mut usize) -> bool;
    let find = symbol!(
        c"libstagefright_foundation.so",
        c"_ZNK7android8AMessage8findSizeEPKcPj",
        Find
    )?;
    let mut value = 0;
    find(message, key.as_ptr(), &mut value).then_some(value)
}

unsafe fn find_int32(message: Object, key: &CStr) -> Option<i32> {
    type Find = unsafe extern "C" fn(Object, *const libc::c_char, *mut i32) -> bool;
    let find = symbol!(
        c"libstagefright_foundation.so",
        c"_ZNK7android8AMessage9findInt32EPKcPi",
        Find
    )?;
    let mut value = 0;
    find(message, key.as_ptr(), &mut value).then_some(value)
}

unsafe fn find_int64(message: Object, key: &CStr) -> Option<i64> {
    type Find = unsafe extern "C" fn(Object, *const libc::c_char, *mut i64) -> bool;
    let find = symbol!(
        c"libstagefright_foundation.so",
        c"_ZNK7android8AMessage9findInt64EPKcPx",
        Find
    )?;
    let mut value = 0;
    find(message, key.as_ptr(), &mut value).then_some(value)
}

/// MediaCodec::updateBuffers checks that "buffer" holds a MediaCodecBuffer.
/// Read its timeUs before delegating, without keeping any additional references.
unsafe fn output_pts(message: Object) -> Option<i64> {
    type FindObject = unsafe extern "C" fn(Object, *const libc::c_char, *mut Object) -> bool;
    type Meta = unsafe extern "C" fn(*mut Object, Object);
    type DecStrong = unsafe extern "C" fn(Object, *const c_void);
    let find = symbol!(
        c"libstagefright_foundation.so",
        c"_ZNK7android8AMessage10findObjectEPKcPNS_2spINS_7RefBaseEEE",
        FindObject
    )?;
    let meta = symbol!(
        c"libmedia_omx.so",
        c"_ZN7android16MediaCodecBuffer4metaEv",
        Meta
    )?;
    let release = symbol!(
        c"libutils.so",
        c"_ZNK7android7RefBase9decStrongEPKv",
        DecStrong
    )?;
    let mut buffer: Object = ptr::null_mut();
    let mut metadata: Object = ptr::null_mut();
    let found = find(message, c"buffer".as_ptr(), &mut buffer);
    if found && !buffer.is_null() {
        meta(&mut metadata, buffer);
    }
    let pts = if metadata.is_null() {
        None
    } else {
        let pts = find_int64(metadata, c"timeUs");
        release(metadata, ptr::addr_of!(metadata).cast());
        pts
    };
    if !buffer.is_null() {
        release(buffer, ptr::addr_of!(buffer).cast());
    }
    pts
}

// The parser pairs output and release by (codec, index); a slot is reused.
#[export_name = "_ZN7android10MediaCodec13updateBuffersEiRKNS_2spINS_8AMessageEEE"]
unsafe extern "C" fn update_buffers(codec: Object, port: i32, msg: SpRef) -> usize {
    type Original = unsafe extern "C" fn(Object, i32, SpRef) -> usize;
    let Some(real) = symbol!(
        c"libstagefright.so",
        c"_ZN7android10MediaCodec13updateBuffersEiRKNS_2spINS_8AMessageEEE",
        Original
    ) else {
        return usize::MAX;
    };
    if !enabled() || port != 1 || msg.is_null() || (*msg).is_null() {
        return real(codec, port, msg);
    }
    let pts = output_pts(*msg).unwrap_or(i64::MIN);
    let index = real(codec, port, msg);
    eprintln!(
        "[video-handoff] output t_ns={} tid={} codec={codec:p} index={index} pts_us={pts}",
        now_ns(),
        tid()
    );
    index
}

#[derive(Clone, Copy)]
struct Release {
    codec: usize,
    index: usize,
}

thread_local! {
    // Codec2's renderOutputBuffer and queueToOutputSurface run synchronously
    // inside this MediaCodec handler when it is rendering to a Surface.
    static RELEASING: Cell<Option<Release>> = const { Cell::new(None) };
}

#[export_name = "_ZN7android10MediaCodec21onReleaseOutputBufferERKNS_2spINS_8AMessageEEE"]
unsafe extern "C" fn release_output(codec: Object, msg: SpRef) -> i32 {
    type Original = unsafe extern "C" fn(Object, SpRef) -> i32;
    let Some(real) = symbol!(
        c"libstagefright.so",
        c"_ZN7android10MediaCodec21onReleaseOutputBufferERKNS_2spINS_8AMessageEEE",
        Original
    ) else {
        return -libc::ENOSYS;
    };
    if !enabled() || msg.is_null() || (*msg).is_null() {
        return real(codec, msg);
    }
    let index = find_size(*msg, c"index").unwrap_or(usize::MAX);
    let render = find_int32(*msg, c"render").unwrap_or(0);
    let requested = find_int64(*msg, c"timestampNs").unwrap_or(i64::MIN);
    let start = now_ns();
    let previous = RELEASING.with(|state| {
        state.replace(Some(Release {
            codec: codec as usize,
            index,
        }))
    });
    let result = real(codec, msg);
    RELEASING.with(|state| state.set(previous));
    let done = now_ns();
    eprintln!("[video-handoff] release t_ns={start} end_ns={done} tid={} codec={codec:p} index={index} render={render} target_ns={requested} rc={result}", tid());
    result
}

#[export_name = "_ZN7android12Codec2Client9Component20queueToOutputSurfaceERK19C2ConstGraphicBlockRKNS_22IGraphicBufferProducer16QueueBufferInputEPNS5_17QueueBufferOutputE"]
unsafe extern "C" fn queue_to_surface(
    component: Object,
    block: Object,
    input: *const c_void,
    output: Object,
) -> i32 {
    type Original = unsafe extern "C" fn(Object, Object, *const c_void, Object) -> i32;
    let Some(real) = symbol!(c"libcodec2_client.so", c"_ZN7android12Codec2Client9Component20queueToOutputSurfaceERK19C2ConstGraphicBlockRKNS_22IGraphicBufferProducer16QueueBufferInputEPNS5_17QueueBufferOutputE", Original) else {
        return -libc::ENOSYS;
    };
    if !enabled() || input.is_null() {
        return real(component, block, input, output);
    }
    // QueueBufferInput::flatten in the pinned API 37 ARM32 libgui reads its
    // int64_t timestamp at offset zero (libgui Build-ID ce315e9b… at 0xbab68).
    let stamp = input.cast::<i64>().read_unaligned();
    let parent = RELEASING.with(Cell::get);
    let codec = parent.map_or(ptr::null_mut(), |release| release.codec as Object);
    let index = parent.map_or(usize::MAX, |release| release.index);
    let start = now_ns();
    let result = real(component, block, input, output);
    let done = now_ns();
    eprintln!("[video-handoff] queue t_ns={start} end_ns={done} tid={} codec={codec:p} index={index} stamp_ns={stamp} rc={result}", tid());
    result
}

#[export_name = "_ZN7android20LegacySurfaceTexture14updateTexImageEv"]
unsafe extern "C" fn update_texture(texture: Object) -> i32 {
    type Original = unsafe extern "C" fn(Object) -> i32;
    type Timestamp = unsafe extern "C" fn(Object) -> i64;
    let Some(real) = symbol!(
        c"libnativedisplay.so",
        c"_ZN7android20LegacySurfaceTexture14updateTexImageEv",
        Original
    ) else {
        return -libc::ENOSYS;
    };
    if !enabled() {
        return real(texture);
    }
    let Some(timestamp) = symbol!(
        c"libnativedisplay.so",
        c"_ZN7android20LegacySurfaceTexture12getTimestampEv",
        Timestamp
    ) else {
        return real(texture);
    };
    let previous = timestamp(texture);
    let start = now_ns();
    let result = real(texture);
    let done = now_ns();
    let stamp = timestamp(texture);
    eprintln!("[video-handoff] acquire t_ns={start} end_ns={done} tid={} texture={texture:p} stamp_ns={stamp} changed={} rc={result}", tid(), u8::from(stamp != previous));
    result
}
