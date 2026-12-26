#!/usr/bin/env python3
"""Check one run of the Android fixture, not the standalone Qt probe."""
import argparse
from pathlib import Path
import re


def check(log, sync, lifecycle=False):
    if 'webview: Aurora system provider installed' not in log:
        raise ValueError('missing Aurora provider')
    part = log.rsplit('web-fixture: starting', 1)
    if len(part) != 2:
        raise ValueError('missing Activity')
    events = part[1]
    expected = ['ua-settings=true', 'ua-page=true', 'commit', 'visual=4294967297', 'loaded title=Local probe', 'result=42', 'interface=tap', 'after=43',
                'hidden="undefined"', 'sync=45' if sync else 'sync="async-only"']
    for value in expected:
        if 'web-fixture: ' + value not in events:
            raise ValueError('missing ' + value)
    pixels = re.findall(r'web-fixture: pixel=ff([0-9a-f]{6})', events)
    if len(pixels) < 2:
        raise ValueError('missing Android Canvas pixels')
    # Colour conversion may change individual channels. Check blue -> green.
    blue, green = (bytes.fromhex(color) for color in pixels[:2])
    if blue[2] <= max(blue[:2]) or green[1] <= max(green[0], green[2]):
        raise ValueError(f'wrong Canvas transition: {pixels}')
    if lifecycle:
        steps = ['after=43', 'hidden-view', 'reshow', 'loaded title=Local probe', 'restored=40', 'destroyed']
        pos = 0
        for step in steps:
            pos = events.index('web-fixture: ' + step, pos) + len('web-fixture: ' + step)
        if len(pixels) < 3 or pixels[2] != pixels[0]:
            raise ValueError('missing restored blue frame')
        engines = re.findall(r'aurora-webview: engine (started|stopped) pid=(\d+)', log)
        clean = re.findall(r'aurora-webview: engine stopped pid=(\d+) status=0\b', log)
        if ([op for op, _ in engines] != ['started', 'stopped'] * 2
                or clean != [pid for op, pid in engines if op == 'started']
                or engines[0][1] == engines[2][1]
                or any(engines[i][1] != engines[i+1][1] for i in [0, 2])):
            raise ValueError(f'wrong engine lifetime: {engines}')
        print('Aurora WebView: hidden session released, recreated and destroyed')
    print('Aurora WebView: JS, annotated interface, touch and Android Canvas verified')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('log', type=Path)
    parser.add_argument('--sync', action='store_true', help='require JavaScriptHandler return values')
    parser.add_argument('--lifecycle', action='store_true', help='require two complete engine lifetimes in combined logs')
    args = parser.parse_args()
    check(args.log.read_text(), args.sync, args.lifecycle)
