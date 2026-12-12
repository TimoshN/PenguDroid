use std::collections::VecDeque;

const RECENT: usize = 16;
const PTS_TOLERANCE_US: u64 = 1_000;
const MAX_RECOVERY_STEP_US: u64 = 100_000;
// The MTK ARMv7 decoder can report an exact PTS from about 18 outputs ago.
// Keep enough history for high-FPS playback, bounded both by count and age.
const ARMV7_HISTORY: usize = 64;
const MAX_ARMV7_REPEAT_AGE_US: u64 = 500_000;

pub(super) fn history_limit(armv7: bool) -> usize {
    if armv7 {
        ARMV7_HISTORY
    } else {
        RECENT
    }
}

pub(super) fn output_position(
    pending: &VecDeque<(u64, u32)>,
    pts: u64,
    emitted: &VecDeque<u64>,
    armv7: bool,
) -> Option<usize> {
    if let Some(pos) = pending.iter().position(|(time, _)| *time == pts) {
        return Some(pos);
    }
    let (pos, _) = pending
        .iter()
        .enumerate()
        .min_by_key(|(_, (time, _))| time.abs_diff(pts))?;
    if pending[pos].0.abs_diff(pts) <= PTS_TOLERANCE_US {
        return Some(pos);
    }

    let last = *emitted.back()?;
    let recent = emitted
        .iter()
        .rev()
        .take(RECENT)
        .any(|time| time.abs_diff(pts) <= PTS_TOLERANCE_US);
    // Do not widen clock tolerance or accept an arbitrary backward timestamp.
    // Older values must exactly match a work completed on this same session.
    let known_armv7_repeat = armv7
        && last
            .checked_sub(pts)
            .is_some_and(|age| age <= MAX_ARMV7_REPEAT_AGE_US && emitted.contains(&pts));
    if !recent && !known_armv7_repeat {
        return None;
    }
    // Consume only the next display ordinal, never FIFO decode order (B frames).
    pending
        .iter()
        .enumerate()
        .filter(|(_, (time, _))| *time > last && *time - last <= MAX_RECOVERY_STEP_US)
        .min_by_key(|(_, (time, _))| *time)
        .map(|(pos, _)| pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post_seek() -> (VecDeque<(u64, u32)>, VecDeque<u64>) {
        let pending = [
            (10_383_322, 1519),
            (10_366_667, 1521),
            (10_433_322, 1522),
            (10_400_000, 1523),
            (10_416_667, 1524),
            (10_500_000, 1525),
            (10_466_667, 1526),
            (10_450_000, 1527),
        ]
        .into();
        let emitted = (0..=21).map(|i| 10_000_000 + i * 50_000 / 3).collect();
        (pending, emitted)
    }

    #[test]
    fn armv7_post_seek_stale_exact_stamp_uses_next_display_slot() {
        let (pending, emitted) = post_seek();
        assert_eq!(
            output_position(&pending, 10_050_000, &emitted, true),
            Some(1)
        );
        assert_eq!(output_position(&pending, 10_050_000, &emitted, false), None);
        assert_eq!(history_limit(true), 64);
        assert_eq!(history_limit(false), 16);
    }

    #[test]
    fn reject_unknown_stale_or_discontinuous_armv7_stamp() {
        let (pending, mut emitted) = post_seek();
        assert_eq!(output_position(&pending, 10_050_001, &emitted, true), None);
        emitted.push_front(9_000_000);
        assert_eq!(output_position(&pending, 9_000_000, &emitted, true), None);
        let gap = [(10_450_001, 1529)].into();
        assert_eq!(output_position(&gap, 10_050_000, &emitted, true), None);
        assert_eq!(
            output_position(&pending, 10_050_000, &VecDeque::new(), true),
            None
        );
    }

    #[test]
    fn prefer_pending_exact_then_near_match_and_keep_short_repeat_recovery() {
        let (pending, emitted) = post_seek();
        assert_eq!(
            output_position(&pending, 10_433_322, &emitted, true),
            Some(2)
        );
        assert_eq!(
            output_position(&pending, 10_433_333, &emitted, false),
            Some(2)
        );
        assert_eq!(
            output_position(&pending, 10_300_100, &emitted, false),
            Some(1)
        );
    }
}
