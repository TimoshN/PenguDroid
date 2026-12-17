"""Host-only tests: no GSI, Android signing key, SDK or device required."""
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
import zipfile


HERE = Path(__file__).resolve().parent
SPLIT = runpy.run_path(str(HERE / 'split-aurora-webview.py'))
sys.path.insert(0, str(HERE))
try:
    COMPACT = runpy.run_path(str(HERE / 'aurora-runtime-exclusions.py'))
finally:
    sys.path.pop(0)


class CompactRuntime(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)

    def provider(self, extra=None):
        path = self.root / 'source.apk'
        with zipfile.ZipFile(path, 'w') as archive:
            archive.writestr('AndroidManifest.xml', b'manifest', zipfile.ZIP_DEFLATED)
            archive.writestr('classes.dex', b'dex data')
            archive.writestr('resources.arsc', b'resources')
            archive.writestr('assets/icu.dat', b'icu')
            for abi in SPLIT['ABIS']:
                for name in SPLIT['LIBRARIES']:
                    archive.writestr(f'lib/{abi}/{name}', b'library')
            if extra:
                archive.writestr(extra, b'unexpected')
        return zipfile.ZipFile(path)

    def test_only_native_payload_removed_and_stored_entries_aligned(self):
        out = self.root / 'compact.apk'
        with self.provider() as source:
            SPLIT['repack'](source, out)
            SPLIT['verify_payload'](source, out)
        with zipfile.ZipFile(out) as result:
            self.assertEqual(result.namelist(), ['AndroidManifest.xml', 'classes.dex',
                                                 'resources.arsc', 'assets/icu.dat'])

    def test_unknown_provider_library_fails_closed(self):
        with self.provider('lib/arm64-v8a/libextra.so') as source:
            with self.assertRaises(ValueError):
                SPLIT['repack'](source, self.root / 'compact.apk')

    def test_only_non_boot_server_jars_and_sidecars(self):
        folder = self.root / 'apex/com.android.example/javalib'
        boot = folder / 'service-boot.jar'
        for name in ('service-wifi.jar', 'service-wifi.jar.prof', 'framework.jar.fsv_meta'):
            self.assertTrue(COMPACT['extra_data'](folder / name, self.root, {boot}))
        for name in ('service-boot.jar', 'framework-wifi.jar', 'service-media-s.jar',
                     'service-webview.jar', 'webview.apk'):
            self.assertFalse(COMPACT['extra_data'](folder / name, self.root, {boot}))

    def test_keep_all_media_plugins_and_dynamic_dependencies(self):
        for name in ('libcodec2_soft_avcenc.so', 'libopus.so', 'libwebviewchromium.so',
                     'libcamera_client.so', 'libEGL.so', 'libstagefright.so'):
            self.assertRegex(name, COMPACT['PROTECTED'])
        archive = self.root / 'provider.apk'
        with zipfile.ZipFile(archive, 'w') as apk:
            apk.writestr('classes2.dex', b'\x00liboptional.so\x00')
        module = self.root / 'liboptional.so'
        module.touch()
        files = {'provider.apk': archive, 'lib/liboptional.so': module}
        self.assertIn('lib/liboptional.so', COMPACT['dependencies'](files, ['provider.apk']))


if __name__ == '__main__':
    unittest.main()
