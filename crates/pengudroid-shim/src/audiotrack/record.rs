//! API37 AudioRecord backed by the host PulseAudio microphone. No hosted
//! handle may reach Android's original AudioRecord C++ pointer methods.
use super::contract::{self, required_class, required_method, JniFloat, JniType, Spec};
use super::engine::{self, BAD_VALUE, DEAD_OBJECT, INVALID_OPERATION};
use super::jni::{self, Env, Id, Object};
use pengudroid_audio::{Capture, CaptureFormat};
use std::collections::HashMap;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const MAX_RECORDERS: usize = 32;
const MAX_READ_BYTES: usize = 1024 * 1024;
const SETUP_FAILED: i32 = -20;
const DEFAULT_RATE: i32 = 48_000;

struct Metadata {
    handle: usize,
    position_mask: usize,
    index_mask: usize,
    acn_mask: usize,
    capture_preset: usize,
    byte_buffer: usize,
    read_only: usize,
}
static METADATA: OnceLock<Metadata> = OnceLock::new();
static RECORDERS: Mutex<Option<HashMap<i32, Arc<Recorder>>>> = Mutex::new(None);

pub(super) unsafe fn prepare(env: Env, record: Object, specs: &[Spec]) -> Result<(), String> {
    let declarations =
        contract::declarations(env, record).map_err(|_| "AudioRecord reflection failed")?;
    contract::validate(specs, &declarations, true)?;
    if METADATA.get().is_none() {
        let metadata = (|| {
            let masks = required_class(env, c"android/media/AudioFormat$ChannelMasks")?;
            let attributes = required_class(env, c"android/media/AudioAttributes")?;
            let byte_buffer = required_class(env, c"java/nio/ByteBuffer")?;
            let handle = jni::field(env, record, c"mNativeAudioRecordHandle", c"J");
            if handle.is_null() || jni::exception_check(env) {
                return Err(());
            }
            let mut metadata = Metadata {
                handle: handle as usize,
                position_mask: required_method(env, masks, c"getPositionMask", c"()I")? as usize,
                index_mask: required_method(env, masks, c"getIndexMask", c"()I")? as usize,
                acn_mask: required_method(env, masks, c"getAcnMask", c"()I")? as usize,
                capture_preset: required_method(env, attributes, c"getCapturePreset", c"()I")?
                    as usize,
                byte_buffer: 0,
                read_only: required_method(env, byte_buffer, c"isReadOnly", c"()Z")? as usize,
            };
            let global = jni::new_global_ref(env, byte_buffer);
            if global.is_null() || jni::exception_check(env) {
                jni::delete_global_ref(env, global);
                return Err(());
            }
            metadata.byte_buffer = global as usize;
            Ok(metadata)
        })()
        .map_err(|_| "AudioRecord JNI metadata resolution failed")?;
        let _ = METADATA.set(metadata); // serialized by the API37 installation lock
    }
    Ok(())
}

macro_rules! entry {
    ($name:literal, $descriptor:literal, $static:literal, $function:ident, ($($arg:ty),*) -> $result:ty) => {{
        let typed: unsafe extern "C" fn(Env, Object, $($arg),*) -> $result = $function;
        Spec { name: $name, descriptor: $descriptor, is_static: $static,
            pointer: typed as *const () as *mut std::os::raw::c_void,
            arguments: &[$(<$arg as JniType>::ABI),*], result: <$result as JniType>::ABI }
    }};
}

