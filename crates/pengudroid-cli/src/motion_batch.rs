//! Bounded single-pointer MOVE history for the Qt input pump. The pump keeps
//! polling: a batch never sleeps the thread or delays a button/key boundary.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Sample {
    pub time: i64,
    pub x: f32,
    pub y: f32,
}

const MAX_SAMPLES: usize = 16;

pub(super) struct MotionBatch {
    interval_ms: u64,
    next_ms: u64,
    surface: Option<u32>,
    samples: Vec<Sample>,
}

impl MotionBatch {
    pub fn new(interval_ms: u64) -> Self {
        Self {
            interval_ms,
            next_ms: 0,
            surface: None,
            samples: Vec::with_capacity(MAX_SAMPLES),
        }
    }

    /// None means idle, not a gesture boundary. Keep the deadline anchored
    /// to the first move rather than postponing it on each new sample.
    pub fn poll(&mut self, now_ms: u64, event: Option<(u32, u32)>) -> &[Sample] {
        let boundary = event.is_some_and(|(surface, tag)| {
            tag != 3 || self.surface.is_some_and(|old| surface != old)
        });
        if boundary {
            self.next_ms = 0;
            self.surface = None;
        } else if self.samples.is_empty()
            || (now_ms < self.next_ms && self.samples.len() < MAX_SAMPLES)
        {
            return &[];
        } else {
            self.next_ms = now_ms + self.interval_ms;
        }
        &self.samples
    }

    pub fn pending(&self) -> bool {
        !self.samples.is_empty()
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    pub fn push(&mut self, surface: u32, sample: Sample) {
        self.surface = Some(surface);
        self.samples.push(sample);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(time: i64) -> Sample {
        Sample {
            time,
            x: time as f32,
            y: 1.0,
        }
    }

    #[test]
    fn first_move_is_immediate_then_idle_flushes_ordered_history() {
        let mut batch = MotionBatch::new(40);
        batch.push(1, point(10));
        assert_eq!(batch.poll(10, None), &[point(10)]);
        batch.clear();
        assert!(!batch.pending());
        batch.push(1, point(20));
        assert!(batch.poll(30, Some((1, 3))).is_empty());
        assert!(batch.pending());
        batch.push(1, point(30));
        assert!(batch.poll(49, None).is_empty());
        assert_eq!(batch.poll(50, None), &[point(20), point(30)]);
    }

    #[test]
    fn long_burst_cannot_grow_without_bound() {
        let mut batch = MotionBatch::new(40);
        batch.push(1, point(1));
        assert_eq!(batch.poll(1, None).len(), 1);
        batch.clear();
        for n in 2..18 {
            assert!(batch.poll(n, Some((1, 3))).is_empty());
            batch.push(1, point(n as i64));
        }
        let history = batch.poll(18, Some((1, 3)));
        assert_eq!(history.len(), 16);
        assert_eq!(history.last(), Some(&point(17)));
    }

    #[test]
    fn button_leave_key_and_surface_change_flush_before_the_boundary() {
        for boundary in [(1, 4), (1, 2), (1, 6), (2, 3)] {
            let mut batch = MotionBatch::new(40);
            batch.push(1, point(1));
            assert_eq!(batch.poll(1, None).len(), 1);
            batch.clear();
            batch.push(1, point(3));
            assert_eq!(batch.poll(4, Some(boundary)), &[point(3)]);
            batch.clear();
            assert!(batch.poll(5, None).is_empty());
            batch.push(2, point(6));
            assert_eq!(batch.poll(6, None), &[point(6)]);
        }
    }
}
