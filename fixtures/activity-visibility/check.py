#!/usr/bin/env python3
"""Check one launch log for hide/show cycles or a deferred first draw."""
import argparse
import re
from pathlib import Path


def check(log):
    events = [(name, int(tick), int(draw)) for name, tick, draw in re.findall(
        r'visibility-probe (\w+) ticks=(\d+) draws=(\d+)', log)]
    callbacks = [name for name, _, _ in events if name not in ('tick', 'visible', 'hidden')]
    cycle = ['pause', 'stop', 'restart', 'start', 'resume']
    count = callbacks.count('stop')
    if not count or callbacks != ['create', 'start', 'resume'] + cycle * count:
        raise ValueError(f'unexpected lifecycle: {callbacks}')
    for i, (name, _, _) in enumerate(events):
        if name != 'stop':
            continue
        j = next(j for j in range(i + 1, len(events)) if events[j][0] == 'restart')
        # Allow one last traversal already queued at onStop.
        hidden = [(t, d) for n, t, d in events[i + 1:j] if n == 'tick']
        if len(hidden) < 3 or hidden[-1][0] - hidden[0][0] < 20:
            raise ValueError('need at least three background heartbeat samples')
        if hidden[0][1] == 0 or hidden[0][1] != events[j][2]:
            raise ValueError('no initial frame or drawing continued while stopped')
        end = next((k for k in range(j + 1, len(events)) if events[k][0] == 'pause'), len(events))
        if not any(n == 'hidden' for n, _, _ in events[i - 1:j]):
            raise ValueError('window did not report being hidden')
        if not any(n == 'visible' for n, _, _ in events[j:end]):
            raise ValueError('window did not become visible again')
        if not any(n == 'tick' and d > events[j][2] for n, _, d in events[j:end]):
            raise ValueError('no frame after restart')
    return count


def check_result(log):
    events = re.findall(r'result-probe (result delivered|caller drawn)', log)
    if events != ['result delivered', 'caller drawn']:
        raise ValueError(f'expected one result and a subsequent caller draw, got {events}')
    if 'Activity.makeVisible threw' in log:
        raise ValueError('host tried to attach a missing window')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('log', type=Path)
    parser.add_argument('--result', action='store_true', help='check ResultActivity instead')
    args = parser.parse_args()
    log = args.log.read_text(errors='replace')
    if args.result:
        check_result(log)
        print('passed activity result and caller draw')
    else:
        print('passed cycles:', check(log))
