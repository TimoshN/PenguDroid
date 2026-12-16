use std::collections::VecDeque;

const RECENT: usize = 16;
const PTS_TOLERANCE_US: u64 = 1_000;
const MAX_RECOVERY_STEP_US: u64 = 100_000;
// MT6765 can repeat an old PTS 108 outputs later at 60 fps. Retain two
// seconds at that rate, but never carry recovery across a timeline gap.
pub(super) const HISTORY_LIMIT: usize = 128;
const MAX_REPEAT_AGE_US: u64 = 2_000_000;

fn known_repeat(emitted: &VecDeque<u64>, pts: u64, last: u64) -> bool {
    if pts > last || last - pts > MAX_REPEAT_AGE_US {
        return false;
    }
    let mut next = last;
    for &time in emitted.iter().rev() {
        if time > next || next - time > MAX_RECOVERY_STEP_US {
            return false;
        }
        if time == pts {
            return true;
        }
        next = time;
    }
    false
}

pub(super) fn output_position(
    pending: &VecDeque<(u64, u32)>,
    pts: u64,
    emitted: &VecDeque<u64>,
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
    if !recent && !known_repeat(emitted, pts, last) {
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
    fn post_seek_stale_exact_stamp_uses_next_display_slot() {
        let (pending, emitted) = post_seek();
        assert_eq!(output_position(&pending, 10_050_000, &emitted), Some(1));
    }

    #[test]
    fn mtk_long_repeat_uses_display_order_only_in_continuous_history() {
        // MaxNext, 1920x810 @ 60 Hz. The vendor timestamps alternate
        // between the three rounded fractional offsets shown in the log.
        let emitted: VecDeque<_> = (177 - HISTORY_LIMIT..177)
            .map(|n| 10_000_000 + n as u64 / 3 * 50_000 + [0, 16_667, 33_322][n % 3])
            .collect();
        let pending = [(12_966_667, 585), (12_950_000, 587), (12_983_322, 588)].into();
        assert_eq!(emitted.back(), Some(&12_933_322));
        assert_eq!(output_position(&pending, 11_133_322, &emitted), Some(1));
        assert_eq!(output_position(&pending, 11_133_323, &emitted), None);
        assert_eq!(output_position(&pending, 10_933_322, &emitted), Some(1));
        assert_eq!(output_position(&pending, 10_916_667, &emitted), None);
        let mut interrupted = emitted;
        interrupted.drain(45..55);
        assert_eq!(output_position(&pending, 11_133_322, &interrupted), None);
    }

    #[test]
    fn reject_unknown_stale_or_discontinuous_stamp() {
        let (pending, mut emitted) = post_seek();
        assert_eq!(output_position(&pending, 10_050_001, &emitted), None);
        emitted.push_front(9_000_000);
        assert_eq!(output_position(&pending, 9_000_000, &emitted), None);
        let gap = [(10_450_001, 1529)].into();
        assert_eq!(output_position(&gap, 10_050_000, &emitted), None);
        assert_eq!(
            output_position(&pending, 10_050_000, &VecDeque::new()),
            None
        );
    }

    #[test]
    fn prefer_pending_exact_then_near_match_and_keep_short_repeat_recovery() {
        let (pending, emitted) = post_seek();
        assert_eq!(output_position(&pending, 10_433_322, &emitted), Some(2));
        assert_eq!(output_position(&pending, 10_433_333, &emitted), Some(2));
        assert_eq!(output_position(&pending, 10_300_100, &emitted), Some(1));
    }
}
