#!/usr/bin/env python3
"""Summarize a profiled Qt-host run (ui.log and guest launch log deltas).

Contact rates count successful async presents / Qt swaps per surface, not
idle time or scanout. Qt samples are reported in 60-frame batches, so a touch
with partial Qt coverage is excluded from Qt rates, not treated as 0 FPS.
The first 500 ms after UP are reported separately for long enough pauses.
Stage timings and replacement counts cover whole log batches, including
warm-up and fling frames. Do not sum layer rates: one swap can update both.
"""

import argparse
import bisect
import math
from pathlib import Path
import re
import statistics


BUTTON = re.compile(r"\[gleshim:input\] ts=(\d+) (recv|poll) PointerButton \{ button: 272, pressed: (true|false)")
MOTION = re.compile(r"\[gleshim:input\] ts=(\d+) poll PointerMotion")
PRESENT = re.compile(r"\[gleshim:async\] ts=(\d+) frame=(\d+) success=true touch_seq=(\d+) kind=(\w+) touch_to_present_ms=(\d+) fence_wait_us=(\d+) present_us=(\d+)")
TOUCH = re.compile(r"touch (down|up) slot=\d+ .* mono_us=([1-9]\d*)")
HEAP = re.compile(r"\[gleshim:heap\] surface=(\d+) alloc_us=(\d+) setup_us=(\d+) finish_us=(\d+) ipc_us=(\d+) pace_us=(\d+) swap_us=(\d+)")
HEAP_ASYNC = re.compile(r"\[gleshim:heap-async\] surface=(\d+) alloc_us=(\d+) setup_us=(\d+) wait_us=(\d+) ipc_us=(\d+)")
MOVE_BATCH = re.compile(r"input: MOVE batch n=(\d+) latest_age_ms=(\d+)")
PROFILE = re.compile(r"guest-(?:frame-profile|layer-profile surface=(\d+)) received=(\d+) replaced=(\d+) samples_us=queue/import/swap(/mono)? (.*)")


def gestures(boundaries):
    start = None
    result = []
    for down, ts in boundaries:
        if down:
            start = ts
        else:
            if start is not None and ts > start:
                result.append((start, ts))
            start = None
    return result


def latency(starts, ends, max_ms):
    """Match consecutive boundaries without reusing one or crossing the next."""
    result = []
    j = 0
    for i, (down, start) in enumerate(starts):
        cutoff = min(start + max_ms, starts[i + 1][1]) if i + 1 < len(starts) else start + max_ms
        while j < len(ends) and ends[j][1] < start - 1:  # guest times are truncated to ms
            j += 1
        if j < len(ends) and ends[j][0] == down and ends[j][1] < cutoff:
            result.append(max(0, ends[j][1] - start))
            j += 1
    return result


def timing(values):
    if not values:
        return "n/a"
    ordered = sorted(values)
    return (f"{statistics.median(ordered):.2f}/{ordered[math.ceil(0.95 * len(ordered)) - 1]:.2f} "
            f"ms p50/p95 (n={len(ordered)})")


def rate(label, windows, timestamps, unit="FPS", arrivals=None):
    duration = sum(end - start for start, end in windows)
    if not duration:
        print(f"  {label}: no fully sampled gestures")
        return
    rates, gaps, count = [], [], 0
    arrival_gaps = []
    for start, end in windows:
        lo, hi = bisect.bisect_left(timestamps, start), bisect.bisect_left(timestamps, end)
        frames = timestamps[lo:hi]
        if arrivals is not None:
            arrival_gaps.extend(arrivals[i] - arrivals[i - 1] for i in range(lo + 1, hi))
        count += len(frames)
        rates.append(len(frames) * 1000 / (end - start))
        gaps.extend(b - a for a, b in zip(frames, frames[1:]))
    print(f"  {label}: {count * 1000 / duration:.1f} {unit}, min/max per gesture "
          f"{min(rates):.1f}/{max(rates):.1f}, gaps {timing(gaps)}; {len(windows)} gestures")
    if gaps and unit == "FPS":
        p99 = sorted(gaps)[math.ceil(len(gaps) * 0.99) - 1]
        slow = sum(gap > 25 for gap in gaps)
        print(f"    p99 {p99:.2f} ms, max {max(gaps):.2f} ms, "
              f">25 ms: {slow}/{len(gaps)} ({100 * slow / len(gaps):.1f}%)")
        if arrival_gaps:
            print(f"    Host arrival gaps for these swaps: {timing(arrival_gaps)}")


def first_root_batch(batch):
    """Separate gaps in root arrivals from work after receipt, without
    matching guest ACK numbers to Qt swaps (they can cover other layers).
    Supply a fresh log delta from before launch for startup measurements.
    """
    received, replaced, mono, raw = batch
    if not mono:
        return
    samples = [tuple(map(int, sample.split("/"))) for sample in raw.split()]
    if len(samples) < 2:
        return
    print(f"  First Qt root batch: {len(samples)} swaps, replaced {replaced}/{received}, "
          f"max queue {max(sample[0] for sample in samples) / 1000:.2f} ms")
    for pos, (prev, curr) in enumerate(zip(samples, samples[1:]), 1):
        gap = curr[3] - prev[3]
        if gap < 100_000:
            continue
        # Both endpoints are observed swaps. A frame's arrival is its
        # swap timestamp minus the three stages recorded by the host.
        arrival_gap = gap - sum(curr[:3]) + sum(prev[:3])
        print(f"    After swap {pos}: swap gap {gap / 1000:.2f} ms, "
              f"arrival gap {arrival_gap / 1000:.2f} ms, "
              f"next queue/import/swap {curr[0]/1000:.2f}/{curr[1]/1000:.2f}/{curr[2]/1000:.2f} ms")


