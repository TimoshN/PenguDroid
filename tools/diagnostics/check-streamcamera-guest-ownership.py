#!/usr/bin/env python3
"""Join guest GPU completion with a read-only BufferQueue trace on one device."""
import argparse
import ast
import collections
from pathlib import Path
import re


def require(condition, message):
    if not condition:
        raise ValueError(message)


def read_guest(path):
    text = path.read_text()
    # Other ART threads share stderr and can insert a line in the middle of
    # the optional fds suffix. The preceding `received` line is emitted for
    # exactly the same import, so join the two ordered streams by occurrence.
    completions = re.findall(
        r'\[streamcamera-fd-probe\] GPU_COMPLETE generation=(\d+) id=(\d+) pts=(\d+) t_ns=(\d+)',
        text,
    )
    received = re.findall(
        r'\[streamcamera-fd-probe\] received \d+x\d+ stride=\d+ format=\S+ fd identities=(\[[^\n]*\])',
        text,
    )
    require(len(completions) == len(received) and completions,
            'incomplete guest completion/receive logs')
    samples = collections.defaultdict(dict)
    for (gen, index, pts, time), fds in zip(completions, received):
        gen, index, pts, time = map(int, (gen, index, pts, time))
        require(index not in samples[gen], f'duplicate guest completion: {gen}:{index}')
        identities = tuple(tuple(fd) for fd in ast.literal_eval(fds))
        samples[gen][index] = pts, time, identities
    return samples


def compare(events, guest):
    require('BQ TRACE_ERROR ' not in events, 'GDB trace error')
    # Each reopen uses another consumer. Frame numbers are local to it.
    traces = re.split(r'(?=^BQ ACQUIRE .* frame=1 )', events, flags=re.M)[1:]
    require(set(guest) == set(range(2)) and len(traces) == len(guest),
            'expected two complete generations of 48 frames')
    low = None
    high = 0
    for generation, trace in enumerate(traces):
        frames = set(range(1, 49))
        require(set(guest[generation]) == frames, f'guest frame count in generation {generation}')
        acquisitions = re.findall(r'^BQ ACQUIRE .*? c=(\S+) slot=(\d+) frame=(\d+) pts_ns=(\d+) previous=(\S+)$', trace, re.M)
        callbacks = re.findall(r'^BQ CALLBACK .*? slot=(\d+) object=\S+ frame=(\d+) pts_ns=(\d+) fds=(\S+)$', trace, re.M)
        releases = re.findall(r'^BQ RELEASE path=(\w+) c=(\S+) slot=(\d+) frame=(\d+) owning=(\S+) t_ns=(\d+)$', trace, re.M)
        results = re.findall(r'^BQ RELEASE_RESULT c=(\S+) slot=(\d+) frame=(\d+) status=(-?\d+)$', trace, re.M)
        require(all(len(rows) == 48 for rows in (acquisitions, callbacks, releases, results)),
                f'BufferQueue event count in generation {generation}')
        outstanding = {}
        for consumer, slot, frame, pts, previous in acquisitions:
            require(previous == '-', f'acquire for still-held slot: {consumer} {slot} {frame}')
            require(frame not in outstanding, f'duplicate acquire: {generation}:{frame}')
            outstanding[frame] = (consumer, slot, pts)
        callback = {frame: (slot, pts, fds) for slot, frame, pts, fds in callbacks}
        require(len(callback) == 48, 'duplicate callback frame')
        require(collections.Counter((c, s, f, '0') for _, c, s, f, _, _ in releases)
                == collections.Counter(results), 'failed or missing BufferQueue release result')
        for path, c, slot, frame, owning, t_ns in releases:
            require(path == 'buffer' and owning == frame, f'wrong release path or owner: {generation}:{frame}')
            consumer, acquired_slot, pts_ns = outstanding.pop(frame)
            cb_slot, cb_pts_ns, fds = callback[frame]
            pts, gpu_time, ids = guest[generation][int(frame)]
            require(c == consumer and slot == acquired_slot == cb_slot, f'slot mismatch: {generation}:{frame}')
            expected_pts = 1_000_000 + generation * 10_000_000 + (int(frame) - 1) * 40_000
            require(int(pts_ns) == int(cb_pts_ns) == pts * 1000 and pts == expected_pts,
                    f'PTS mismatch: {generation}:{frame}')
            require(tuple(tuple(map(int, fd.split(':'))) for fd in fds.split(',')) == ids,
                    f'wrong guest fd set: {generation}:{frame}')
            delay = int(t_ns) - gpu_time
            require(delay >= 0, f'BufferQueue release before GPU completion: {generation}:{frame}')
            low = delay if low is None else min(low, delay)
            high = max(high, delay)
        require(not outstanding, f'unreleased slot in generation {generation}')
    return low, high


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('guest', type=Path)
    parser.add_argument('events', type=Path)
    args = parser.parse_args()
    try:
        require(re.search(r'\[streamcamera-fd-probe\] pid=\d+ Ok\(\(\)\)', args.guest.read_text()),
                'guest probe did not complete successfully')
        low, high = compare(args.events.read_text(), read_guest(args.guest))
    except (ValueError, KeyError) as error:
        parser.exit(1, f'{error}\n')
    print(f'96 guest GPU completions matched to one successful release each; release after GPU_DONE {low / 1e6:.3f}–{high / 1e6:.3f} ms (traced)')


if __name__ == '__main__':
    main()
