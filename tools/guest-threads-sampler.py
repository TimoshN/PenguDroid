#!/usr/bin/env python3
"""Sample the guest's main thread, RenderThread and the whole process.

usage: threads.py OUT   (stops when the guest process is gone or on SIGTERM)
Columns: CLOCK_MONOTONIC_MS kind state cpu_ticks wchan, kind M (main thread),
R (RenderThread) or P (process total from the leader's stat).
"""
import os, subprocess, sys, time

def art_pid():
    out = subprocess.run(["ps", "-o", "pid,args"], capture_output=True, text=True).stdout
    for line in out.splitlines():
        if "__art" in line and "grep" not in line:
            return int(line.split()[0])
    return None

pid = art_pid()
if pid is None:
    sys.exit("no guest process")
main = f"/proc/{pid}/task/{pid}/stat"
proc = f"/proc/{pid}/stat"
render = None
for tid in os.listdir(f"/proc/{pid}/task"):
    try:
        with open(f"/proc/{pid}/task/{tid}/comm") as f:
            if f.read().strip() == "RenderThread":
                render = f"/proc/{pid}/task/{tid}/stat"
    except OSError:
        pass

def read(path):
    try:
        with open(path) as f:
            data = f.read()
    except OSError:
        return None
    r = data.rindex(")")
    fields = data[r + 2:].split()
    return fields[0], int(fields[11]) + int(fields[12])   # state, utime+stime

def wchan(path):
    try:
        with open(path.replace("/stat", "/wchan")) as f:
            return f.read().strip()
    except OSError:
        return "-"

out = open(sys.argv[1], "w", buffering=1)
print(pid, render, file=sys.stderr)
while True:
    now = time.clock_gettime(time.CLOCK_MONOTONIC) * 1000.0
    row = read(main)
    if row is None:
        break
    out.write(f"{now:.1f} M {row[0]} {row[1]} {wchan(main)}\n")
    if render:
        row = read(render)
        if row:
            out.write(f"{now:.1f} R {row[0]} {row[1]} {wchan(render)}\n")
    row = read(proc)
    if row:
        out.write(f"{now:.1f} P {row[0]} {row[1]} -\n")
    time.sleep(0.003)
