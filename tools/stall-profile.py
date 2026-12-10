#!/usr/bin/env python3
"""What the main thread is made of while frames are late.

Reads the `[late-frame-sample]` lines of a launch log written with
`PENGUDROID_LATE_FRAME_MS=N PENGUDROID_LATE_FRAME_SAMPLES=M` and counts:

* the innermost frame of every sample (self time),
* every method on every sample's stack, counted once per sample (inclusive),
* the kind of work by the first framework entry point below the looper:
  input, animation, traversal (measure, layout, draw), RecyclerView's own
  work, or idle.

    tools/stall-profile.py LAUNCHLOG [--top N]
"""
import argparse
import re
from collections import Counter

KINDS = [
    ("idle", ("android.os.MessageQueue.nativePollOnce", "android.os.Looper.loopOnce")),
    ("input", ("ViewRootImpl.dispatchInputEvent", "ViewRootImpl.enqueueInputEvent", "NativeQueue.handleMessage")),
    ("animation", ("AnimationHandler.doAnimationFrame", "Choreographer$CallbackRecord.run")),
    ("draw", ("ViewRootImpl.draw", "HardwareRenderer.nSyncAndDrawFrame", "ThreadedRenderer.draw")),
    ("layout", ("ViewRootImpl.performLayout", "RecyclerView.onLayout", ".layout(")),
    ("measure", ("ViewRootImpl.performMeasure", ".onMeasure(", ".measure(")),
]
PARSE = re.compile(r"\[late-frame-sample\] \+(\d+) ms: (.*)")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("log")
    parser.add_argument("--top", type=int, default=22)
    args = parser.parse_args()
    samples = []
    for line in open(args.log, errors="replace"):
        match = PARSE.search(line)
        if match:
            samples.append((int(match.group(1)), match.group(2).split(" | ")))
    if not samples:
        raise SystemExit("no [late-frame-sample] lines")
    self_time = Counter(stack[0] for _, stack in samples)
    inclusive = Counter()
    kinds = Counter()
    idle_at = []
    for offset, stack in samples:
        seen = set()
        for frame in stack:
            if frame not in seen:
                inclusive[frame] += 1
                seen.add(frame)
        kind = "other"
        for name, needles in KINDS:
            if any(any(needle in frame for frame in stack) for needle in needles):
                kind = name
                break
        if kind == "idle":
            idle_at.append(offset)
        kinds[kind] += 1

    def show(counter, title):
        print(f"\n{title} ({len(samples)} samples):")
        for frame, count in counter.most_common(args.top):
            print(f"{100 * count / len(samples):5.1f}%  {count:4d}  {frame[:150]}")

    print(f"{len(samples)} samples in stalls of 30 ms or more")
    print("by work:  " + ", ".join(f"{name} {100 * n / len(samples):.0f}%" for name, n in kinds.most_common()))
    show(self_time, "innermost frame (self)")
    show(inclusive, "on the stack (inclusive)")
    if idle_at:
        print(f"\nidle samples come {min(idle_at)}..{max(idle_at)} ms into the stall")


if __name__ == "__main__":
    main()
