#!/usr/bin/env python3
"""Print exact paths for tar --anchored --no-wildcards --exclude-from.

Only for a prepared Android 17 Packager template. Never modifies the GSI or
staging directory. Keep the public NDK surface, the observed runtime baseline,
media plugins and their transitive dependencies, including literal dlopen names.
"""
import argparse
import json
from pathlib import Path
import subprocess
import sys

from diagnostics.aurora_runtime_deps import PROTECTED, dependencies


BASELINE = Path(__file__).resolve().parents[1] / 'rpm/aurora/maxnext-arm64-minimal-libs.files'


def boot_jars(host, runtime):
    # The data-only image has no boot.art. Require the complete resolved class
    # path instead of relying on the overall sysroot verdict.
    result = subprocess.run([host, 'sysroot', runtime], capture_output=True, text=True)
    lines = [line.strip() for line in result.stdout.splitlines()
             if line.strip().startswith('BOOTCLASSPATH=')]
    if len(lines) != 1:
        raise ValueError('could not determine boot class path')
    paths = {Path(p).resolve() for p in lines[0].split('=', 1)[1].split(':')}
    if len(paths) != 52 or not all(p.is_file() and runtime in p.parents for p in paths):
        raise ValueError('expected 52 packaged Android 17 boot class path jars')
    return paths


def extra_data(path, system, boot):
    if path in boot:
        return False
    rel = path.relative_to(system)
    if path.suffix == '.fsv_meta':
        return True  # Android fs-verity sidecars are not used by Aurora RPMs.
    # PenguDroid doesn't launch Android system_server. Do not remove the
    # framework-*.jar APIs, classpath metadata, or any media service jars.
    return (rel.match('apex/*/javalib/service-*.jar') or
            rel.match('apex/*/javalib/service-*.jar.prof')) and not PROTECTED.search(path.name)


def exclusions(template, runtime, host, traces, extra):
    system = runtime / 'system'
    boot = boot_jars(host, runtime)
    baseline = set(BASELINE.read_text().splitlines()) | {'libpower.so'}
    for line in (system / 'etc/public.libraries.txt').read_text().splitlines():
        fields = line.partition('#')[0].split()
        if fields:
            baseline.add(fields[0])
    seen = set()
    for trace in traces:
        session = json.loads(trace.read_text())
        for event in ('read', 'open', 'mapped', 'executable'):
            seen.update(name[5:] for name in session[event] if name.startswith('data/'))
    files = {str(f.relative_to(template)): f for f in template.rglob('*') if f.is_file()}
    provider = 'lib/pengudroid-bionic/libc.so'
    required = {'lib/libart.so', 'lib/libandroid_runtime.so', 'lib/libhwui.so',
                'pengudroid', 'qt-host', 'webview/webview.apk'}
    required.add(provider if provider in files else 'lib/libpengudroid_shim.so')
    if not required <= files.keys():
        raise ValueError(f'incomplete template: {sorted(required - files.keys())}')
    for index, path in enumerate(extra):
        if not path.is_file():
            raise ValueError(f'missing extra dependency root: {path}')
        files[f'@extra{index}/{path.name}'] = path
    candidates = set()
    for name, path in files.items():
        if name in seen:
            continue
        if path.parent == template / 'lib' and path.suffix == '.so':
            if path.name not in baseline and not PROTECTED.search(path.name):
                candidates.add(name)
        elif system in path.parents and extra_data(path, system, boot):
            candidates.add(name)
    needed = dependencies(files, files.keys() - candidates)
    result = sorted(candidates - needed.keys())
    size = sum(files[n].stat().st_size for n in result)
    print(f'compact template: excluding {len(result)} files ({size / 2**20:.2f} MiB)', file=sys.stderr)
    return result


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('template', type=Path)
    parser.add_argument('--host-bin', type=Path, required=True)
    parser.add_argument('--runtime', choices=('android17-arm', 'android17-arm64'), required=True)
    parser.add_argument('--trace', type=Path, action='append', default=[])
    parser.add_argument('--extra', type=Path, action='append', default=[], help='additional APK or prepared DSO to scan')
    args = parser.parse_args()
    root = args.template.resolve()
    for name in exclusions(root, root / 'runtime' / args.runtime, args.host_bin, args.trace, args.extra):
        print(name)
