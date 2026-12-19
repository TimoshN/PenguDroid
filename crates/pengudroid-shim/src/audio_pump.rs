//! Audio callback timing is independent of blocking host writes. The producer
//! owns the clock, the writer owns the sink, and only owned PCM crosses over.
use crate::audio_clock_trace;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Cadence {
    next: Option<Instant>,
    fraction: u64,
}

impl Cadence {
    /// Charge callback cost and timer overshoot to the *current* period instead
    /// of adding them to every period. Do not replay a long suspension as a
    /// burst of catch-up callbacks. Rates are constant for a stream's lifetime.
    pub(crate) fn advance(&mut self, now: Instant, frames: u64, rate: u32) -> Instant {
        let scaled = frames * 1_000_000_000 + self.fraction;
        let period = Duration::from_nanos(scaled / u64::from(rate));
        self.fraction = scaled % u64::from(rate);
        let tolerance = (period * 2).min(Duration::from_millis(30));
        let base = self
            .next
            .filter(|&t| now.saturating_duration_since(t) <= tolerance)
            .unwrap_or(now);
        let due = base + period;
        self.next = Some(due);
        due
    }

    pub(crate) fn pause_for(&mut self, elapsed: Duration) {
        if let Some(t) = &mut self.next {
            *t += elapsed;
        }
    }
}

pub(crate) struct Output {
    tx: mpsc::SyncSender<Vec<u8>>,
    pending: Arc<AtomicUsize>,
    max_bytes: usize,
    drops: u32,
    id: u32,
}

impl Output {
    pub(crate) fn open(rate: u32, channels: u32, id: u32, name: &'static str) -> Option<Self> {
        // The tablet's PulseAudio server can ask for ~105 ms in one go.
        // This is a queue limit, not a prefill: send the first packet at once.
        let max_bytes = rate as usize * channels as usize * 2 * 120 / 1000;
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(64);
        let pending = Arc::new(AtomicUsize::new(0));
        let queued = Arc::clone(&pending);
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                audio_clock_trace::record("sink-opening", id, rate.into(), channels.into());
                let Some(mut output) = crate::spawn_sink(rate, channels) else {
                    audio_clock_trace::record("no-sink", id, 0, 0);
                    return;
                };
                // A helper process can exit between spawn and write. Block SIGPIPE
                // on its writer alone (after spawn), so write returns EPIPE.
                #[cfg(target_os = "linux")]
                if output.backend() != crate::AudioBackend::PulseAudio {
                    let mask = 1u64 << (libc::SIGPIPE - 1);
                    unsafe {
                        libc::syscall(
                            libc::SYS_rt_sigprocmask,
                            libc::SIG_BLOCK,
                            &mask,
                            std::ptr::null_mut::<u64>(),
                            8usize,
                        );
                    }
                }
                audio_clock_trace::record("sink-open", id, 0, 0);
                for (i, buf) in rx.into_iter().enumerate() {
                    queued.fetch_sub(buf.len(), Relaxed);
                    if let Err(e) = output.write_all(&buf) {
                        audio_clock_trace::record(
                            "sink-error",
                            id,
                            e.raw_os_error().unwrap_or(-1).into(),
                            0,
                        );
                        return;
                    }
                    if i % 256 == 0 {
                        audio_clock_trace::record("sink-write", id, i as i64 + 1, buf.len() as i64);
                    }
                }
            })
            .ok()?;
        Some(Self {
            tx,
            pending,
            max_bytes,
            drops: 0,
            id,
        })
    }

    /// Never wait for a server or helper on the callback thread. One packet
    /// larger than the normal cap can be sent when the queue is empty.
    pub(crate) fn submit(&mut self, pcm: Vec<u8>) -> bool {
        let n = pcm.len();
        let queued = self.pending.load(Relaxed);
        if queued == 0 || n <= self.max_bytes.saturating_sub(queued) {
            self.pending.fetch_add(n, Relaxed);
            if self.tx.try_send(pcm).is_ok() {
                return true;
            }
            self.pending.fetch_sub(n, Relaxed);
        }
        self.drops = self.drops.saturating_add(1);
        if self.drops.is_power_of_two() {
            audio_clock_trace::record("sink-overrun", self.id, self.drops.into(), queued as i64);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cadence_absorbs_refill_cost_and_fractional_periods() {
        for (rate, frames) in [(48_000, 480), (44_100, 512)] {
            let mut clock = Cadence::default();
            let start = Instant::now();
            let mut now = start;
            for i in 1..=1000 {
                let due = clock.advance(now, frames, rate);
                assert_eq!(
                    due - start,
                    Duration::from_nanos(i * frames * 1_000_000_000 / u64::from(rate))
                );
                now = due + Duration::from_millis(1);
            }
        }
    }

    #[test]
    fn cadence_excludes_pause_and_rebases_after_stall() {
        let mut clock = Cadence::default();
        let start = Instant::now();
        let first = clock.advance(start, 480, 48_000);
        let pause = Duration::from_millis(300);
        clock.pause_for(pause);
        assert_eq!(
            clock.advance(first + pause, 480, 48_000),
            start + Duration::from_millis(320)
        );
        let late = start + Duration::from_secs(3);
        assert_eq!(
            clock.advance(late, 480, 48_000),
            late + Duration::from_millis(10)
        );
    }

    #[test]
    fn bounded_queue_does_not_block_or_reorder_on_stalled_output() {
        let (tx, rx) = mpsc::sync_channel(64);
        let mut out = Output {
            tx,
            pending: Arc::new(AtomicUsize::new(0)),
            max_bytes: 12 * 1920,
            drops: 0,
            id: 0,
        };
        for i in 0..12 {
            assert!(out.submit(vec![i; 1920]));
        }
        assert!(!out.submit(vec![13; 1920]));
        for i in 0..12 {
            assert_eq!(rx.try_recv().unwrap(), vec![i; 1920]);
        }
        assert_eq!(out.drops, 1);
    }
}
