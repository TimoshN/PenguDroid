#!/usr/bin/env python3
"""Usage: python3 packager/tests/test-xapk.py PACKAGER_COMMAND [ARGS...]."""

import hashlib
import io
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import zipfile


REPO = Path(__file__).resolve().parents[2]
PACKAGE = 'org.pengudroid.simpleactivity'
BASE = REPO / 'fixtures/simple-activity/SimpleActivity.apk'


def split_apk(name, package=PACKAGE, abi=None):
    """Minimal binary Android manifest plus a sentinel asset in a split APK."""
    strings = ['manifest', 'package', package, 'split', name]
    no_index = 0xffffffff
    data = b''
    offsets = []
    for value in strings:
        offsets.append(len(data))
        data += bytes((len(value), len(value))) + value.encode() + b'\0'
    data += b'\0' * (-len(data) % 4)
    start = 28 + 4 * len(offsets)
    pool = struct.pack('<HH6I', 1, 28, start + len(data), len(offsets), 0,
                       0x100, start, 0) + struct.pack('<5I', *offsets) + data
    attrs = b''.join(struct.pack('<IIIHBBI', no_index, key, value, 8, 0, 3, value)
                     for key, value in ((1, 2), (3, 4)))
    tag = struct.pack('<HH5I6H', 0x102, 16, 36 + len(attrs), 1, no_index,
                      no_index, 0, 20, 20, 2, 0, 0, 0) + attrs
    end = struct.pack('<HH5I', 0x103, 16, 24, 1, no_index, no_index, 0)
    manifest = struct.pack('<HHI', 3, 8, 8 + len(pool + tag + end)) + pool + tag + end
    apk = io.BytesIO()
    with zipfile.ZipFile(apk, 'w') as archive:
        archive.writestr('AndroidManifest.xml', manifest)
        archive.writestr('assets/sentinel.txt', name)
        if abi:
            archive.writestr(f'lib/{abi}/libwrong.so', 'not an ELF')
    return apk.getvalue()


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        env = dict(os.environ, HOME=work, XDG_CONFIG_HOME=work,
                   XDG_DATA_HOME=str(root / 'data'), XDG_CACHE_HOME=str(root / 'cache'))

        def tool(*args, event, fail=False):
            p = subprocess.run([*sys.argv[1:], '--tool', *map(str, args)],
                               env=env, text=True, capture_output=True)
            assert (p.returncode != 0) == fail, p.stdout + p.stderr
            return next(json.loads(line) for line in p.stdout.splitlines()
                        if json.loads(line).get('event') == event)

        template = root / 'template-data'
        arch = tool('info', '--template', template, event='info')['template']['arch']
        runtime = 'android17-arm' if arch == 'armv7hl' else 'android17-arm64'
        for path in ('pengudroid', 'qt-host', 'LICENSE', 'lib/libEGL.so',
                     f'runtime/{runtime}/system/framework/framework.jar'):
            file = template / 'template' / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_bytes(b'Packager test fixture\n')

        assets = split_apk('AssetBundles')
        base = BASE.read_bytes()

        def xapk(filename, *members):
            path = root / filename
            with zipfile.ZipFile(path, 'w', compression=zipfile.ZIP_DEFLATED) as archive:
                for name, payload in members:
                    archive.writestr(name, payload)
            return path

        # No outer manifest, misleading filenames, and the asset pack comes first.
        valid = xapk('Genshin-style.XAPK', ('some/assets-1278.apk', assets), ('vendor-1278.apk', base))
        analysis = tool('analyze', '--apk', valid, event='analysis')
        assert analysis['androidPackage'] == PACKAGE and analysis['splitCount'] == 1, analysis
        assert analysis['hostAbiPresent'] and analysis['label'] == 'PenguDroid Simple Activity', analysis
        default_id = 'io.github.denizomer10.org_pengudroid_simpleactivity'
        assert analysis['suggestedPackage'] == default_id, analysis

        def build(path, *args, fail=False):
            return tool('build', '--apk', path, '--work', root / 'work', '--output-dir', root,
                        '--template', template, '--no-webview', '--no-sign', *args, fail=fail,
                        event='error' if fail else 'result')

        mixed_case = PACKAGE.replace('pengudroid', 'PenguDroid')
        def with_mixed_case(payload):
            buf = io.BytesIO()
            with zipfile.ZipFile(io.BytesIO(payload)) as original, zipfile.ZipFile(buf, 'w') as archive:
                for name in original.namelist():
                    content = original.read(name)
                    if name == 'AndroidManifest.xml':
                        for encoding in ('utf-8', 'utf-16le'):
                            content = content.replace(PACKAGE.encode(encoding), mixed_case.encode(encoding))
                    archive.writestr(name, content)
            return buf.getvalue()

        mixed = xapk('mixed-case.xapk', ('assets.apk', split_apk('AssetBundles', mixed_case)),
                     ('base.apk', with_mixed_case(base)))
        mixed_analysis = tool('analyze', '--apk', mixed, event='analysis')
        assert mixed_analysis['androidPackage'] == mixed_case, mixed_analysis
        assert mixed_analysis['suggestedPackage'] == 'io.github.denizomer10.org_PenguDroid_simpleactivity', mixed_analysis

        def file_digests(result):
            rpm = subprocess.check_output(['rpm', '-qp', '--qf', '[%{FILENAMES}\t%{FILEDIGESTS}\n]',
                                           result['rpmPath']], text=True)
            return dict(line.split('\t', 1) for line in rpm.splitlines())

        result = build(valid)
        files = file_digests(result)
        installed = f'/usr/share/{default_id}/apps/org_pengudroid_simpleactivity'
        assert Path(result['rpmPath']).name.startswith(default_id + '-'), result
        assert files[installed + '.apk'] == hashlib.sha256(base).hexdigest()
        assert files[installed + '.splits/001.apk'] == hashlib.sha256(assets).hexdigest()
        assert not any(name.lower().endswith(('.xapk', '.odex', '.vdex')) for name in files)
        assert analysis['dexCount'] == 1
        assert 'dex2oat' in build(valid, '--aot', fail=True)['message']

        # Exercise the compiler contract without requiring an Android GSI on CI.
        # The checked-in DEX fixtures are real; only the compiler is a stub.
        compiler = template / 'aot'
        (compiler / 'lib').mkdir(parents=True)
        (compiler / 'lib/libart.so').write_bytes(b'ART')
        (compiler / 'dex2oat').write_bytes(b'dex2oat')
        jars = [f'system/framework/boot-{i}.jar' for i in range(52)]
        for jar in jars:
            (template / 'template/runtime' / runtime / jar).write_bytes(b'boot')
        (compiler / 'boot.txt').write_text('\n'.join(jars) + '\n')
        linker = compiler / 'ld-android.so'
        isa = 'arm' if arch == 'armv7hl' else 'arm64'
        linker.write_text(r"""#!/bin/sh
set -eu
test -s "$1"
for arg; do
    case "$arg" in
        -j*) jobs=${arg#-j} ;;
        --oat-file=*) oat=${arg#*=} ;;
        --output-vdex=*) vdex=${arg#*=} ;;
        --dex-file=*) test -s "${arg#*=}" ;;
        --instruction-set=*) isa=${arg#*=} ;;
        --class-loader-context=*) pcl=${arg#*=} ;;
        --dex-location=*) dex=${arg#*=} ;;
    esac
done
test -s "$ANDROID_ROOT/framework/boot-51.jar"
printf '%s\n' "$jobs" >> "$1.jobs"
if test -f "$1.crash" && test "$jobs" -gt 1; then
    printf incomplete > "$oat"
    printf incomplete > "$vdex"
    kill -KILL $$
fi
test ! -e "$oat" && test ! -e "$vdex"
printf '\177ELF%s' "$isa:$dex:$pcl" > "$oat"
printf vdex > "$vdex"
""")
        linker.chmod(0o755)
        split = io.BytesIO(assets)
        with zipfile.ZipFile(split, 'a') as z:
            z.writestr('classes.dex', (REPO / 'runtime/power/classes.dex').read_bytes())
        code = xapk('code.xapk', ('split.apk', split.getvalue()), ('base.apk', base))
        assert tool('analyze', '--apk', code, event='analysis')['dexCount'] == 2
        assert 'Qt host' in build(code, '--aot', '--standalone', fail=True)['message']
        info = tool('info', '--template', template, event='info')['template']
        limit = info['aotMaxJobs']
        auto = info['aotDefaultJobs']
        assert 1 <= limit <= 8 and auto == min(4, limit)
        jobs = compiler / 'dex2oat.jobs'
        compiled = file_digests(build(code, '--aot'))
        assert jobs.read_text().splitlines() == [str(auto)] * 2
        assert not any('/aot/' in name or 'dex2oat' in name for name in compiled)
        context = []
        for i, folder in enumerate([f'/usr/share/{default_id}/apps/oat/{isa}/org_pengudroid_simpleactivity',
                                    f'{installed}.splits/oat/{isa}/001']):
            stem = f'{i:03}-classes'
            location = f'code_cache/pengudroid-dex-v2/{stem}.dex'
            pcl = 'PCL[' + ':'.join(context) + '];PCL[]'
            expected = b'\x7fELF' + f'{isa}:{location}:{pcl}'.encode()
            assert compiled[f'{folder}/{stem}.odex'] == hashlib.sha256(expected).hexdigest()
            assert compiled[f'{folder}/{stem}.vdex'] == hashlib.sha256(b'vdex').hexdigest()
            context.append(location)
        for invalid in ('-1', '9', 'many'):
            assert 'error' == build(code, '--aot', '--aot-jobs', invalid, fail=True)['event']
        jobs.unlink()
        build(code, '--aot', '--aot-jobs', '1')
        assert jobs.read_text().splitlines() == ['1', '1']
        # The GUI passes a numeric thread count through JSON.
        config = dict(apkPath=str(BASE), templateRoot=str(template), workDir=str(root / 'work'),
                      outputDir=str(root), iconMode="Scale", webView=False, sign=False, aot=True, aotJobs=8)
        jobs.unlink()
        tool('build', '--config', json.dumps(config), event='result')
        assert jobs.read_text().splitlines() == [str(limit)]
        if auto > 1:
            (compiler / 'dex2oat.crash').touch()
            jobs.unlink()
            build(code, '--aot')
            assert jobs.read_text().splitlines() == [str(auto), '1', '1']
            jobs.unlink()
            assert 'dex2oat failed' in build(code, '--aot', '--aot-jobs', '2', fail=True)['message']
            assert jobs.read_text().splitlines() == ['2']
        # Even a successful exit needs a complete output pair.
        linker.write_text('#!/bin/sh\nexit 0\n')
        error = tool('build', '--config', json.dumps(config), event='error', fail=True)
        assert 'invalid dex2oat output' in error['message'], error
        linker.write_text('#!/bin/sh\nexit 3\n')
        assert 'dex2oat failed' in build(code, '--aot', fail=True)['message']
        assert not list((root / 'work').rglob('aot-*')), 'AOT scratch leaked'

        # An update can explicitly retain the legacy dotted RPM ID without
        # replacing or editing the real APK package ID.
        override = f'io.github.denizomer10.{PACKAGE}'
        custom = build(valid, '--package', override)
        assert Path(custom['rpmPath']).name.startswith(override + '-'), custom
        files = file_digests(custom)
        assert f'/usr/bin/{override}' in files and f'/usr/share/applications/{override}.desktop' in files
        stem = f'/usr/share/{override}/apps/{override.rsplit(".", 1)[-1]}'
        assert files[stem + '.apk'] == hashlib.sha256(base).hexdigest()
        assert files[stem + '.splits/001.apk'] == hashlib.sha256(assets).hexdigest()

        foreign = xapk('wrong-package.xapk', ('base.apk', base),
                       ('foreign.apk', split_apk('AssetBundles', 'com.example.foreign')))
        assert 'does not match' in str(tool('analyze', '--apk', foreign, event='error', fail=True))
        wrong_abi = xapk('wrong-abi.xapk', ('base.apk', base),
                         ('abi.apk', split_apk('config.x86', abi='x86')))
        analysis = tool('analyze', '--apk', wrong_abi, event='analysis')
        assert analysis['abis'] == ['x86'] and not analysis['hostAbiPresent'], analysis
        assert 'requires x86' in str(build(wrong_abi, fail=True))

        def apk_with_entries(filename, entries):
            apk = root / filename
            apk.write_bytes(base)
            with zipfile.ZipFile(apk, 'a', compression=zipfile.ZIP_DEFLATED) as archive:
                for name, payload in entries.items():
                    archive.writestr(name, payload)
            return apk

        wrong_apk = apk_with_entries('wrong-abi.apk', {'lib/x86/libwrong.so': b'data'})
        analysis = tool('analyze', '--apk', wrong_apk, event='analysis')
        assert analysis['abis'] == ['x86'] and not analysis['hostAbiPresent'], analysis
        assert f'APK requires x86; this Packager targets {analysis["hostAbi"]}' in str(build(wrong_apk, fail=True))

        # A .so-suffixed data file must not reach de-bionic, but an ELF entry
        # must still go through it and propagate any error. Stub only the helper.
        helper = template / 'template/pengudroid'
        helper.write_text('#!/bin/sh\n'
                          '[ "$1" = de-bionic ] && [ -f "$2" ] || exit 1\n'
                          'case "$3" in */libbroken.so) exit 3;; esac\n'
                          'printf "prepared ELF" > "$3"\n')
        helper.chmod(0o755)
        prefix = f'lib/{analysis["hostAbi"]}/'
        opaque = b'opaque native-directory data\0\xff'
        mixed_apk = apk_with_entries('native-data.apk', {prefix + 'libpayload.so': opaque,
                                                       prefix + 'libprepared.so': b'\x7fELF test fixture'})
        for path in (mixed_apk, xapk('native-data.xapk', ('base.apk', mixed_apk.read_bytes()), ('assets.apk', assets))):
            files = file_digests(build(path))
            installed_lib = f'/usr/share/{default_id}/lib/{PACKAGE}/'
            assert files[installed + '.apk'] == hashlib.sha256(mixed_apk.read_bytes()).hexdigest()
            assert files[installed_lib + 'libpayload.so'] == hashlib.sha256(opaque).hexdigest()
            assert files[installed_lib + 'libprepared.so'] == hashlib.sha256(b'prepared ELF').hexdigest()
        broken = apk_with_entries('broken-elf.apk', {prefix + 'libbroken.so': b'\x7fELF'})
        assert 'cannot prepare libbroken.so' in str(build(broken, fail=True))

        ambig = xapk('multiple-bases.xapk', ('wrong.apk', base), ('also.apk', base))
        assert 'more than one base' in str(tool('analyze', '--apk', ambig, event='error', fail=True))
        obb = xapk('with-obb.xapk', ('base.apk', base), (f'Android/obb/{PACKAGE}/main.obb', b'data'))
        assert 'separate OBB' in str(tool('analyze', '--apk', obb, event='error', fail=True))
        assert not list((root / 'work').glob('xapk-*')), 'XAPK scratch leaked'
        print('XAPK base selection, ABI validation, DEX AOT, intact RPM payload and cleanup verified.')


if __name__ == '__main__':
    main()
