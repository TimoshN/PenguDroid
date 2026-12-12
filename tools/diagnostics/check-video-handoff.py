#!/usr/bin/env python3
"""Join ARMv7 video hand-off events without assuming every output is shown.

Codec slot indices are recycled; join a release to the most recent output
for that codec and slot, then join the nested queue to its release interval.
The QueueBufferInput timestamp (not the media PTS) joins queue to acquisition.
"""
import argparse
import bisect
import collections
from pathlib import Path
import re
import statistics


MARKER = re.compile(r"\[video-handoff\] (output|release|queue|acquire) ")
FIELDS = re.compile(r"(\w+)=(-?(?:0x[0-9a-fA-F]+|[0-9]+))")
EXPECTED = {
    "output": "t_ns tid codec index pts_us",
    "release": "t_ns end_ns tid codec index render target_ns rc",
    "queue": "t_ns end_ns tid codec index stamp_ns rc",
    "acquire": "t_ns end_ns tid texture stamp_ns changed rc",
}
ORDER = {kind: i for i, kind in enumerate(EXPECTED)}
UNKNOWN = -(1 << 63)


def events(lines):
    found = []
    for line in lines:
        # stderr from other threads can share a line; only keep complete rows.
        chunks = MARKER.split(line)
        for kind, body in zip(chunks[1::2], chunks[2::2]):
            keys = EXPECTED[kind].split()
            pairs = FIELDS.findall(body)[:len(keys)]
            if [key for key, _ in pairs] == keys:
                row = {k: int(v, 0) for k, v in pairs}
                row["kind"] = kind
                found.append(row)
    return sorted(found, key=lambda row: (row["t_ns"], ORDER[row["kind"]]))


def slot(event):
    return event["codec"], event["index"]


def join(rows):
    pending = {}
    active = {}
    queues = collections.defaultdict(list)
    for row in rows:
        kind = row["kind"]
        if kind == "output":
            pending[slot(row)] = row
        elif kind == "release":
            active[slot(row)] = row
            row["output"] = pending.pop(slot(row), None)
        elif kind == "queue":
            parent = active.get(slot(row))
            if parent and row["tid"] == parent["tid"] and parent["t_ns"] <= row["t_ns"] <= parent["end_ns"]:
                row["release"] = parent
            if row["rc"] == 0 and row["stamp_ns"] > 0:
                queues[row["stamp_ns"]].append(row)
    ambiguous = 0
    for row in rows:
        if row["kind"] != "acquire" or row["rc"] or not row["changed"]:
            continue
        candidates = queues.get(row["stamp_ns"], [])
        # A producer may enter queueBuffer while the consumer is acquiring.
        # Do not claim a unique match if two queues could have produced it.
        times = [entry["t_ns"] for entry in candidates]
        lo = bisect.bisect_left(times, row["t_ns"] - 2_000_000_000)
        hi = bisect.bisect_right(times, row["end_ns"])
        if hi - lo == 1:
            row["queue"] = candidates[lo]
        elif hi - lo > 1:
            ambiguous += 1
    return ambiguous


def ms(label, intervals):
    values = sorted(x / 1e6 for x in intervals)
    if values:
        p95 = values[(len(values) - 1) * 95 // 100]
        print(f"  {label}: n={len(values)} median={statistics.median(values):.2f} ms "
              f"p95={p95:.2f} ms max={values[-1]:.2f} ms")


def report(rows, start, end):
    by_codec = collections.defaultdict(lambda: collections.defaultdict(list))
    by_texture = collections.defaultdict(list)
    for row in rows:
        if not start <= row["t_ns"] <= end:
            continue
        if row["kind"] == "acquire":
            by_texture[row["texture"]].append(row)
        else:
            by_codec[row["codec"]][row["kind"]].append(row)
    seconds = (end - start) / 1e9
    print(f"Window: {start}..{end} ns ({seconds:.2f} s)")
    for codec, group in by_codec.items():
        outputs, releases, queues = (group[name] for name in ("output", "release", "queue"))
        valid_pts = sum(row["pts_us"] != UNKNOWN for row in outputs)
        rendered = [r for r in releases if r["render"] and not r["rc"]]
        not_rendered = [r for r in releases if not r["render"] and not r["rc"]]
        good_queues = [q for q in queues if not q["rc"]]
        linked_releases = sum(r["output"] is not None for r in releases)
        print(f"Codec {codec:#x}: output={len(outputs)} (with PTS={valid_pts}) "
              f"render={len(rendered)} discard={len(not_rendered)} "
              f"release_linked={linked_releases}/{len(releases)} "
              f"release_error={sum(bool(r['rc']) for r in releases)} "
              f"queued={len(good_queues)} (linked={sum('release' in q for q in good_queues)}) "
              f"queue_error={len(queues) - len(good_queues)}")
        if seconds > 0:
            print(f"  output/s={len(outputs)/seconds:.2f} render/s={len(rendered)/seconds:.2f} "
                  f"queue/s={len(good_queues)/seconds:.2f}")
        ms("output → render handler", (r["t_ns"] - r["output"]["t_ns"] for r in rendered if r["output"]))
        ms("output → discard handler", (r["t_ns"] - r["output"]["t_ns"] for r in not_rendered if r["output"]))
        ms("render handler", (r["end_ns"] - r["t_ns"] for r in rendered))
        ms("queue call", (q["end_ns"] - q["t_ns"] for q in good_queues))
        # Only interpret explicit render timestamps close to the monotonic
        # clock as deadlines. The automatic timestamp can be in media time.
        timing = [q["end_ns"] - q["release"]["target_ns"] for q in good_queues
                  if "release" in q and q["release"]["target_ns"] == q["stamp_ns"]
                  and abs(q["end_ns"] - q["stamp_ns"]) < 5_000_000_000]
        ms("queue completion minus render target (positive = late)", timing)
        for label, pts in (("output PTS spacing", [r["pts_us"] for r in outputs]),
                           ("rendered PTS spacing", [r["output"]["pts_us"] if r["output"] else UNKNOWN
                                                     for r in rendered])):
            ms(label, ((b - a) * 1000 for a, b in zip(pts, pts[1:]) if UNKNOWN < a < b))
    for texture, calls in by_texture.items():
        changed = [a for a in calls if a["changed"] and a["rc"] == 0]
        matched = [a for a in changed if "queue" in a]
        print(f"Texture {texture:#x}: calls={len(calls)} advanced={len(changed)} "
              f"matched_queues={len(matched)} errors={sum(bool(a['rc']) for a in calls)}")
        if seconds > 0:
            print(f"  advanced/s={len(changed)/seconds:.2f}")
        ms("queue entry → texture acquired", (a["end_ns"] - a["queue"]["t_ns"] for a in matched))
        ms("updateTexImage", (a["end_ns"] - a["t_ns"] for a in changed))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("--start-ns", type=int, help="inclusive monotonic timestamp; default first event")
    parser.add_argument("--end-ns", type=int, help="inclusive monotonic timestamp; default last event")
    args = parser.parse_args()
    with args.log.open(errors="replace") as log:
        rows = events(log)
    if not rows:
        parser.error("no complete hand-off events")
    ambiguous = join(rows)
    start = rows[0]["t_ns"] if args.start_ns is None else args.start_ns
    end = rows[-1]["t_ns"] if args.end_ns is None else args.end_ns
    if end < start:
        parser.error("window ends before it starts")
    report(rows, start, end)
    if ambiguous:
        print(f"Ambiguous queue timestamps in capture: {ambiguous} (not paired)")


if __name__ == "__main__":
    main()
