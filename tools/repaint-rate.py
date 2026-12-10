#!/usr/bin/env python3
"""Displayed frame rate from the daemon's compositor repaint-interval
histogram (`PENGUDROID_PROFILE_EGL=1`), averaged over the five-second windows
in which the guest was animating (less than 30% of the intervals 80 ms or
longer).

    tools/repaint-rate.py LAUNCHLOG [LAUNCHLOG ...]
"""
import re
import sys

BUCKET = re.compile(r"(\d+-\d+ms|>=80ms):(\d+)")


def main():
    for path in sys.argv[1:]:
        windows = []
        for line in open(path, errors="replace"):
            if "repaint intervals" not in line:
                continue
            buckets = {}
            for name, count in BUCKET.findall(line[line.index("repaint intervals"):]):
                buckets[name] = buckets.get(name, 0) + int(count)
            total = sum(buckets.values())
            if not total or buckets.get(">=80ms", 0) > 0.3 * total:
                continue
            skipped = buckets.get("25-40ms", 0) + buckets.get("40-80ms", 0)
            windows.append((total / 5.0, 100.0 * skipped / total))
        if windows:
            rate = sum(w[0] for w in windows) / len(windows)
            skipped = sum(w[1] for w in windows) / len(windows)
            print(f"{path.split('/')[-1]:22} active windows {len(windows):2d}: displayed {rate:4.1f} repaints/s, skipped refreshes {skipped:3.1f}%")
        else:
            print(f"{path.split('/')[-1]:22} no active windows")


if __name__ == "__main__":
    main()
