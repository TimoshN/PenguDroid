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

from aurora_lean_metadata import compat_config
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


# These are command-line entry points, not shared Java libraries. Never
# infer this from being outside BOOTCLASSPATH: e.g. org.apache.http.legacy
# and androidx.window.extensions may be loaded on demand.
SHELL_JARS = {
    'abx.jar', 'am.jar', 'appwidget.jar', 'bmgr.jar', 'bu.jar', 'content.jar',
    'hid.jar', 'incident-helper-cmd.jar', 'monkey.jar', 'requestsync.jar',
    'sm.jar', 'svc.jar', 'telecom.jar', 'tradeinmode.jar', 'uinput.jar', 'vr.jar',
}

# These roots are exported to ART even when the APEX contains no boot jars.
RUNTIME_APEX = {'com.android.' + name for name in ('art', 'runtime', 'conscrypt', 'i18n', 'tzdata')}


def system_asset(rel):
    return (rel.as_posix() in ('etc/fonts.xml', 'etc/font_fallback.xml') or
            rel.parent == Path('fonts') or
            rel.parent in (Path('etc/security/cacerts'), Path('apex/com.android.conscrypt/cacerts')))


def image_only(rel):
    if rel.parent == Path('framework') and rel.name in SHELL_JARS:
        return True
    parts = rel.parts
    if parts[:3] == ('system_ext', 'framework', 'oat') and rel.suffix in ('.odex', '.vdex'):
        # The pinned system_ext JARs contain their own DEX. Never match app AOT.
        return True
    if parts[:2] in (('product', 'overlay'), ('system_ext', 'overlay')) and rel.suffix == '.apk':
        # Static GSI overlays for SystemUI, cutouts, navigation modes, etc.
        # The hosted process doesn't run OverlayManagerService or create idmaps.
        return True
    if rel.as_posix() in {
        'system_ext/bin/wificond', 'system_ext/bin/hwservicemanager',
        'system_ext/bin/hw/android.hidl.allocator@1.0-service',
        'framework/services.jar.prof', 'apex/com.android.art/etc/dirty-image-objects',
        'etc/apexd/empty_erofs.img', 'etc/fstab.postinstall', 'etc/mke2fs.conf',
        'etc/security/otacerts.zip', 'etc/security/fsverity/BuildManifest.apk.idsig',
        'etc/security/fsverity/BuildManifest.apk', 'etc/perfetto/persistent_cfg.pbtxt',
        'etc/cgroups.json', 'etc/task_profiles.json', 'etc/ftrace_synthetic_events.conf',
        'etc/mkshrc', 'etc/xtables.lock', 'etc/gps_debug.conf', 'etc/default_screenshot.png',
        'etc/displayconfig/default_television.xml', 'etc/res/images/charger/battery_fail.png',
        'etc/res/images/charger/battery_scale.png', 'product/etc/apns-conf.xml',
        'system_ext/etc/gsi/init.vndk-nodef.rc', 'apex/com.android.apex.cts.shim/etc/hash.txt',
        'apex/com.android.wifi/etc/wpa_supplicant_mainline.conf',
    }:
        return True
    # Normalize only the etc/ roots of the Android 17 image partitions.
    if parts[0] == 'apex':
        if parts[2:] == ('apex_manifest.pb',):
            return parts[1] not in RUNTIME_APEX
        # Inputs for apexd/aconfigd/derive_sdk. The Android 17 flag readers
        # use /metadata/aconfig, not these per-module source files.
        if len(parts) == 4 and parts[2] == 'etc' and rel.name in {
                'sdkinfo.pb', 'flag.info', 'flag.map', 'flag.val', 'package.map'}:
            return True
        parts = parts[2:]
    elif parts[0] in ('product', 'system_ext'):
        parts = parts[1:]
    if len(parts) < 2 or parts[0] != 'etc':
        return False
    if parts[1] in ('selinux', 'init', 'kernel', 'seccomp_policy'):
        return True
    # SystemConfig runs in system_server. Keep compatconfig: the hosted
    # launcher itself computes disabledCompatChanges before binding the app.
    if parts[1] in ('permissions', 'default-permissions', 'sysconfig'):
        return len(parts) == 3 and rel.suffix == '.xml'
    if parts[1:] == ('classpaths', 'systemserverclasspath.pb'):
        return True
    return len(parts) == 2 and (
        rel.name in {'aconfig_flags.pb', 'build_flags.json', 'fs_config_dirs', 'fs_config_files',
                     'boot-image.prof', 'boot-image.bprof', 'ld.config.txt', 'linker.config.pb'} or
        rel.name.endswith(('.rc', '.32rc', '.33rc', '.34rc', '.35rc', '.protolog.pb')))


