//! OpenSL PCM queue. A successful Enqueue does not mean the buffer has
//! finished playing. In particular CRI refills the queue *from* its callback.
//! Complete buffers on a paced thread, outside the queue lock, and retain no
//! pointers to guest PCM. SLBufferQueue and AndroidSimpleBufferQueue use the
//! same four methods and the same two-u32 state layout.

use super::{
    audio_clock_trace, itf_owner, SlBqCallback, SL_PLAYSTATE_PLAYING, SL_PLAYSTATE_STOPPED,
    SL_RESULT_PARAMETER_INVALID as INVALID, SL_RESULT_SUCCESS as OK,
};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

const BUFFER_INSUFFICIENT: u32 = 7;
const RESOURCE_ERROR: u32 = 4;
const PRECONDITIONS_VIOLATED: u32 = 1;

#[derive(Default, Copy, Clone)]
struct Volume {
    level: i16,
    mute: u32,
    enabled: u32,
    pan: i16,
}

impl Volume {
    fn apply(self, pcm: &mut [u8], channels: u32) {
        if self.mute != 0 || self.level == i16::MIN {
            pcm.fill(0);
            return;
        }
        let pan = if self.enabled != 0 && channels == 2 {
            f32::from(self.pan) / 1000.
        } else {
            0.
        };
        if self.level == 0 && pan == 0. {
            return;
        }
        // SLmillibel is one hundredth of a dB. The sink consumes S16LE.
        let gain = 10f32.powf(f32::from(self.level) / 2000.);
        let gains = [gain * (1. - pan.max(0.)), gain * (1. + pan.min(0.))];
        for (i, s) in pcm.chunks_exact_mut(2).enumerate() {
            let x = i16::from_le_bytes([s[0], s[1]]);
            let sample = super::round_pcm16(f32::from(x) * gains[i % 2]);
            s.copy_from_slice(&sample.to_le_bytes());
        }
    }
}

#[derive(Default, Copy, Clone)]
struct Callback {
    function: SlBqCallback,
    // Opaque guest callback arguments. Destroy waits for the worker before
    // freeing the interface. A self-destroying callback is the final call.
    interface: usize,
    context: usize,
}

struct State {
    play: u32,
    closed: bool,
    generation: u64,
    count: u32,
    index: u32,
    frames: u64,
    pending: VecDeque<Vec<u8>>,
    callback: Callback,
    volume: Volume,
}
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    rate: u32,
    channels: u32,
}
impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn run(&self) {
        audio_clock_trace::record("opensl-worker", 0, self.rate.into(), self.channels.into());
        #[cfg(not(test))]
        let mut sink =
            crate::audio_pump::Output::open(self.rate, self.channels, 0, "OpenSL-output");
        let mut cadence = crate::audio_pump::Cadence::default();
        loop {
            let mut s = self.lock();
            while !s.closed && (s.play != SL_PLAYSTATE_PLAYING || s.pending.is_empty()) {
                // A genuinely empty queue starts a new timeline. Refills from
                // the callback below are already present when we get here.
                cadence = crate::audio_pump::Cadence::default();
                s = self.wake.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            if s.closed {
                return;
            }
            let generation = s.generation;
            let mut buffer = s.pending.pop_front().unwrap();
            let volume = s.volume;
            drop(s);
            let frames = buffer.len() as u64 / (2 * u64::from(self.channels));
            let mut due = cadence.advance(Instant::now(), frames, self.rate);
            volume.apply(&mut buffer, self.channels);
            #[cfg(not(test))]
            if let Some(output) = sink.as_mut() {
                output.submit(buffer);
            }
            let mut s = self.lock();
            while !s.closed && s.generation == generation {
                if s.play != SL_PLAYSTATE_PLAYING {
                    let paused = Instant::now();
                    s = self.wake.wait(s).unwrap_or_else(|e| e.into_inner());
                    let elapsed = paused.elapsed();
                    cadence.pause_for(elapsed);
                    due += elapsed;
                } else {
                    let remaining = due.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    (s, _) = self
                        .wake
                        .wait_timeout(s, remaining)
                        .unwrap_or_else(|e| e.into_inner());
                }
            }
            if s.closed {
                return;
            }
            if generation != s.generation {
                cadence = crate::audio_pump::Cadence::default();
                continue;
            }
            s.count -= 1;
            s.index = s.index.wrapping_add(1);
            s.frames = s.frames.saturating_add(frames);
            let cb = s.callback;
            let index = s.index;
            let position = s.frames;
            drop(s);
            if index <= 4 || index % 128 == 0 {
                audio_clock_trace::record("opensl-complete", 0, index.into(), position as i64);
            }
            if let Some(f) = cb.function {
                unsafe { f(cb.interface as *mut c_void, cb.context as *mut c_void) }
            }
        }
    }
}