pub(super) fn specs() -> Vec<Spec> {
    vec![
        entry!(c"native_setup", c"(Ljava/lang/Object;Ljava/lang/Object;[ILjava/lang/Object;II[ILandroid/os/Parcel;JII)I", false, setup, (Object, Object, Object, Object, i32, i32, Object, Object, i64, i32, i32) -> i32),
        entry!(c"native_get_min_buff_size", c"(III)I", true, minimum, (i32, i32, i32) -> i32),
        entry!(c"native_start", c"(II)I", false, start, (i32, i32) -> i32),
        entry!(c"native_stop", c"()V", false, stop, () -> ()),
        entry!(c"native_release", c"()V", false, release, () -> ()),
        entry!(c"native_finalize", c"()V", false, release, () -> ()),
        entry!(c"native_read_in_direct_buffer", c"(Ljava/lang/Object;IZ)I", false, read_direct, (Object, i32, u8) -> i32),
        entry!(c"native_read_in_byte_array", c"([BIIZ)I", false, read_bytes, (Object, i32, i32, u8) -> i32),
        entry!(c"native_read_in_short_array", c"([SIIZ)I", false, read_shorts, (Object, i32, i32, u8) -> i32),
        entry!(c"native_read_in_float_array", c"([FIIZ)I", false, read_floats, (Object, i32, i32, u8) -> i32),
        entry!(c"native_get_buffer_size_in_frames", c"()I", false, buffer_frames, () -> i32),
        entry!(c"native_getPortId", c"()I", false, port_id, () -> i32),
        entry!(c"native_get_timestamp", c"(Landroid/media/AudioTimestamp;I)I", false, unsupported_object_int, (Object, i32) -> i32),
        entry!(c"native_get_active_microphones", c"(Ljava/util/ArrayList;)I", false, unsupported_object, (Object) -> i32),
        entry!(c"native_getRoutedDeviceIds", c"()[I", false, no_routed_devices, () -> Object),
        entry!(c"native_setInputDevice", c"(I)Z", false, set_device, (i32) -> u8),
        entry!(c"native_enableDeviceCallback", c"()V", false, no_callback, () -> ()),
        entry!(c"native_disableDeviceCallback", c"()V", false, no_callback, () -> ()),
        entry!(c"native_set_marker_pos", c"(I)I", false, unsupported_int, (i32) -> i32),
        entry!(c"native_set_pos_update_period", c"(I)I", false, unsupported_int, (i32) -> i32),
        entry!(c"native_get_marker_pos", c"()I", false, default_zero, () -> i32),
        entry!(c"native_get_pos_update_period", c"()I", false, default_zero, () -> i32),
        entry!(c"native_set_preferred_microphone_direction", c"(I)I", false, unsupported_int, (i32) -> i32),
        entry!(c"native_set_preferred_microphone_field_dimension", c"(F)I", false, unsupported_float, (JniFloat) -> i32),
        entry!(c"native_shareAudioHistory", c"(Ljava/lang/String;J)I", false, unsupported_history, (Object, i64) -> i32),
        entry!(c"native_setLogSessionId", c"(Ljava/lang/String;)V", false, no_log_session, (Object) -> ()),
        entry!(c"native_getMetrics", c"()Landroid/os/PersistableBundle;", false, no_metrics, () -> Object),
    ]
}

fn microphone_enabled() -> bool {
    std::env::var_os("PENGUDROID_MICROPHONE").is_some_and(|v| v == "1")
}

fn format(encoding: i32) -> Option<CaptureFormat> {
    match encoding {
        2 => Some(CaptureFormat::S16),
        3 => Some(CaptureFormat::U8),
        4 => Some(CaptureFormat::F32),
        _ => None,
    }
}

fn channels(position: i32, index: i32, acn: i32) -> Option<u8> {
    if acn != 0 {
        return None;
    }
    match (position, index) {
        (0x10, 0 | 1) | (0, 1) => Some(1),
        (0x0c, 0 | 3) | (0, 3) => Some(2),
        _ => None,
    }
}

fn wanted_bytes(size: usize, frame: usize, width: usize) -> usize {
    let bytes = size.saturating_mul(width).min(MAX_READ_BYTES);
    bytes - bytes % frame
}