def extra_data(path, system, boot, *, lean=False):
    if path in boot:
        return False
    rel = path.relative_to(system)
    if lean and (system_asset(rel) or image_only(rel)):
        return True
    if path.suffix == '.fsv_meta':
        return True  # Android fs-verity sidecars are not used by Aurora RPMs.
    # PenguDroid doesn't launch Android system_server. Do not remove the
    # framework-*.jar APIs, classpath metadata, or any media service jars.
    return (rel.match('apex/*/javalib/service-*.jar') or
            rel.match('apex/*/javalib/service-*.jar.prof')) and not PROTECTED.search(path.name)


def merged_notices(system):
    # Read-only audits of an unmodified GSI must never drop licenses. Require
    # every source byte and filename to be present in the staged aggregate.
    directory = system / 'usr/hyphen-data'
    notice = directory / 'NOTICE.txt'
    if not notice.is_file():
        return set()
    data = notice.read_bytes()
    return {p for p in directory.glob('hyph-*.lic.txt')
            if p.name.encode() + b'\n' + p.read_bytes() + b'\n\n' in data}


def merged_compat_sources(system):
    output, sources, xml = compat_config(system)
    if output.is_file() and output.read_bytes() == xml:
        return set(sources)
    return set()


def empty_runtime_dirs(template, runtime, files, removed, seen):
    # tar otherwise still ships every empty directory, which the Packager
    # reproduces as a separate RPM entry. Only prune newly emptied subtrees.
    keep = {runtime / 'system/product/app/webview', runtime / 'system/etc/security'}
    keep.update(template / name for name in seen)
    candidates = set()
    for name, path in files.items():
        if runtime not in path.parents:
            continue
        if name in removed:
            candidates.update(path.parents)
        else:
            keep.add(path)
    parents = {parent for path in keep for parent in path.parents}
    return {str(p.relative_to(template)) for p in candidates - parents - keep if runtime in p.parents}


def exclusions(template, runtime, host, traces, extra, *, lean=False):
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
    merged = (merged_notices(system) | merged_compat_sources(system)) if lean else set()
    candidates = set()
    for name, path in files.items():
        if name in seen:
            continue
        if lean and (path == runtime / 'init.environ.rc' or path in merged):
            candidates.add(name)
        elif path.parent == template / 'lib' and path.suffix == '.so':
            if path.name not in baseline and not PROTECTED.search(path.name):
                candidates.add(name)
        elif system in path.parents and extra_data(path, system, boot, lean=lean):
            candidates.add(name)
    needed = dependencies(files, files.keys() - candidates)
    result = candidates - needed.keys()
    size = sum(files[n].stat().st_size for n in result)
    profile = 'lean' if lean else 'compact'
    print(f'{profile} template: excluding {len(result)} files ({size / 2**20:.2f} MiB)', file=sys.stderr)
    kept = [p for name, p in files.items() if name not in result and runtime in p.parents]
    print(f'runtime data: {len(kept)} files ({sum(p.stat().st_size for p in kept) / 2**20:.2f} MiB)',
          file=sys.stderr)
    if lean:
        result.update(empty_runtime_dirs(template, runtime, files, result, seen))
    return sorted(result)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('template', type=Path)
    parser.add_argument('--host-bin', type=Path, required=True)
    parser.add_argument('--runtime', choices=('android17-arm', 'android17-arm64'), required=True)
    parser.add_argument('--profile', choices=('compact', 'lean'), default='compact')
    parser.add_argument('--trace', type=Path, action='append', default=[])
    parser.add_argument('--extra', type=Path, action='append', default=[], help='additional APK or prepared DSO to scan')
    args = parser.parse_args()
    root = args.template.resolve()
    for name in exclusions(root, root / 'runtime' / args.runtime, args.host_bin, args.trace, args.extra,
                           lean=args.profile == 'lean'):
        print(name)
