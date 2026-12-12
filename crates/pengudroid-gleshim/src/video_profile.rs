//! Opt-in, low-volume timings for the software decoder → TextureView path.
use std::{
    cell::RefCell,
    collections::HashMap,
    sync::OnceLock,
    time::{Duration, Instant},
};

pub(super) fn start() -> Option<Instant> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    (*ENABLED.get_or_init(|| super::env_truthy("PENGUDROID_PROFILE_VIDEO"))).then(Instant::now)
}

#[derive(Default)]
struct Window {
    first: Option<Instant>,
    frames: u32,
    total: Duration,
    peak: Duration,
    parts: [Duration; 6],
}

/// Aggregate independently per thread, size and stage; do not serialize the
/// decoder and renderer on a profiling lock. Rates are completion rates, not
/// scanout FPS. The first call anchors the window and is not counted.
pub(super) fn record(
    stage: &'static str,
    size: (u32, u32),
    started: Option<Instant>,
    parts: Option<[Duration; 6]>,
) {
    let Some(started) = started else { return };
    type Key = (&'static str, (u32, u32));
    thread_local! {
        static WINDOWS: RefCell<HashMap<Key, Window>> = RefCell::new(HashMap::new());
    }
    let now = Instant::now();
    WINDOWS.with(|windows| {
        let mut windows = windows.borrow_mut();
        if windows.len() >= 48 && !windows.contains_key(&(stage, size)) {
            windows.clear();
        }
        let w = windows.entry((stage, size)).or_default();
        let first = *w.first.get_or_insert(now);
        if first == now {
            return;
        }
        let frame = now.saturating_duration_since(started);
        w.frames += 1;
        w.total += frame;
        w.peak = w.peak.max(frame);
        if let Some(parts) = parts {
            for (sum, part) in w.parts.iter_mut().zip(parts) {
                *sum += part;
            }
        }
        let elapsed = now.duration_since(first);
        if elapsed < Duration::from_secs(2) {
            return;
        }
        let mean_ms = |time: Duration| time.as_secs_f64() * 1000.0 / f64::from(w.frames);
        let breakdown = parts.map(|_| {
            let [read, dequeue, fence, transfer, finish, queue] = w.parts.map(mean_ms);
            format!(" read_ms={read:.2} dequeue_ms={dequeue:.2} fence_ms={fence:.2} transfer_ms={transfer:.2} finish_ms={finish:.2} queue_ms={queue:.2}")
        });
        let (width, height) = size;
        eprintln!(
            "[video-profile] {stage} {width}x{height} n={} window_ms={:.1} rate={:.1} total_ms={:.2} peak_ms={:.2}{}",
            w.frames,
            elapsed.as_secs_f64() * 1000.0,
            f64::from(w.frames) / elapsed.as_secs_f64(),
            mean_ms(w.total),
            w.peak.as_secs_f64() * 1000.0,
            breakdown.as_deref().unwrap_or(""),
        );
        *w = Window { first: Some(now), ..Window::default() };
    });
}

pub(super) fn elapsed(started: Option<Instant>) -> Duration {
    started.map_or(Duration::ZERO, |started| started.elapsed())
}
