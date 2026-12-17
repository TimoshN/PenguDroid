#!/usr/bin/env python3
"""Join aurora-runtime-usage captures with a staged MaxNext or Telegram data directory.

This produces a review list, not a deletion list. No package is modified.
On the host: python3 aurora-runtime-report.py DATA TRACE.json [...] > files.tsv
"""
import argparse
from collections import defaultdict
import csv
import json
from pathlib import Path
import sys

from aurora_runtime_deps import PROTECTED, dependencies


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('data', type=Path, help='staged usr/share/<package> or installed data')
    parser.add_argument('trace', nargs='+', type=Path)
    parser.add_argument('--baseline', type=Path, help='additional library basenames to preserve')
    args = parser.parse_args()
    root = args.data.resolve()
    files = {str(f.relative_to(root)): f for f in root.rglob('*') if f.is_file()}
    packages = {'apps/MaxNext.apk': 'io.github.denizomer10.MaxNext',
                'apps/telegram.apk': 'io.github.denizomer10.Telegram'}
    matches = [package for apk, package in packages.items() if apk in files]
    if len(matches) != 1 or 'lib/libart.so' not in files:
        parser.error('expected a MaxNext or Telegram data directory')
    package = matches[0]
    baseline = set(args.baseline.read_text().splitlines()) if args.baseline else set()
    seen = defaultdict(lambda: defaultdict(list))
    for trace in args.trace:
        info = json.loads(trace.read_text())
        if info['package'] != package or 'data/lib/libart.so' not in info['mapped']:
            parser.error(f'{trace}: not a {package} ART session')
        for event in ('open', 'read', 'mapped', 'executable'):
            for name in info[event]:
                if name.startswith('data/'):
                    seen[name[5:]][event].append(trace.stem)
        print(trace.stem, info['version'], file=sys.stderr)
    missing = seen.keys() - files.keys()
    if missing:
        parser.error(f'observed paths missing from this build: {sorted(missing)[:10]}')

    reason = {}
    for name, path in files.items():
        if path.parent != root / 'lib' or path.suffix != '.so':
            reason[name] = 'outside-flat-libs'
        elif PROTECTED.search(path.name):
            reason[name] = 'protected'
        elif name in seen:
            reason[name] = 'observed'
        elif path.name in baseline:
            reason[name] = 'baseline'
    # Include the Qt entry point in a full staging tree, even if the TSV is
    # scoped to the data directory. It may name other libraries at runtime.
    prefix = root.parent if root.name == 'data' else root.parent.parent
    frontend = prefix / 'bin' / package
    binaries = files.copy()
    if frontend.is_file():
        binaries['@qt-host'] = frontend
        reason['@qt-host'] = 'frontend'
    needed = dependencies(binaries, reason)
    totals = defaultdict(list)
    out = csv.writer(sys.stdout, delimiter='\t', lineterminator='\n')
    out.writerow(['path', 'bytes', 'open', 'read', 'mapped', 'executable', 'decision', 'needed_by'])
    for name, path in sorted(files.items()):
        size = path.stat().st_size
        decision = reason.get(name, 'dependency' if name in needed else 'review')
        totals[decision].append(size)
        out.writerow([name, size, *[','.join(seen[name][k]) for k in ('open', 'read', 'mapped', 'executable')],
                      decision, needed.get(name, '')])
    for key, sizes in sorted(totals.items()):
        print(f'{key}: {len(sizes)} files, {sum(sizes)/2**20:.2f} MiB', file=sys.stderr)


if __name__ == '__main__':
    main()