struct Recorder {
    id: i32,
    rate: u32,
    channels: u8,
    format: CaptureFormat,
    frames: i32,
    voice: bool,
    active: AtomicBool,
    released: AtomicBool,
    got_pcm: AtomicBool,
    transition: Mutex<()>,
    stream: Mutex<Option<ActiveCapture>>,
}

struct ActiveCapture {
    stream: Capture,
    started: std::time::Instant,
    frames_read: u64,
    last_read: std::time::Instant,
    max_read_gap: std::time::Duration,
}

impl Recorder {
    fn start(&self) -> i32 {
        let _transition = self.transition.lock().unwrap_or_else(|e| e.into_inner());
        if self.released.load(Ordering::Acquire) || !microphone_enabled() {
            return INVALID_OPERATION;
        }
        if self.active.load(Ordering::Acquire) {
            return 0;
        }
        let source = match std::env::var_os("PENGUDROID_MICROPHONE_SOURCE") {
            Some(s) if !s.is_empty() => match CString::new(s.as_bytes()) {
                Ok(s) => Some(s),
                Err(_) => return BAD_VALUE,
            },
            _ => None,
        };
        match Capture::open(
            self.rate,
            self.channels,
            self.format,
            source.as_deref(),
            self.voice,
        ) {
            Ok(stream) => {
                let selected = stream.source_name().map(|name| name.to_string_lossy());
                // A monitor captures other apps' playback, not the microphone.
                // A null source also must not report working capture.
                if selected
                    .as_ref()
                    .is_none_or(|name| name.ends_with(".monitor") || name == "source.null")
                {
                    eprintln!(
                        "audio: AudioRecord refused non-microphone Pulse source {selected:?}"
                    );
                    return INVALID_OPERATION;
                }
                eprintln!("audio: AudioRecord {} started host capture {} Hz {}ch {:?} source={selected:?}", self.id, self.rate, self.channels, self.format);
                let started = std::time::Instant::now();
                *self.stream.lock().unwrap_or_else(|e| e.into_inner()) = Some(ActiveCapture {
                    stream,
                    started,
                    frames_read: 0,
                    last_read: started,
                    max_read_gap: std::time::Duration::ZERO,
                });
                self.got_pcm.store(false, Ordering::Relaxed);
                self.active.store(true, Ordering::Release);
                0
            }
            Err(error) => {
                eprintln!("audio: AudioRecord host capture failed: {error}");
                INVALID_OPERATION
            }
        }
    }

    fn stop(&self, release: bool) {
        let _transition = self.transition.lock().unwrap_or_else(|e| e.into_inner());
        if release {
            self.released.store(true, Ordering::Release);
        }
        // Clear this before waiting for a read which owns the stream mutex.
        self.active.store(false, Ordering::Release);
        if let Some(capture) = self.stream.lock().unwrap_or_else(|e| e.into_inner()).take() {
            // Compare capture duration with delivered PCM time. No audio
            // values or content-dependent statistics leave the recorder.
            eprintln!(
                "audio: AudioRecord {} stopped host capture: elapsed_ms={} pcm_ms={} max_read_gap_ms={}",
                self.id,
                capture.started.elapsed().as_millis(),
                capture.frames_read * 1000 / u64::from(self.rate),
                capture.max_read_gap.as_millis()
            );
        }
    }

    fn read(&self, size: usize, width: usize, blocking: bool) -> Result<Vec<u8>, i32> {
        let frame = usize::from(self.channels) * self.format.bytes();
        let len = wanted_bytes(size, frame, width);
        let mut stream = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        let Some(stream) = stream.as_mut() else {
            return Err(INVALID_OPERATION);
        };
        let mut out = vec![0; len];
        let len = stream
            .stream
            .read(&mut out, blocking, &self.active)
            .map_err(|error| {
                eprintln!("audio: AudioRecord {} read failed: {error}", self.id);
                DEAD_OBJECT
            })?;
        out.truncate(len - len % frame);
        if !out.is_empty() {
            let now = std::time::Instant::now();
            stream.max_read_gap = stream.max_read_gap.max(now.duration_since(stream.last_read));
            stream.last_read = now;
            stream.frames_read += (out.len() / frame) as u64;
        }
        if !out.is_empty() && !self.got_pcm.swap(true, Ordering::Relaxed) {
            // No sample values, sample statistics or recordings in logs.
            eprintln!(
                "audio: AudioRecord {} delivered first host PCM frames",
                self.id
            );
        }
        Ok(out)
    }
}

