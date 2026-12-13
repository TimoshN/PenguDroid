#!/usr/bin/env python3
"""Summarize one profiled Qt-host run (ui.log and MaxNext.launch.log delta).

Rates count successful async presents / Qt root swaps *during contact*, not
idle time or scanout. Qt samples are reported in 60-frame batches, so a touch
with partial Qt coverage is excluded from Qt rates, not treated as 0 FPS.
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
PROFILE = re.compile(r"guest-frame-profile received=(\d+) replaced=(\d+) samples_us=queue/import/swap(/mono)? (.*)")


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


def rate(label, windows, timestamps, unit="FPS"):
    duration = sum(end - start for start, end in windows)
    if not duration:
        print(f"  {label}: no fully sampled gestures")
        return
    rates, gaps, count = [], [], 0
    for start, end in windows:
        frames = timestamps[bisect.bisect_left(timestamps, start):bisect.bisect_left(timestamps, end)]
        count += len(frames)
        rates.append(len(frames) * 1000 / (end - start))
        gaps.extend(b - a for a, b in zip(frames, frames[1:]))
    print(f"  {label}: {count * 1000 / duration:.1f} {unit}, min/max per gesture "
          f"{min(rates):.1f}/{max(rates):.1f}, gaps {timing(gaps)}; {len(windows)} gestures")


def summarize(ui_text, guest_text, skip_gestures):
    host = [(action == "down", int(ts) / 1000) for action, ts in TOUCH.findall(ui_text)]
    recv, poll = [], []
    for ts, action, pressed in BUTTON.findall(guest_text):
        (recv if action == "recv" else poll).append((pressed == "true", int(ts)))
    received = replaced = 0
    samples, swaps = [], []
    for batch_received, batch_replaced, mono, batch in PROFILE.findall(ui_text):
        received += int(batch_received)
        replaced += int(batch_replaced)
        for sample in batch.split():
            seq = tuple(int(field) for field in sample.split("/"))
            samples.append(seq[:3])
            if mono:
                swaps.append(seq[3] / 1000)
    swaps.sort()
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
    if presents:
        rate("Guest async presents", windows, sorted(frame[0] for frame in presents.values()))
    elif recv or poll:
        print("  Guest async presents: no successful async samples in trace")
    if swaps:
        covered = [(a, b) for a, b in windows if swaps[0] <= a < b <= swaps[-1]]
        rate("Qt root swaps", covered, swaps)
    if received:
        print(f"  Qt frames replaced before sync: {replaced}/{received} ({100 * replaced / received:.1f}%)")
    if samples:
        for i, stage in enumerate(("host → QSG sync", "import", "import → swap")):
            print(f"  Qt {stage}: {timing([s[i] / 1000 for s in samples])}")
        print(f"  Qt host → swap: {timing([sum(s) / 1000 for s in samples])}")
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
