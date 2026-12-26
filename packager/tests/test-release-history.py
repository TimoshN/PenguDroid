#!/usr/bin/env python3
"""Usage: python3 packager/tests/test-release-history.py PACKAGER_COMMAND [ARGS...]."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


REPO = Path(__file__).resolve().parents[2]
SIMPLE = REPO / 'fixtures/simple-activity/SimpleActivity.apk'
OTHER = REPO / 'fixtures/service-routing/ServiceRouting.apk'


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        env = dict(os.environ, HOME=work, XDG_CONFIG_HOME=work, XDG_DATA_HOME=str(root / 'data'),
                   XDG_CACHE_HOME=str(root / 'cache'))
        (root / 'user-dirs.dirs').write_text('XDG_DOCUMENTS_DIR="$HOME/Documents"\n')
        docs = root / 'Documents/PenguDroid'

        def tool(*args, event, fail=False):
            p = subprocess.run([*sys.argv[1:], '--tool', *map(str, args)],
                               env=env, text=True, capture_output=True)
            assert (p.returncode != 0) == fail, p.stdout + p.stderr
            return next(json.loads(line) for line in p.stdout.splitlines()
                        if json.loads(line).get('event') == event)

        template = root / 'template-data'
        info = tool('info', '--template', template, event='info')['template']
        runtime = 'android17-arm' if info['arch'] == 'armv7hl' else 'android17-arm64'
        for path in ('pengudroid', 'qt-host', 'LICENSE', 'lib/libEGL.so',
                     f'runtime/{runtime}/system/framework/framework.jar'):
            file = template / 'template' / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_bytes(b'Packager test fixture\n')

        def inspect(apk=SIMPLE):
            return tool('analyze', '--apk', apk, event='analysis')

        simple = inspect()
        aurora = simple['suggestedPackage']
        android = simple['androidPackage']
        assert simple['suggestedRelease'] == '1', simple
        assert simple['outputSubdirectory'] == android == 'org.pengudroid.simpleactivity', simple
        assert aurora == 'io.github.denizomer10.org_pengudroid_simpleactivity', simple
        assert inspect(OTHER)['suggestedRelease'] == '1'
        legacy = docs / 'Старый перевод'
        legacy.mkdir(parents=True)
        (legacy / f'{aurora}-1.0-7.{info["arch"]}.rpm').touch()
        (legacy / f'{aurora}Other-1.0-40.{info["arch"]}.rpm').touch()
        assert inspect()['suggestedRelease'] == '8'
        assert inspect(OTHER)['suggestedRelease'] == '1'

        def build(apk, package, name, version, *flags, fail=False):
            return tool('build', '--apk', apk, '--package', package, '--name', name,
                        '--version', version, '--template', template, '--no-webview', '--no-sign',
                        *flags, event='error' if fail else 'result', fail=fail)

        build(SIMPLE, aurora, 'Тест без иконки', '1.0', '--icon', root / 'missing.png', fail=True)
        assert inspect()['suggestedRelease'] == '8'
        # The GUI sends no name, package ID or version; the worker reads all
        # three from the actual APK, not from stale analysis data.
        gui = {'apkPath': str(SIMPLE), 'templateRoot': str(template), 'webView': False,
               'sign': False, 'release': '', 'iconMode': 'Scale', 'license': 'Proprietary',
               'orientation': 'All', 'categories': ['Utility'], 'permissions': ['Documents']}
        one = tool('build', '--config', json.dumps(gui), event='result')
        assert Path(one['rpmPath']).parent == docs / android, one
        tags = tool('inspect', '--rpm', one['rpmPath'], event='inspection')
        assert (tags['name'], tags['version'], tags['release'], tags['summary']) == (
            aurora, simple['suggestedVersion'], '8', f'{simple["label"]} (Android)'), tags
        Path(one['rpmPath']).unlink()
        (legacy / f'{aurora}-1.0-7.{info["arch"]}.rpm').unlink()
        assert inspect()['suggestedRelease'] == '9'

        out = root / 'custom-output'
        two = build(SIMPLE, aurora + 'Renamed', 'Второй перевод', '2.0', '--output-dir', out)
        assert Path(two['rpmPath']).parent == out, two
        assert f'-2.0-9.{info["arch"]}.rpm' in two['rpmPath'], two
        gui['release'] = '25'
        explicit = tool('build', '--config', json.dumps(gui), event='result')
        assert Path(explicit['rpmPath']).parent == docs / android, explicit
        assert f'-{simple["suggestedVersion"]}-25.{info["arch"]}.rpm' in explicit['rpmPath'], explicit
        assert inspect()['suggestedRelease'] == '26'
        assert inspect(OTHER)['suggestedRelease'] == '1'
        print('APK-derived identity, package-ID folder, and automatic and manual releases verified.')

        # Selecting the system engine must not silently fall back to a
        # differently configured Qt binary, or require the Android APK.
        gui.update(auroraWebView=True, webView=True, release='27')
        missing = tool('build', '--config', json.dumps(gui), event='error', fail=True)
        assert 'Missing Aurora WebView host' in missing['message'], missing
        (template / 'template/qt-host-aurora').write_bytes(b'Aurora engine fixture')
        info = tool('info', '--template', template, event='info')['template']
        assert info['auroraWebViewPresent'] and not info['webViewPresent'], info
        provider = template / f'template/runtime/{runtime}/system/product/app/webview/webview.apk'
        provider.parent.mkdir(parents=True)
        provider.write_bytes(b'Not for the Aurora backend')
        built = tool('build', '--config', json.dumps(gui), event='result')
        paths = subprocess.check_output(['rpm', '-qpl', built['rpmPath']], text=True)
        assert 'webview.apk' not in paths and 'webview-provider' not in paths, paths
        payload = subprocess.check_output(['rpm2cpio', built['rpmPath']])
        entry = subprocess.check_output(['cpio', '--quiet', '-i', '--to-stdout', './usr/bin/' + aurora],
                                        input=payload)
        assert entry == b'Aurora engine fixture', entry
        build(SIMPLE, aurora, 'Test', '1.0', '--aurora-webview', fail=True)
        print('Aurora WebView selects the alternate launcher and omits the Chromium provider.')


if __name__ == '__main__':
    main()