def qt_profile(surface, batches, windows):
    label = f"Qt layer {surface}" if surface else "Qt"
    received = replaced = 0
    samples, timed = [], []
    for batch_received, batch_replaced, mono, batch in batches:
        received += int(batch_received)
        replaced += int(batch_replaced)
        for sample in batch.split():
            seq = tuple(int(field) for field in sample.split("/"))
            samples.append(seq[:3])
            if mono:
                # Recover the host arrival of the frame that reached this swap.
                # This excludes replaced frames and is not the producer rate.
                timed.append((seq[3] / 1000, (seq[3] - sum(seq[:3])) / 1000))
    if timed:
        swaps, arrivals = zip(*sorted(timed))
        covered = [(a, b) for a, b in windows if swaps[0] <= a < b <= swaps[-1]]
        rate(f"{label} swaps" if surface else "Qt root swaps", covered, swaps, arrivals=arrivals)
        # Compare drag with inertia without counting idle time from long pauses.
        # Require a following gesture so the log is known to cover the interval.
        after = [(up, up + 500) for (_, up), (down, _) in zip(windows, windows[1:])
                 if swaps[0] <= up and up + 500 <= min(down, swaps[-1])]
        if after:
            rate(f"{label} first 500 ms after UP", after, swaps)
    if received:
        print(f"  {label} frames replaced before sync: {replaced}/{received} ({100 * replaced / received:.1f}%)")
    if samples:
        for i, stage in enumerate(("host → QSG sync", "import", "import → swap")):
            print(f"  {label} {stage}: {timing([s[i] / 1000 for s in samples])}")
        print(f"  {label} host → swap: {timing([sum(s) / 1000 for s in samples])}")


def summarize(ui_text, guest_text, skip_gestures):
    host = [(action == "down", int(ts) / 1000) for action, ts in TOUCH.findall(ui_text)]
    recv, poll = [], []
    for ts, action, pressed in BUTTON.findall(guest_text):
        (recv if action == "recv" else poll).append((pressed == "true", int(ts)))
    profiles = {}
    for surface, *batch in PROFILE.findall(ui_text):
        profiles.setdefault(surface, []).append(batch)
    presents = {int(frame): (int(ts), int(seq), kind, int(touch), int(fence), int(ack))
                for ts, frame, seq, kind, touch, fence, ack in PRESENT.findall(guest_text)}
    # The guest's concurrently written log can truncate individual receipt
    # records. Fall back to the input pump for older Qt logs without a clock.
    windows = gestures(host or poll or recv)[skip_gestures:]
    print(f"  Boundaries Qt/guest receive/guest poll: {len(host) or 'untimed'}/{len(recv)}/{len(poll)}")
    origin = "Qt" if host else "guest poll" if poll else "guest receive"
    print(f"  Contact windows: {origin}, skipped {skip_gestures} warm-up gestures")
    if host:
        print(f"  Qt touch → guest receive: {timing(latency(host, recv, 250))}")
        print(f"  Qt touch → guest input pump poll: {timing(latency(host, poll, 250))}")
    print(f"  Guest receive → input pump poll: {timing(latency(recv, poll, 250))}")
    motion = sorted(map(int, MOTION.findall(guest_text)))
    if motion:
        rate("Guest pointer motion polled", windows, motion, "events/s")
    moves = MOVE_BATCH.findall(guest_text)
    if moves:
        count = sum(int(n) for n, _ in moves)
        ages = [int(age) for _, age in moves]
        print(f"  Guest MOVE: {count} samples in {len(moves)} batches; latest sample age {timing(ages)}")
    if presents:
        rate("Guest async presents", windows, sorted(frame[0] for frame in presents.values()))
    elif (recv or poll) and not (HEAP.search(guest_text) or HEAP_ASYNC.search(guest_text)):
        print("  Guest async presents: no successful async samples in trace")
    for surface, batches in sorted(profiles.items()):
        if not surface:
            first_root_batch(batches[0])
        qt_profile(surface, batches, windows)
    for pattern, mode, stages in (
        (HEAP, "DMA heap", ("alloc", "setup", "finish", "IPC", "pace", "swap")),
        (HEAP_ASYNC, "async DMA heap", ("alloc", "setup", "worker wait", "IPC")),
    ):
        heap = {}
        for surface, *values in pattern.findall(guest_text):
            heap.setdefault(surface, []).append([int(v) / 1000 for v in values])
        for surface, frames in sorted(heap.items()):
            for stage, values in zip(stages, zip(*frames)):
                print(f"  Guest {mode} {surface} {stage}: {timing(values)}")
    if presents:
        frames = sorted(presents.values())
        unique_moves = {}
        for _, seq, kind, touch, _, _ in frames:
            if kind == "move":
                unique_moves.setdefault(seq, touch)
        print(f"  Guest MOVE receipt → first async ACK: {timing(unique_moves.values())}")
        print(f"  Guest GPU fence: {timing([fence / 1000 for _, _, _, _, fence, _ in frames])}")
        print(f"  Guest present IPC: {timing([ack / 1000 for _, _, _, _, _, ack in frames])}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runs", nargs="+", type=Path, help="directory with ui.log and guest.log")
    parser.add_argument("--skip-gestures", type=int, default=0, help="exclude initial swipes from rates")
    args = parser.parse_args()
    if args.skip_gestures < 0:
        parser.error("--skip-gestures must be nonnegative")
    for run in args.runs:
        print(run)
        summarize((run / "ui.log").read_text(errors="replace"),
                  (run / "guest.log").read_text(errors="replace"), args.skip_gestures)


if __name__ == "__main__":
    main()
