#!/usr/bin/env python3
"""Threads busy during the biggest frame gap of a swipe.

usage: gap-threads.py LAUNCHLOG THREADS [--down N] [--min-ms M]
THREADS is the all-threads sampler output (ts tid comm state ticks wchan)."""
import collections, re, sys
args = sys.argv[1:]
down_index = 0; minimum = 30
if '--down' in args: down_index = int(args[args.index('--down') + 1]); del args[args.index('--down'):args.index('--down') + 2]
if '--min-ms' in args: minimum = int(args[args.index('--min-ms') + 1]); del args[args.index('--min-ms'):args.index('--min-ms') + 2]
log, threads = args
frames = [(int(b), int(a)) for a, b in re.findall(r"\[gleshim:capture\] frame (\d+) at (\d+) ms", open(log, errors='replace').read())]
downs = [(int(a), b) for a, b in re.findall(r"input: ts=(\d+) touch (\w+)", open(log, errors='replace').read())]
d = [t for t, k in downs if k == 'Down'][down_index]
window = [(t, n) for t, n in frames if d - 400 <= t <= d + 800]
gaps = [(b[0] - a[0], a[1], b[1], a[0], b[0]) for a, b in zip(window, window[1:]) if b[0] - a[0] >= minimum]
if not gaps: sys.exit("no gap")
g = max(gaps); span, t0, t1 = g[0], g[3], g[4]
moves = [t for t, k in downs if k == 'Move' and t0 <= t <= t1]
rows = [l.split() for l in open(threads)]
inwin = [r for r in rows if t0 - 10 <= float(r[0]) <= t1 + 10]
first, last = {}, {}
states = collections.defaultdict(collections.Counter); wchans = collections.defaultdict(collections.Counter)
for r in inwin:
    tid = r[1]; first.setdefault(tid, r); last[tid] = r
    states[tid][r[-3]] += 1; wchans[tid][r[-1]] += 1
lst = []
for tid, r in first.items():
    dt = int(last[tid][-2]) - int(r[-2])
    lst.append((dt, ' '.join(r[2:-3]), tid, dict(states[tid]), wchans[tid].most_common(2)))
lst.sort(reverse=True)
busy = sum(dt for dt, *_ in lst)
print(f"gap {span} ms (frames {t0}..{t1} after Down #{down_index}), {len(moves)} Moves dispatched; "
      f"thread CPU in the window {busy * 10} ms = {100 * busy * 10 / span:.0f}% of one core")
for dt, comm, tid, st, w in lst[:16]:
    if dt: print(f"  {dt * 10:4d} ms  {comm:24} tid={tid} states={st} wchan={w}")