unsafe fn get(env: Env, object: Object) -> Option<Arc<Recorder>> {
    let handle = METADATA.get()?.handle as Id;
    let id = i32::try_from(jni::get_long(env, object, handle)).ok()?;
    RECORDERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .get(&id)
        .cloned()
}

pub(super) unsafe extern "C" fn new_recorder_id(_: Env, _: Object) -> i32 {
    // Use the same non-recycling process counter as hosted player IDs.
    engine::new_player()
}

unsafe extern "C" fn minimum(_: Env, _: Object, rate: i32, channels: i32, encoding: i32) -> i32 {
    let Some(format) = format(encoding) else {
        return 0;
    };
    if !engine::valid_rate(rate) || !(1..=2).contains(&channels) {
        return 0;
    }
    if !microphone_enabled() {
        return -1;
    }
    ((rate + 49) / 50) * channels * format.bytes() as i32
}

unsafe extern "C" fn setup(
    env: Env,
    object: Object,
    _weak: Object,
    attrs: Object,
    rate_array: Object,
    masks: Object,
    encoding: i32,
    buffer_bytes: i32,
    session_array: Object,
    _attribution: Object,
    native: i64,
    history_ms: i32,
    _hal_flags: i32,
) -> i32 {
    let Some(m) = METADATA.get() else {
        return SETUP_FAILED;
    };
    if !microphone_enabled()
        || native != 0
        || history_ms != 0
        || masks.is_null()
        || attrs.is_null()
        || rate_array.is_null()
        || session_array.is_null()
        || jni::array_length(env, rate_array) != 1
        || jni::array_length(env, session_array) != 1
        || jni::get_long(env, object, m.handle as Id) != 0
    {
        return SETUP_FAILED;
    }
    let Some(format) = format(encoding) else {
        return SETUP_FAILED;
    };
    let position = jni::call_int(env, masks, m.position_mask as Id, &[]);
    let index = jni::call_int(env, masks, m.index_mask as Id, &[]);
    let acn = jni::call_int(env, masks, m.acn_mask as Id, &[]);
    let source = jni::call_int(env, attrs, m.capture_preset as Id, &[]);
    if jni::exception_check(env) {
        return SETUP_FAILED;
    }
    if !matches!(source, 0 | 1 | 5 | 6 | 7 | 9 | 10) {
        return SETUP_FAILED;
    }
    let Some(channels) = channels(position, index, acn) else {
        return SETUP_FAILED;
    };
    let frame = usize::from(channels) * format.bytes();
    if buffer_bytes <= 0
        || buffer_bytes as usize > engine::MAX_BUFFER_BYTES
        || buffer_bytes as usize % frame != 0
    {
        return SETUP_FAILED;
    }
    let mut rate = [0];
    let mut session = [0];
    jni::get_ints(env, rate_array, 0, &mut rate);
    jni::get_ints(env, session_array, 0, &mut session);
    if jni::exception_check(env) {
        return SETUP_FAILED;
    }
    if rate[0] == 0 {
        rate[0] = DEFAULT_RATE;
    }
    if !engine::valid_rate(rate[0]) {
        return SETUP_FAILED;
    }
    let Ok(session) = engine::session(session[0]) else {
        return SETUP_FAILED;
    };
    let mut lock = RECORDERS.lock().unwrap_or_else(|e| e.into_inner());
    let registry = lock.get_or_insert_with(HashMap::new);
    if registry.len() >= MAX_RECORDERS {
        return SETUP_FAILED;
    }
    let id = engine::new_player();
    if id <= 0 {
        return SETUP_FAILED;
    }
    jni::set_ints(env, rate_array, &rate);
    jni::set_ints(env, session_array, &[session]);
    if jni::exception_check(env) {
        return SETUP_FAILED;
    }
    registry.insert(
        id,
        Arc::new(Recorder {
            id,
            rate: rate[0] as u32,
            channels,
            format,
            frames: (buffer_bytes as usize / frame) as i32,
            voice: source == 7,
            active: AtomicBool::new(false),
            released: AtomicBool::new(false),
            got_pcm: AtomicBool::new(false),
            transition: Mutex::new(()),
            stream: Mutex::new(None),
        }),
    );
    jni::set_long(env, object, m.handle as Id, i64::from(id));
    0
}

