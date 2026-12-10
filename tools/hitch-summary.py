#!/usr/bin/env python3
"""Hitches per swipe: frame gaps of 34 ms or more inside each drag and the
second after it, from a launch log with `PENGUDROID_FRAME_CAPTURE_SCALE=0`
and `PENGUDROID_TRACE_INPUT_TIMING=1`.

    tools/hitch-summary.py LAUNCHLOG [LAUNCHLOG ...]
"""
import re
import sys

LATE = 34      # ms: two refreshes missed
SEVERE = 150   # ms: a visible freeze


def load(path):
    log = open(path, errors="replace").read()
    frames = [(int(a), int(b)) for a, b in re.findall(r"\[gleshim:capture\] frame (\d+) at (\d+) ms", log)]
    downs = [int(a) for a, b in re.findall(r"input: ts=(\d+) touch (Down)", log)]
    ups = [int(a) for a, b in re.findall(r"input: ts=(\d+) touch (Up)", log)]
    return frames, downs, ups


def main():
    for path in sys.argv[1:]:
        frames, downs, ups = load(path)
        rows = []
        for index, down in enumerate(downs):
            up = next((t for t in ups if t > down), down)
            window = [f[1] for f in frames if down - 16 <= f[1] <= down + 1000]
            gaps = [b - a for a, b in zip(window, window[1:])]
            late = [g for g in gaps if g >= LATE]
            drag = [f[1] for f in frames if down <= f[1] <= up]
            rows.append((index + 1, late, len(drag), up - down))
        total_late = sum(len(r[1]) for r in rows)
        severe = [g for r in rows for g in r[1] if g >= SEVERE]
        worst = max((g for r in rows for g in r[1]), default=0)
        fps = [1000 * r[2] / max(1, r[3]) for r in rows]
        first = max(rows[0][1], default=0) if rows else 0
        print(f"{path.split('/')[-1]:22} swipes {len(rows):2d}  hitches>= {LATE} ms: {total_late:3d} "
              f"(first swipe worst {first:3d} ms)  >= {SEVERE} ms: {len(severe):2d}  worst {worst:3d} ms  "
              f"drag frames/s avg {sum(fps) / max(1, len(fps)):4.0f}")
        if len(sys.argv) > 2 and "-v" in sys.argv:
            print("    per swipe:", [(r[0], r[1]) for r in rows])


if __name__ == "__main__":
    main()
