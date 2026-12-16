#!/usr/bin/env python3
"""Sample an Aurora Qt host and its Android child on the camera profile clock.

Run on the phone as the app user. Reads process and GPU counters only; never
opens a camera, reads user files, or logs thread names. One CPU = 100%.
"""
import argparse
import os
import time


def read(path):
    try:
        with open(path) as src:
            return src.readline().strip()
    except OSError:
        return ""


def stat(path):
    raw = read(path + "/stat")
    name, _, tail = raw.rpartition(") ")
    parts = tail.split()
    if len(parts) < 20:
        return None
    return (name.partition("(")[2], int(parts[1]), int(parts[11]) + int(parts[12]), parts[19])


def processes():
    return (int(p) for p in os.listdir("/proc") if p.isdigit())


def host_pid(package):
    binary = os.path.realpath("/opt/app/{}/current/bin/{}".format(package, package))
    for pid in processes():
        try:
            if os.readlink("/proc/{}/exe".format(pid)) == binary:
                return pid
        except OSError:
            continue
    return None


def guest_pid(host, guest):
    # The package name alone is ambiguous: different hosts can run the same APK.
    # Follow the host's launch chain, not every process on the phone.
    pending = [host]
    seen = set()
    while pending:
        parent = pending.pop()
        if parent in seen:
            continue
        seen.add(parent)
        children = read("/proc/{0}/task/{0}/children".format(parent))
        for child in children.split():
            pid = int(child)
            s = stat("/proc/{}".format(pid))
            if s and s[1] == parent:
                if s[0] == guest[:15]:
                    return pid
                pending.append(pid)
    return None


def sample(host, guest, tasks):
    counters = {}
    for kind, pid in (("host", host), ("guest", guest)):
        if not pid:
            continue
        base = "/proc/{}".format(pid)
        s = stat(base)
        if not s:
            continue
        counters[kind, pid, s[3]] = s[2]
        if kind != "guest":
            continue
        try:
            tids = set(os.listdir(base + "/task"))
        except OSError:
            continue
        # Avoid parsing hundreds of stat files per second on a busy ARM CPU.
        for tid in tasks.keys() - tids:
            del tasks[tid]
        for tid in tids - tasks.keys():
            tasks[tid] = read(base + "/task/" + tid + "/comm")
        for tid, thread in tasks.items():
            if thread not in ("RenderThread", "PenguDroid Came"):
                continue
            s = stat(base + "/task/" + tid)
            if s and s[0] == thread:
                name = "render" if thread == "RenderThread" else "camera"
                counters[name, tid, s[3]] = s[2]
    return time.monotonic(), counters


def gpu():
    # MT6765 GED: loading / blocking / idle. Missing is not the same as idle.
    root = "/sys/kernel/debug/ged/hal/"
    load = read(root + "gpu_utilization").split()
    freq = read(root + "current_freqency").split()
    return (int(load[0]) if load and load[0].isdigit() else None,
            int(freq[-1]) if freq and freq[-1].isdigit() else None)


def mean(values):
    valid = [v for v in values if v is not None]
    return round(sum(valid) / len(valid), 1) if valid else "NA"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package")
    parser.add_argument("guest")
    parser.add_argument("--wait", type=int, default=600)
    parser.add_argument("--seconds", type=int, default=240)
    args = parser.parse_args()
    hz = os.sysconf("SC_CLK_TCK")
    deadline = time.monotonic() + args.wait
    host = host_pid(args.package)
    while host is None and time.monotonic() < deadline:
        time.sleep(1)
        host = host_pid(args.package)
    if host is None:
        raise SystemExit("Host did not start")
    path = "/proc/{}".format(host)
    initial = stat(path)
    if not initial:
        return
    if not os.access("{0}/task/{1}/children".format(path, host), os.R_OK):
        raise SystemExit("Host child process accounting unavailable")
    guest = None
    tasks = {}
    start, prev = sample(host, guest, tasks)
    rescan = start
    deadline = start + args.seconds
    print("mono_ms elapsed_ms host_pct guest_pct render_pct camera_pct gpu_pct gpu_khz", flush=True)
    while time.monotonic() < deadline:
        data = []
        for n in range(1, 6):
            time.sleep(max(0, start + n * 0.2 - time.monotonic()))
            data.append(gpu())
        status = stat(path)
        if not status or status[3] != initial[3]:
            break
        if time.monotonic() >= rescan:
            tasks.clear()  # catch renamed threads
            rescan = time.monotonic() + 10
        if not guest or not stat("/proc/{}".format(guest)):
            guest = guest_pid(host, args.guest)
            tasks.clear()
        now, current = sample(host, guest, tasks)
        dt = now - start
        totals = {}
        for key in current.keys() & prev.keys():
            kind = key[0]
            totals[kind] = totals.get(kind, 0) + current[key] - prev[key]
        cpu = [round(100 * totals[k] / hz / dt, 1) if k in totals else "NA"
               for k in ("host", "guest", "render", "camera")]
        print(round(now * 1000), round(dt * 1000), *cpu, *map(mean, zip(*data)), flush=True)
        start, prev = now, current


if __name__ == "__main__":
    main()
