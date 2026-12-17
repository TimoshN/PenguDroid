#!/usr/bin/env python3
"""On Aurora, watch read-only APM package files, never guest/profile data.

Run before launching the app. Write JSON to stdout; READY goes to stderr.
inotify observes all readers, not just this app. A file opened without being
read/mapped is not evidence that the file's contents were used. Avoid package
verification and other diagnostics during capture. No root or ptrace required.
"""
import argparse
import ctypes
import json
import os
from pathlib import Path
import re
import select
import struct
import sys
import time

OPEN, ACCESS, OVERFLOW, IGNORED = 0x20, 1, 0x4000, 0x8000
EVENT = struct.Struct('iIII')


def watch(root):
    libc = ctypes.CDLL(None, use_errno=True)
    fd = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
    if fd < 0:
        raise OSError(ctypes.get_errno(), 'inotify_init1')
    watches = {}
    for subdir in ('bin', 'data'):
        for path in (root / subdir).rglob('*'):
            if path.is_symlink() or not path.is_file():
                continue
            wd = libc.inotify_add_watch(fd, os.fsencode(path), OPEN | ACCESS)
            if wd < 0:
                raise OSError(ctypes.get_errno(), 'inotify_add_watch', str(path))
            watches.setdefault(wd, []).append(str(path.relative_to(root)))
    if not watches:
        raise RuntimeError('No package files found')
    return fd, watches


def events(fd, watches, seen):
    while True:
        try:
            buf = os.read(fd, 65536)
        except BlockingIOError:
            return
        offset = 0
        while offset < len(buf):
            wd, mask, _, size = EVENT.unpack_from(buf, offset)
            offset += EVENT.size + size
            if mask & (OVERFLOW | IGNORED):
                raise RuntimeError('inotify overflow or package changed; discard this run')
            for name in watches[wd]:
                if mask & OPEN:
                    seen['open'].add(name)
                if mask & ACCESS:
                    seen['read'].add(name)


def sample_maps(root, seen):
    prefix = os.fsencode(root) + b'/'
    uid = os.getuid()
    count = 0
    for proc in Path('/proc').glob('[0-9]*'):
        try:
            if proc.stat().st_uid != uid:
                continue
            matched = False
            with (proc / 'maps').open('rb') as maps:
                for line in maps:
                    if prefix not in line:
                        continue
                    fields = line.split(None, 5)
                    if len(fields) != 6 or not fields[5].startswith(prefix):
                        continue
                    path = os.fsdecode(fields[5][len(prefix):].rstrip(b'\n'))
                    if path.startswith(('bin/', 'data/')):
                        matched = True
                        seen['mapped'].add(path)
                        if b'x' in fields[1]:
                            seen['executable'].add(path)
            count += matched
        except OSError:
            continue  # process exited or procfs access restricted
    return count


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('package')
    parser.add_argument('--seconds', default=90, type=int,
                        help='monotonic seconds (device suspend does not count)')
    args = parser.parse_args()
    if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]*', args.package) or args.seconds <= 0:
        parser.error('invalid package or duration')
    root = (Path('/opt/app') / args.package / 'current').resolve(strict=True)
    fd, watches = watch(root)
    seen = {key: set() for key in ('open', 'read', 'mapped', 'executable')}
    print('READY', root, len(watches), file=sys.stderr, flush=True)
    start = time.monotonic()
    peak = samples = 0
    while time.monotonic() - start < args.seconds:
        peak = max(peak, sample_maps(root, seen))
        samples += 1
        until = time.monotonic() + 0.75
        while select.select([fd], [], [], max(0, until - time.monotonic()))[0]:
            events(fd, watches, seen)
            if time.monotonic() >= until:
                break
    events(fd, watches, seen)
    os.close(fd)
    json.dump(dict(package=args.package, version=root.name, seconds=args.seconds,
                   watches=len(watches), samples=samples, peak_processes=peak,
                   **{k: sorted(v) for k, v in seen.items()}), sys.stdout, indent=1)
    print()


if __name__ == '__main__':
    main()