unsafe extern "C" fn start(env: Env, object: Object, event: i32, _session: i32) -> i32 {
    if event != 0 {
        return INVALID_OPERATION;
    }
    get(env, object).map_or(INVALID_OPERATION, |r| r.start())
}
unsafe extern "C" fn stop(env: Env, object: Object) {
    if let Some(r) = get(env, object) {
        r.stop(false);
    }
}
unsafe extern "C" fn release(env: Env, object: Object) {
    let Some(m) = METADATA.get() else {
        return;
    };
    let handle = m.handle as Id;
    let Ok(id) = i32::try_from(jni::get_long(env, object, handle)) else {
        return;
    };
    jni::set_long(env, object, handle, 0);
    let record = RECORDERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|r| r.remove(&id));
    if let Some(r) = record {
        r.stop(true);
    }
}

unsafe fn read_array(
    env: Env,
    object: Object,
    array: Object,
    start: i32,
    length: i32,
    blocking: u8,
    width: usize,
    format: Option<CaptureFormat>,
) -> Result<Vec<u8>, i32> {
    let recorder = get(env, object).ok_or(INVALID_OPERATION)?;
    if array.is_null()
        || start < 0
        || length < 0
        || start
            .checked_add(length)
            .is_none_or(|end| end > jni::array_length(env, array))
    {
        return Err(BAD_VALUE);
    }
    if format.is_some_and(|format| recorder.format != format) {
        return Err(INVALID_OPERATION);
    }
    recorder.read(length as usize, width, blocking != 0)
}

