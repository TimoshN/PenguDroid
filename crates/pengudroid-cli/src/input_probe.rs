//! Opt-in UI diagnostics share the input pump's JNI references. Schedule each
//! step relative to the preceding one instead of sleeping on the input thread.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq)]
pub(super) enum Step {
    Tap(usize, f32, f32),
    Text(String),
    Release(f32, f32, i64),
    Surface(u32),
}

pub(super) struct Probe {
    steps: VecDeque<(Duration, Step)>,
    since: Instant,
    pub verbose: bool,
}

impl Probe {
    pub fn from_env() -> Option<Self> {
        let taps = std::env::var("PENGUDROID_SYNTH_CLICK").unwrap_or_default();
        let text = std::env::var("PENGUDROID_CLICK_TEXT").ok();
        let verbose = std::env::var_os("PENGUDROID_PROBE_VIEWS").is_some();
        if taps.is_empty()
            && text.is_none()
            && !verbose
            && std::env::var_os("PENGUDROID_FORCE_SURFACE").is_none()
        {
            return None;
        }
        let delay = std::env::var("PENGUDROID_PROBE_DELAY")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(12_000);
        Some(Self::new(&taps, text.as_deref(), verbose, delay))
    }

    fn new(taps: &str, text: Option<&str>, verbose: bool, delay: u64) -> Self {
        let mut steps = VecDeque::new();
        for item in taps.split(';') {
            let (coords, ms) = item.split_once('@').unwrap_or((item, ""));
            let mut parts = coords
                .split(',')
                .filter_map(|p| p.trim().parse::<f32>().ok());
            if let (Some(x), Some(y)) = (parts.next(), parts.next()) {
                let wait = Duration::from_millis(ms.trim().parse().unwrap_or(8000));
                steps.push_back((wait, Step::Tap(steps.len(), x, y)));
            }
        }
        if let Some(item) = text {
            let (needle, ms) = item.split_once('@').unwrap_or((item, ""));
            if !needle.trim().is_empty() {
                let wait = Duration::from_millis(ms.trim().parse().unwrap_or(3000));
                steps.push_back((wait, Step::Text(needle.trim().to_owned())));
            }
        }
        // A collapsed SurfaceView may need multiple traversals before it has
        // a measured frame. Keep the existing four passes, even without taps.
        steps.push_back((Duration::from_millis(delay), Step::Surface(1)));
        for pass in 2..=4 {
            steps.push_back((Duration::from_millis(1500), Step::Surface(pass)));
        }
        Self {
            steps,
            since: Instant::now(),
            verbose,
        }
    }

    pub fn pressed(&mut self, x: f32, y: f32, down: i64) {
        self.steps
            .push_front((Duration::from_millis(80), Step::Release(x, y, down)));
        self.since = Instant::now();
    }

    pub fn poll(&mut self, now: Instant) -> Option<Step> {
        if now.duration_since(self.since) < self.steps.front()?.0 {
            return None;
        }
        self.since = now;
        self.steps.pop_front().map(|(_, step)| step)
    }

    // A real gesture takes ownership of the window. Never replay a scripted
    // tap over a screen the user may have navigated to in the meantime.
    pub fn interrupt(&mut self) -> Option<i64> {
        let down = match self.steps.front() {
            Some((_, Step::Release(_, _, down))) => Some(*down),
            _ => None,
        };
        self.steps
            .retain(|(_, step)| matches!(step, Step::Surface(_)));
        down
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_and_surface_passes_are_polled_without_waiting() {
        let mut p = Probe::new("48,116@23500", Some("menu@4500"), false, 12000);
        let start = p.since;
        assert_eq!(p.poll(start), None);
        assert_eq!(
            p.poll(start + Duration::from_millis(23500)),
            Some(Step::Tap(0, 48., 116.))
        );
        p.pressed(48., 116., 100);
        let down = p.since;
        assert_eq!(p.poll(down + Duration::from_millis(79)), None);
        assert_eq!(
            p.poll(down + Duration::from_millis(80)),
            Some(Step::Release(48., 116., 100))
        );
        assert_eq!(
            p.poll(down + Duration::from_millis(4580)),
            Some(Step::Text("menu".into()))
        );
        assert_eq!(
            p.poll(down + Duration::from_millis(16580)),
            Some(Step::Surface(1))
        );
    }

    #[test]
    fn real_input_cancels_pending_taps_but_keeps_surface_checks() {
        let mut p = Probe::new("8,9;10,11", Some("menu"), false, 12000);
        p.pressed(1., 2., 1234);
        assert_eq!(p.interrupt(), Some(1234));
        assert_eq!(p.interrupt(), None);
        assert_eq!(
            p.poll(p.since + Duration::from_secs(12)),
            Some(Step::Surface(1))
        );
    }
}
