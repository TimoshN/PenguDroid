#!/usr/bin/env python3
"""Check only the offline probe's own log. Missing events are not passes."""
import argparse
import json
from pathlib import Path
import re


def check(text, cookies):
    start = re.search(r'^producer pid=(\d+) buffer=256x256 fds=[1-9]\d*$', text, re.M)
    child = re.search(r'^consumer ready pid=(\d+)$', text, re.M)
    colors = ['#2156ad', '#14b86a', '#ecad13']
    frames = re.findall(r'^consumer pixel=(#[0-9a-f]{6})$', text, re.M)
    mirror = re.findall(r'^direct=(#[0-9a-f]{6}) texture=\1$', text, re.M)
    checks = {
        'completed': 'done' in text.splitlines() and 'consumer exit=0 status=0' in text,
        'async JS': 'recv probe.ack string' in text and 'reply ok' in text,
        'Qt replica': mirror == colors,
        'different processes': bool(start and child and start[1] != child[1]),
        'shared buffer': frames == colors,
        'touch': 'recv probe.touch string "start tap"' in text and any(
            json.loads(json.loads(line)).get('trusted') is True
            for line in re.findall(r'^recv probe.touch string ("\{.*\}")$', text, re.M)),
    }
    if 'sync extension=true' in text:
        checks['synchronous JS'] = 'native addOne input=41' in text and 'sync result {"sync":42}' in text
    else:
        checks['no sync API'] = 'sync extension=false' in text and r'\"native\":\"undefined\"' in text
    if cookies:
        # Never count the later server-side expiry as a native deletion.
        native = text.partition('expiry requested')[0]
        after_delete = native.rpartition('deleted=1\n')[2]
        checks.update({
            'HTTP cookies': 'cookie sent httpOnly=1 js=1' in text,
            'HttpOnly hidden from JS': 'document cookie {"js":true,"http":false}' in text,
            'cookie listing': 'cookie manager count=1 httpOnly=false js=true' in text
                              and 'cookie manager count=2 httpOnly=true js=true' in text,
            'cookie removal': native.count('deleted=1\n') == 2
                              and 'cookie sent httpOnly=0 js=0' in after_delete
                              and 'document cookie {"js":false,"http":false}' in after_delete,
        })
    return checks


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('logs', type=Path, nargs='+')
    parser.add_argument('--skip-cookies', action='store_true', help='graphics and JS only')
    args = parser.parse_args()
    failed = False
    for log in args.logs:
        results = check(log.read_text(), not args.skip_cookies)
        failed |= not all(results.values())
        print(log.name, ', '.join(f"{name}: {'OK' if ok else 'FAIL'}" for name, ok in results.items()))
    raise SystemExit(int(failed))
