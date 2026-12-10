#!/usr/bin/env python3
"""Where the guest's threads were when frames stopped: per swipe, the frame
gaps inside the drag and the CPU/state of the main thread, RenderThread and
the whole process during them.

usage: stall-analysis.py LAUNCHLOG THREADS
THREADS is threads.py's output (CLOCK_MONOTONIC ms, kind, state, cpu ticks).
"""
import re
import statistics
import sys
from collections import Counter

log = open(sys.argv[1], errors="replace").read()
frames = [(int(a), int(b)) for a, b in re.findall(r"\[gleshim:capture\] frame (\d+) at (\d+) ms", log)]
events = [(int(a), b) for a, b in re.findall(r"input: ts=(\d+) touch (Down|Move|Up)", log)]
enqueue = {}
pending = None
for line in log.split("\n"):
    match = re.search(r"input: ts=(\d+) touch (Down|Move|Up) .* dispatch begin", line)
    if match:
        pending = int(match.group(1))
        continue
    match = re.search(r"input: dispatch action=\d .* took=([\d.]+)ms", line)
    if match and pending is not None:
        enqueue[pending] = float(match.group(1))
        pending = None
threads = {"M": {}, "R": {}, "P": {}}
for line in open(sys.argv[2]):
    parts = line.split()
    if len(parts) >= 5:
        threads[parts[1]][float(parts[0])] = (parts[2], int(parts[3]))
t0 = frames[0][1]
print(f"{len(frames)} frames, {len(events)} touch events, {len(threads['M'])} samples")
tables = [("main", threads["M"]), ("render", threads["R"]), ("process", threads["P"])]


def during(table, start, stop):
    keys = sorted(k for k in table if start <= k <= stop)
    if len(keys) < 2:
        return None
    cpu = sum((table[k][1] - table[p][1]) * 10 for p, k in zip(keys, keys[1:]))
    span = keys[-1] - keys[0]
    return (100 * cpu / span if span > 0 else 0.0, dict(Counter(table[k][0] for k in keys)))


def line(start, stop):
    parts = []
    for name, table in tables:
        result = during(table, start, stop)
        if result:
            parts.append(f"{name} {result[0]:3.0f}% {result[1]}")
    return "  ".join(parts)


downs = [t for t, kind in events if kind == "Down"]
for index, down in enumerate(downs):
    up = next((t for t, kind in events if kind == "Up" and t > down), None) or down
    moves = [t for t, kind in events if down < t < up and kind == "Move"]
    window = [f for f in frames if down - 60 <= f[1] <= down + 900]
    gaps = [(window[j - 1][1], window[j][1], window[j][0]) for j in range(1, len(window))]
    drag = [f for f in frames if down <= f[1] <= up]
    costs = [enqueue.get(t, 0.0) for t in moves]
    print(
        f"\nswipe {index + 1}: Down at +{(down - t0) / 1000:.2f} s, Up after {up - down} ms, "
        f"{len(moves)} moves (enqueue {statistics.mean(costs) if costs else 0:.1f} ms each), "
        f"{len(drag)} frames during the drag ({1000 * len(drag) / max(1, up - down):.0f} per second)"
    )
    print(f"   first 100 ms of the drag: {line(down, down + 100)}")
    print(f"   20 ms before Down:        {line(down - 20, down)}")
    for start, stop, number in gaps:
        if stop - start >= 34:
            inside = sum(1 for t in moves if start < t <= stop)
            print(
                f"   GAP {stop - start:4d} ms at +{start - down:4d}..+{stop - down:4d} ms after Down "
                f"(before frame {number}), {inside} moves in it: {line(start, stop)}"
            )
outside = [
    (frames[j - 1], frames[j])
    for j in range(1, len(frames))
    if frames[j][1] - frames[j - 1][1] >= 34
    and not any(down - 60 <= frames[j][1] <= down + 900 for down in downs)
]
print(f"\ngaps of 34 ms or more outside the drag windows: {len(outside)}")
