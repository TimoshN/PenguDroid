#!/usr/bin/env python3
"""Join aurora-runtime-usage captures with an Aurora application's data directory.

This produces a review list, not a deletion list. No package is modified.
On the host: python3 aurora-runtime-report.py DATA TRACE.json [...] > files.tsv
"""
import argparse
from collections import defaultdict
import csv
import json
from pathlib import Path
import re
import sys
import zipfile

from aurora_runtime_deps import PROTECTED, dependencies


def dex_hints(files, candidates):
    """Find possible System.loadLibrary("foo") names, not proof of a call."""
    # DEX string_data_item: one-byte ULEB128 length for short ASCII names,
    # MUTF-8 bytes, NUL. Common words like 'event' can be false positives.
    needles = {}
    for name in candidates:
        match = re.fullmatch(r'lib/lib([a-zA-Z0-9_@.+-]{1,127})\.so', name)
        if match:
            stem = match[1].encode('ascii')
            needles[bytes([len(stem)]) + stem + b'\0'] = name
    if not needles:
        return {}
    pattern = re.compile(b'|'.join(map(re.escape, needles)))
    hints = {}
    for name, path in sorted(files.items()):
        if path.suffix not in ('.jar', '.apk') or not zipfile.is_zipfile(path):
            continue
        with zipfile.ZipFile(path) as archive:
            for entry in archive.namelist():
                if re.fullmatch(r'classes\d*\.dex', entry):
                    for hit in pattern.finditer(archive.read(entry)):
                        hints.setdefault(needles[hit[0]], f'dex-name:{name}!{entry}')
    return hints


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('data', type=Path, help='staged usr/share/<package> or installed data')
    parser.add_argument('trace', nargs='+', type=Path)
    parser.add_argument('--baseline', type=Path, help='additional library basenames to preserve')
    args = parser.parse_args()
    root = args.data.resolve()
    files = {str(f.relative_to(root)): f for f in root.rglob('*') if f.is_file()}
    prefix = root.parent if root.name == 'data' else root.parent.parent
    # Packager APK names need not match either the Android or the Aurora ID.
    # Check the package against the host binary, not the trace being audited.
    if root.name == 'data':
        matches = [p.name for p in (prefix / 'bin').glob('*') if p.is_file()]
    else:
        matches = [root.name] if (prefix / 'bin' / root.name).is_file() else []
    if not matches:
        # Legacy data-only exports do not include the Qt executable.
        packages = {'apps/MaxNext.apk': 'io.github.denizomer10.MaxNext',
                    'apps/telegram.apk': 'io.github.denizomer10.Telegram'}
        matches = [package for apk, package in packages.items() if apk in files]
    if len(matches) != 1 or 'lib/libart.so' not in files or not any((root / 'apps').glob('*.apk')):
        parser.error('expected a single Aurora application with an APK and ART')
    package = matches[0]
    baseline = set(args.baseline.read_text().splitlines()) if args.baseline else set()
    for public in root.glob('runtime/*/system/etc/public.libraries.txt'):
        for line in public.read_text().splitlines():
            fields = line.partition('#')[0].split()
            if fields:
                baseline.add(fields[0])  # nopreload does not mean optional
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

    flat = {name for name, path in files.items() if path.parent == root / 'lib' and path.suffix == '.so'}
    reason = dict.fromkeys(files.keys() - flat, 'outside-flat-libs')
    reason.update({name: 'baseline' for name in flat if files[name].name in baseline})
    reason.update({name: 'observed' for name in flat & seen.keys()})
    # Include the Qt entry point in a full staging tree, even if the TSV is
    # scoped to the data directory. It may name other libraries at runtime.
    frontend = prefix / 'bin' / package
    binaries = files.copy()
    if frontend.is_file():
        binaries['@qt-host'] = frontend
        reason['@qt-host'] = 'frontend'
    # Keep the packaging policy separate from the evidence. A protected
    # plugin can pull in an entire HAL without any observed user of it.
    hints = dex_hints(files, flat - reason.keys())
    evidence = {**reason, **hints}
    evidence.update(dependencies(binaries, evidence))
    reason.update(dict.fromkeys(hints, 'dex-name'))
    reason.update({name: 'protected' for name in flat if PROTECTED.search(files[name].name)})
    needed = dependencies(binaries, reason)
    totals = defaultdict(list)
    out = csv.writer(sys.stdout, delimiter='\t', lineterminator='\n')
    out.writerow(['path', 'bytes', 'open', 'read', 'mapped', 'executable', 'decision', 'needed_by', 'evidence'])
    for name, path in sorted(files.items()):
        size = path.stat().st_size
        decision = reason.get(name, 'dependency' if name in needed else 'review')
        totals[decision].append(size)
        out.writerow([name, size, *[','.join(seen[name][k]) for k in ('open', 'read', 'mapped', 'executable')],
                      decision, needed.get(name, ''), evidence.get(name, 'unconfirmed')])
    for key, sizes in sorted(totals.items()):
        print(f'{key}: {len(sizes)} files, {sum(sizes)/2**20:.2f} MiB', file=sys.stderr)


if __name__ == '__main__':
    main()