pub(super) struct Queue {
    inner: Arc<Shared>,
    worker: Mutex<Option<JoinHandle<()>>>,
    pub(super) capacity: u32,
}
impl Queue {
    pub(super) fn new(rate: u32, channels: u32) -> Self {
        Self {
            inner: Arc::new(Shared {
                state: Mutex::new(State {
                    play: SL_PLAYSTATE_STOPPED,
                    closed: false,
                    generation: 0,
                    count: 0,
                    index: 0,
                    frames: 0,
                    pending: VecDeque::new(),
                    callback: Callback::default(),
                    volume: Volume::default(),
                }),
                wake: Condvar::new(),
                rate,
                channels,
            }),
            worker: Mutex::new(None),
            capacity: 2,
        }
    }
    pub(super) fn enqueue(&self, pcm: &[u8]) -> u32 {
        if pcm.is_empty() || pcm.len() % (self.inner.channels as usize * 2) != 0 {
            return INVALID;
        }
        let mut s = self.inner.lock();
        if s.closed {
            return PRECONDITIONS_VIOLATED;
        }
        if s.count >= self.capacity {
            return BUFFER_INSUFFICIENT;
        }
        let mut data = Vec::new();
        if data.try_reserve_exact(pcm.len()).is_err() {
            return RESOURCE_ERROR;
        }
        data.extend_from_slice(pcm);
        let mut worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if worker.is_none() {
            let inner = Arc::clone(&self.inner);
            audio_clock_trace::record("opensl-spawn", 0, pcm.len() as i64, self.capacity.into());
            let handle = match std::thread::Builder::new()
                .name("OpenSL-PCM".into())
                .spawn(move || inner.run())
            {
                Ok(handle) => handle,
                Err(err) => {
                    audio_clock_trace::record(
                        "opensl-spawn-failed",
                        0,
                        err.raw_os_error().unwrap_or(-1).into(),
                        0,
                    );
                    return RESOURCE_ERROR;
                }
            };
            audio_clock_trace::record("opensl-spawned", 0, 0, 0);
            *worker = Some(handle);
        }
        s.pending.push_back(data);
        s.count += 1;
        if s.index < 4 {
            audio_clock_trace::record("opensl-enqueued", 0, s.count.into(), pcm.len() as i64);
        }
        self.inner.wake.notify_one();
        OK
    }
    pub(super) fn clear(&self) {
        let mut s = self.inner.lock();
        s.generation = s.generation.wrapping_add(1);
        s.pending.clear();
        s.count = 0;
        s.index = 0;
        s.frames = 0;
        self.inner.wake.notify_all();
    }
    pub(super) fn register(
        &self,
        interface: *mut c_void,
        function: SlBqCallback,
        context: *mut c_void,
    ) {
        self.inner.lock().callback = Callback {
            interface: interface as usize,
            function,
            context: context as usize,
        };
    }
    pub(super) fn set_play(&self, play: u32) -> u32 {
        if !(SL_PLAYSTATE_STOPPED..=SL_PLAYSTATE_PLAYING).contains(&play) {
            return INVALID;
        }
        let mut s = self.inner.lock();
        s.play = play;
        if play == SL_PLAYSTATE_STOPPED {
            s.frames = 0;
        }
        self.inner.wake.notify_all();
        OK
    }
    pub(super) fn play(&self) -> u32 {
        self.inner.lock().play
    }
    pub(super) fn state(&self) -> (u32, u32) {
        let s = self.inner.lock();
        (s.count, s.index)
    }
    pub(super) fn position(&self) -> u32 {
        (self.inner.lock().frames.saturating_mul(1000) / u64::from(self.inner.rate)) as u32
    }
    pub(super) fn shutdown(&self) {
        self.inner.lock().closed = true;
        self.inner.wake.notify_all();
        let handle = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = handle {
            if h.thread().id() != std::thread::current().id() {
                let _ = h.join();
            }
        }
    }
}

