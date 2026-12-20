#!/usr/bin/env python3
"""Usage: python3 packager/tests/test-open-uri.py PACKAGER_COMMAND [ARGS...]."""

import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import zipfile


PACKAGE = 'org.example.chat'
SCHEME = PACKAGE + '.login'
NONE = 0xffffffff


def manifest():
    strings = []

    def index(s):
        if s not in strings:
            strings.append(s)
        return strings.index(s)

    def tag(name, children=b'', /, **attrs):
        body = b''
        for key, value in attrs.items():
            boolean = isinstance(value, bool)
            raw = NONE if boolean else index(value)
            body += struct.pack('<IIIHBBI', NONE, index(key), raw, 8, 0,
                                0x12 if boolean else 3, int(value) if boolean else raw)
        return (struct.pack('<HH5I6H', 0x102, 16, 36 + len(body), 1, NONE, NONE,
                            index(name), 20, 20, len(attrs), 0, 0, 0) + body + children
                + struct.pack('<HH5I', 0x103, 16, 24, 1, NONE, NONE, index(name)))

    def view(scheme=SCHEME, host='callback', verify=False, **attrs):
        return tag('intent-filter', tag('action', name='android.intent.action.VIEW')
                   + tag('category', name='android.intent.category.DEFAULT')
                   + tag('category', name='android.intent.category.BROWSABLE')
                   + tag('data', scheme=scheme) + tag('data', host=host, **attrs), autoVerify=verify)

    path = '/android/' + PACKAGE + '/return'
    filters = (view() + view('https', 'example.org', True, path=path)
               + view('https', 'other.org', False, path=path)
               + view('https', 'example.org', True, path='/unrelated')
               + view('https', 'example.org', True, pathPrefix=path)
               + view('tel') + view('org.example.chatty') + view(host='*.example.org')
               + view(host='callback;invalid') + view(host='elsewhere', port='90'))
    activities = tag('activity', filters, name='.Return', exported=True)
    for i, kwargs in enumerate([{'enabled': False}, {'permission': 'example.permission'}]):
        activities += tag('activity', view(host='hidden'), name='.Hidden' + str(i), exported=True, **kwargs)
    activities += tag('activity', view(host='private'), name='.Private', exported=False)
    xml = tag('manifest', tag('application', activities), package=PACKAGE)
    data = b''
    offsets = []
    for s in strings:
        offsets.append(len(data))
        data += bytes((len(s), len(s))) + s.encode('ascii') + b'\0'
    data += b'\0' * (-len(data) % 4)
    start = 28 + 4 * len(offsets)
    pool = (struct.pack('<HH6I', 1, 28, start + len(data), len(offsets), 0, 0x100, start, 0)
            + struct.pack(f'<{len(offsets)}I', *offsets) + data)
    return struct.pack('<HHI', 3, 8, 8 + len(pool + xml)) + pool + xml


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        env = dict(os.environ, HOME=work, XDG_CONFIG_HOME=work, XDG_CACHE_HOME=work, XDG_DATA_HOME=work)

        def tool(*args):
            output = subprocess.check_output([*sys.argv[1:], '--tool', *map(str, args)], env=env, text=True)
            return json.loads(output.splitlines()[-1])

        apk = root / 'test.apk'
        with zipfile.ZipFile(apk, 'w') as archive:
            archive.writestr('AndroidManifest.xml', manifest())
        arch = tool('info', '--template', root)['template']['arch']
        runtime = 'android17-arm' if arch == 'armv7hl' else 'android17-arm64'
        for path in ('pengudroid', 'qt-host', 'LICENSE', 'lib/libEGL.so',
                     f'runtime/{runtime}/system/framework/framework.jar'):
            file = root / 'template' / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_bytes(b'fixture\n')
        for enabled in (False, True):
            if enabled:
                (root / 'template/qt-host.open-uri').write_text('1\n')
            result = tool('build', '--template', root, '--work', root / 'work', '--output-dir', root,
                          '--apk', apk, '--version', '1.0', '--no-sign', '--no-webview')
            cpio = subprocess.check_output(['rpm2cpio', result['rpmPath']])

            def extract(pattern):
                return subprocess.check_output(['cpio', '-i', '--quiet', '--to-stdout', pattern], input=cpio).decode()

            desktop = extract('*/applications/*.desktop')
            meta = json.loads(extract('*/pengudroid-app.json'))
            assert ('Intents=OpenURI;Start\n' in desktop) == enabled
            if enabled:
                assert f'MimeType=x-scheme-handler/{SCHEME};x-url-handler/example.org/android/{PACKAGE}/return;\n' in desktop
                assert meta['openUriTargets'] == [SCHEME + '://callback', f'https://example.org/android/{PACKAGE}/return']
            else:
                assert 'MimeType=' not in desktop and 'openUriTargets' not in meta
    print('OpenURI manifest filtering and template capability passed')


if __name__ == '__main__':
    main()