unsafe extern "C" fn read_bytes(
    env: Env,
    object: Object,
    array: Object,
    start: i32,
    length: i32,
    blocking: u8,
) -> i32 {
    match read_array(env, object, array, start, length, blocking, 1, None) {
        Ok(pcm) => {
            jni::set_bytes(env, array, start, &pcm);
            pcm.len() as i32
        }
        Err(status) => status,
    }
}
unsafe extern "C" fn read_shorts(
    env: Env,
    object: Object,
    array: Object,
    start: i32,
    length: i32,
    blocking: u8,
) -> i32 {
    match read_array(
        env,
        object,
        array,
        start,
        length,
        blocking,
        2,
        Some(CaptureFormat::S16),
    ) {
        Ok(pcm) => {
            let samples: Vec<_> = pcm
                .chunks_exact(2)
                .map(|p| i16::from_le_bytes([p[0], p[1]]))
                .collect();
            jni::set_shorts(env, array, start, &samples);
            samples.len() as i32
        }
        Err(status) => status,
    }
}
unsafe extern "C" fn read_floats(
    env: Env,
    object: Object,
    array: Object,
    start: i32,
    length: i32,
    blocking: u8,
) -> i32 {
    match read_array(
        env,
        object,
        array,
        start,
        length,
        blocking,
        4,
        Some(CaptureFormat::F32),
    ) {
        Ok(pcm) => {
            let samples: Vec<_> = pcm
                .chunks_exact(4)
                .map(|p| f32::from_le_bytes([p[0], p[1], p[2], p[3]]))
                .collect();
            jni::set_floats(env, array, start, &samples);
            samples.len() as i32
        }
        Err(status) => status,
    }
}
unsafe extern "C" fn read_direct(
    env: Env,
    object: Object,
    buffer: Object,
    length: i32,
    blocking: u8,
) -> i32 {
    let Some(m) = METADATA.get() else {
        return INVALID_OPERATION;
    };
    let Some(record) = get(env, object) else {
        return INVALID_OPERATION;
    };
    if length < 0 || !jni::is_instance(env, buffer, m.byte_buffer as Object) {
        return BAD_VALUE;
    }
    let capacity = jni::direct_capacity(env, buffer);
    if capacity < 0 {
        return 0;
    } // AudioRecord doesn't support heap buffers.
    if jni::call_boolean(env, buffer, m.read_only as Id) || jni::exception_check(env) {
        return BAD_VALUE;
    }
    let length = i64::from(length).min(capacity) as usize;
    if length == 0 {
        return 0;
    }
    let address = jni::direct_address(env, buffer).cast_mut();
    if address.is_null() {
        return BAD_VALUE;
    }
    match record.read(length, 1, blocking != 0) {
        Ok(pcm) => {
            std::ptr::copy_nonoverlapping(pcm.as_ptr(), address, pcm.len());
            pcm.len() as i32
        }
        Err(status) => status,
    }
}
unsafe extern "C" fn buffer_frames(env: Env, object: Object) -> i32 {
    get(env, object).map_or(INVALID_OPERATION, |r| r.frames)
}
unsafe extern "C" fn port_id(env: Env, object: Object) -> i32 {
    get(env, object).map_or(0, |r| r.id)
}
unsafe extern "C" fn no_routed_devices(env: Env, _: Object) -> Object {
    jni::new_int_array(env, 0)
}
unsafe extern "C" fn set_device(_: Env, _: Object, id: i32) -> u8 {
    u8::from(id == 0)
}
unsafe extern "C" fn no_callback(_: Env, _: Object) {}
unsafe extern "C" fn no_log_session(_: Env, _: Object, _: Object) {}
unsafe extern "C" fn no_metrics(_: Env, _: Object) -> Object {
    null_mut()
}
unsafe extern "C" fn default_zero(_: Env, _: Object) -> i32 {
    0
}
unsafe extern "C" fn unsupported_object_int(_: Env, _: Object, _: Object, _: i32) -> i32 {
    INVALID_OPERATION
}
unsafe extern "C" fn unsupported_object(_: Env, _: Object, _: Object) -> i32 {
    INVALID_OPERATION
}
unsafe extern "C" fn unsupported_int(_: Env, _: Object, _: i32) -> i32 {
    INVALID_OPERATION
}
unsafe extern "C" fn unsupported_float(_: Env, _: Object, _: JniFloat) -> i32 {
    INVALID_OPERATION
}
unsafe extern "C" fn unsupported_history(_: Env, _: Object, _: Object, _: i64) -> i32 {
    INVALID_OPERATION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api37_audio_record_native_table_matches_dex_audit() {
        contract::validate(
            &specs(),
            &super::super::runtime_contract::record_declarations(),
            true,
        )
        .unwrap();
    }

    #[test]
    fn native_input_layouts_and_read_alignment() {
        assert_eq!(channels(0x10, 0, 0), Some(1));
        assert_eq!(channels(0x0c, 3, 0), Some(2));
        assert_eq!(channels(0, 3, 0), Some(2));
        assert_eq!(channels(0x10, 3, 0), None);
        assert_eq!(channels(0x10, 0, 1), None);
        assert_eq!(wanted_bytes(3, 4, 2), 4);
        assert_eq!(wanted_bytes(3, 4, 1), 0);
        assert_eq!(wanted_bytes(usize::MAX, 8, 4), MAX_READ_BYTES);
    }
}