// SLVolumeItf, in Khronos order. Expose a unity maximum (0 mB) so gain
// cannot clip and never alter the source PCM buffer owned by the guest.
#[repr(C)]
struct VolumeItf {
    level: unsafe extern "C" fn(*mut c_void, i16) -> u32,
    get_level: unsafe extern "C" fn(*mut c_void, *mut i16) -> u32,
    max: unsafe extern "C" fn(*mut c_void, *mut i16) -> u32,
    mute: unsafe extern "C" fn(*mut c_void, u32) -> u32,
    get_mute: unsafe extern "C" fn(*mut c_void, *mut u32) -> u32,
    enable: unsafe extern "C" fn(*mut c_void, u32) -> u32,
    enabled: unsafe extern "C" fn(*mut c_void, *mut u32) -> u32,
    pan: unsafe extern "C" fn(*mut c_void, i16) -> u32,
    get_pan: unsafe extern "C" fn(*mut c_void, *mut i16) -> u32,
}
macro_rules! control {
    ($set:ident,$get:ident,$field:ident,$ty:ty,$range:expr) => {
        unsafe extern "C" fn $set(this: *mut c_void, value: $ty) -> u32 {
            let obj = itf_owner(this);
            if obj.is_null() || !($range).contains(&value) {
                return INVALID;
            }
            (*obj).queue.inner.lock().volume.$field = value;
            OK
        }
        unsafe extern "C" fn $get(this: *mut c_void, value: *mut $ty) -> u32 {
            let obj = itf_owner(this);
            if obj.is_null() || value.is_null() {
                return INVALID;
            }
            *value = (*obj).queue.inner.lock().volume.$field;
            OK
        }
    };
}
control!(level, get_level, level, i16, i16::MIN..=0);
control!(mute, get_mute, mute, u32, 0..=1);
control!(enable, enabled, enabled, u32, 0..=1);
control!(pan, get_pan, pan, i16, -1000..=1000);
unsafe extern "C" fn max(this: *mut c_void, value: *mut i16) -> u32 {
    if itf_owner(this).is_null() || value.is_null() {
        return INVALID;
    }
    *value = 0;
    OK
}
static VOLUME: VolumeItf = VolumeItf {
    level,
    get_level,
    max,
    mute,
    get_mute,
    enable,
    enabled,
    pan,
    get_pan,
};
pub(super) fn volume_vtable() -> *const c_void {
    std::ptr::addr_of!(VOLUME).cast()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bq_enqueue, bq_register_callback, make_object, obj_destroy, obj_get_interface, obj_of,
        ObjKind, SL_IID_BUFFERQUEUE, SL_IID_VOLUME,
    };
    use std::ptr::null_mut;
    use std::sync::mpsc;

    #[test]
    fn opensl_volume_gains_mute_and_balance() {
        unsafe {
            let player = make_object(ObjKind::AudioPlayer, 48000, 2);
            let mut itf = null_mut();
            assert_eq!(
                obj_get_interface(player, SL_IID_VOLUME.0.cast(), &mut itf),
                OK
            );
            let vt = &**itf.cast::<*const VolumeItf>();
            let mut value = 1;
            assert_eq!((vt.max)(itf, &mut value), OK);
            assert_eq!(value, 0);
            assert_eq!((vt.level)(itf, 1), INVALID);
            assert_eq!((vt.level)(itf, -2000), OK);
            assert_eq!((vt.get_level)(itf, &mut value), OK);
            assert_eq!(value, -2000);
            let input = [10000i16.to_le_bytes(), (-10000i16).to_le_bytes()].concat();
            let apply = || {
                let mut pcm = input.clone();
                (*obj_of(player))
                    .queue
                    .inner
                    .lock()
                    .volume
                    .apply(&mut pcm, 2);
                [
                    i16::from_le_bytes([pcm[0], pcm[1]]),
                    i16::from_le_bytes([pcm[2], pcm[3]]),
                ]
            };
            assert_eq!(apply(), [1000, -1000]);
            assert_eq!((vt.enable)(itf, 1), OK);
            assert_eq!((vt.pan)(itf, 1001), INVALID);
            assert_eq!((vt.pan)(itf, -1000), OK);
            assert_eq!(apply(), [1000, 0]);
            assert_eq!((vt.mute)(itf, 1), OK);
            assert_eq!(apply(), [0, 0]);
            obj_destroy(player);
        }
    }

    type Report = (u32, u32, u32, u32);
    unsafe extern "C" fn refill(itf: *mut c_void, context: *mut c_void) {
        let owner = itf_owner(itf);
        let q = &(*owner).queue;
        let (count, index) = q.state();
        let pcm = [0u8; 1920]; // 10 ms of stereo, 48 kHz
        let result = if index < 4 {
            bq_enqueue(itf, pcm.as_ptr().cast(), pcm.len() as u32)
        } else {
            OK
        };
        let _ =
            (*context.cast::<mpsc::Sender<Report>>()).send((count, index, q.position(), result));
    }
    #[test]
    fn opensl_callback_refills_until_drained() {
        unsafe {
            let player = make_object(ObjKind::AudioPlayer, 48000, 2);
            let mut itf = null_mut();
            assert_eq!(
                obj_get_interface(player, SL_IID_BUFFERQUEUE.0.cast(), &mut itf),
                OK
            );
            let (mut tx, rx) = mpsc::channel::<Report>();
            let q = &(*obj_of(player)).queue;
            assert_eq!(
                bq_register_callback(itf, Some(refill), std::ptr::addr_of_mut!(tx).cast()),
                OK
            );
            let pcm = [0u8; 1920];
            assert_eq!(q.enqueue(&pcm), OK);
            assert_eq!(q.enqueue(&pcm), OK);
            assert_eq!(q.enqueue(&pcm), BUFFER_INSUFFICIENT);
            assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
            q.clear();
            assert_eq!(q.state(), (0, 0));
            assert_eq!(q.set_play(2), OK);
            assert_eq!(q.enqueue(&pcm), OK);
            assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
            assert_eq!(q.set_play(SL_PLAYSTATE_PLAYING), OK);
            for i in 1..=4 {
                assert_eq!(
                    rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                    (0, i, i * 10, OK)
                );
            }
            assert_eq!(q.state(), (0, 4));
            assert_eq!(q.set_play(SL_PLAYSTATE_STOPPED), OK);
            assert_eq!(q.position(), 0);
            obj_destroy(player);
        }
    }
}
