#!/usr/bin/env python3
"""Exercise the ustar index through the Packager worker.

Usage: python3 packager/tests/test-template-archive.py PACKAGER_COMMAND [ARGS...]
For a cross build the command can start with qemu-ARCH-static -L SDK_SYSROOT.
"""

import io
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile


COMMAND = sys.argv[1:]


def template_info(root):
    report = subprocess.check_output(COMMAND + ['--tool', 'info', '--template', str(root)])
    return json.loads(report)['template']


def item(name, typ=tarfile.REGTYPE, data=b''):
    header = tarfile.TarInfo(name)
    header.type = typ
    header.size = len(data)
    return header, data


class TemplateArchiveTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.archive = self.root / 'template.tar'
        self.abi = template_info(self.root)['hostAbi']
        runtime = 'android17-arm' if self.abi == 'armeabi-v7a' else 'android17-arm64'
        self.framework = f'runtime/{runtime}/system/framework'
        self.webview = f'runtime/{runtime}/system/product/app/webview'

    def write(self, *files):
        with tarfile.open(self.archive, 'w', format=tarfile.USTAR_FORMAT) as tar:
            parents = set()
            for header, data in files:
                for parent in reversed(Path(header.name).parents):
                    if (parent != Path('.') and parent not in parents
                            and '..' not in parent.parts and not parent.is_absolute()):
                        parents.add(parent)
                        info, _ = item(str(parent), tarfile.DIRTYPE)
                        tar.addfile(info)
                tar.addfile(header, io.BytesIO(data))

    def assert_rejected(self, reason):
        info = template_info(self.root)
        self.assertIn(reason, info['archiveError'])
        self.assertFalse(info['libDirPresent'])
        self.assertFalse(info['runtimePresent'])

    def test_index_and_optional_webview(self):
        self.write(item('lib/libEGL.so', data=b'egl'),
                   item(f'{self.framework}/framework.jar', data=b'jar'),
                   item(f'{self.framework}/{"long-path-" * 10}/extra', data=b'data'),
                   item(self.webview, tarfile.DIRTYPE),
                   item('webview/lib/libwebviewchromium_loader.so', data=b'loader'),
                   item('webview/lib/libwebviewchromium_plat_support.so', data=b'platform'))
        info = template_info(self.root)
        self.assertEqual(info['archiveError'], '')
        self.assertTrue(info['libDirPresent'])
        self.assertTrue(info['runtimePresent'])
        self.assertFalse(info['webViewPresent'])
        apk = self.root / 'template/webview/webview.apk'
        apk.parent.mkdir(parents=True)
        with zipfile.ZipFile(apk, 'w') as provider:
            for name in ('libwebviewchromium.so', 'libcrashpad_handler_trampoline.so'):
                provider.writestr(f'lib/{self.abi}/{name}', b'library')
        self.assertTrue(template_info(self.root)['webViewPresent'])

    def test_traversal_and_absolute_names(self):
        for path in ('../escape', 'lib/../escape', '/absolute'):
            with self.subTest(path=path):
                self.write(item(path, data=b'x'))
                self.assert_rejected('invalid or duplicate member name')

    def test_duplicate(self):
        self.write(item('lib/duplicate', data=b'first'), item('lib/duplicate', data=b'second'))
        self.assert_rejected('invalid or duplicate member name')

    def test_links(self):
        for typ in (tarfile.LNKTYPE, tarfile.SYMTYPE):
            header, data = item('lib/link', typ)
            header.linkname = 'target'
            self.write((header, data))
            self.assert_rejected('only regular files and directories')

    def test_bad_checksum_and_truncated_member(self):
        self.write(item('large', data=b'x' * 1024))
        good = self.archive.read_bytes()
        self.archive.write_bytes(b'X' + good[1:])
        self.assert_rejected('invalid header checksum')
        self.archive.write_bytes(good[:513])
        self.assert_rejected('truncated member')


if __name__ == '__main__':
    if not COMMAND:
        sys.exit(__doc__)
    unittest.main(argv=[sys.argv[0]])
