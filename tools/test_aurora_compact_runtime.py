"""Host-only tests: no GSI, Android signing key, SDK or device required."""
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
import zipfile


HERE = Path(__file__).resolve().parent
SPLIT = runpy.run_path(str(HERE / 'split-aurora-webview.py'))
sys.path.insert(0, str(HERE))
try:
    COMPACT = runpy.run_path(str(HERE / 'aurora-runtime-exclusions.py'))
    LEAN = runpy.run_path(str(HERE / 'aurora_lean_metadata.py'))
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

    def test_lean_replaces_only_system_assets_and_omits_image_metadata(self):
        for name in ('fonts/Roboto-Regular.ttf', 'fonts/NotoSansCJK-Regular.ttc',
                     'etc/fonts.xml', 'etc/font_fallback.xml', 'etc/security/cacerts/a.0',
                     'apex/com.android.conscrypt/cacerts/a.1',
                     'system_ext/etc/init/wificond.rc', 'system_ext/bin/wificond',
                     'etc/classpaths/systemserverclasspath.pb', 'product/etc/selinux/mapping/32.cil',
                     'apex/com.example/etc/sysconfig/preinstalled-packages-example.xml'):
            path = self.root / name
            self.assertFalse(COMPACT['extra_data'](path, self.root, set()), name)
            self.assertTrue(COMPACT['extra_data'](path, self.root, set(), lean=True), name)
        for name in ('etc/security/cacerts-added/a.0', 'apex/com.other/cacerts/a.0',
                     'etc/classpaths/bootclasspath.pb', 'apex/com.android.art/apex_manifest.pb',
                     'apex/com.example/etc/classpaths/bootclasspath.pb', 'etc/aconfig/flag.map',
                     'apex/com.android.conscrypt/javalib/conscrypt.jar', 'etc/build.prop',
                     'framework/framework-res.apk', 'apex/com.android.i18n/etc/icu/icudt78l.dat'):
            self.assertFalse(COMPACT['extra_data'](self.root / name, self.root, set(), lean=True), name)

    def test_lean_drops_shell_commands_and_server_inputs_but_not_apis(self):
        for name in ('framework/am.jar', 'framework/tradeinmode.jar',
                     'apex/com.android.bt/etc/package.map', 'apex/com.android.bt/etc/sdkinfo.pb',
                     'apex/com.android.bt/apex_manifest.pb', 'etc/sysconfig/example.xml',
                     'system_ext/framework/oat/arm/example.vdex', 'product/overlay/example/o.apk'):
            path = self.root / name
            self.assertFalse(COMPACT['extra_data'](path, self.root, set()), name)
            self.assertTrue(COMPACT['extra_data'](path, self.root, set(), lean=True), name)
            self.assertFalse(COMPACT['extra_data'](path, self.root, {path}, lean=True), name)
        for name in ('framework/org.apache.http.legacy.jar', 'framework/android.test.base.jar',
                     'apex/com.android.runtime/apex_manifest.pb', 'etc/public.libraries.txt',
                     'product/app/webview/webview.apk', 'apex/com.android.media/etc/media_codecs.xml',
                     'system_ext/framework/androidx.window.extensions.jar', 'usr/hyphen-data/hyph-ru.hyb'):
            self.assertFalse(COMPACT['extra_data'](self.root / name, self.root, set(), lean=True), name)

    def test_lean_compat_rules_survive_before_and_after_staging(self):
        (self.root / 'pengudroid-runtime.json').write_text('{"data_only":true}')
        system = self.root / 'system'
        framework = system / 'etc/compatconfig/framework-platform-compat-config.xml'
        module = system / 'apex/com.android.example/etc/compatconfig/module.xml'
        extension = system / 'system_ext/etc/compatconfig/extension.xml'
        rules = {
            framework: {'id': '447093535', 'disabled': 'true', 'overridable': 'true'},
            module: {'id': '2', 'enableSinceTargetSdk': '35'},
            extension: {'id': '3', 'enableAfterTargetSdk': '29'},
        }
        for path, attributes in rules.items():
            path.parent.mkdir(parents=True)
            doc = ET.Element('config')
            ET.SubElement(doc, 'compat-change', attributes)
            ET.ElementTree(doc).write(path)
            self.assertFalse(COMPACT['extra_data'](path, system, set(), lean=True))
        self.assertEqual(COMPACT['merged_compat_sources'](system), set())
        LEAN['stage'](self.root)
        combined = framework.with_name('pengudroid.xml')
        self.assertCountEqual([e.attrib for e in ET.parse(combined).getroot()], rules.values())
        self.assertFalse(COMPACT['extra_data'](combined, system, set(), lean=True))
        self.assertEqual(COMPACT['merged_compat_sources'](system), set(rules))
        combined.write_text('<config/>')
        self.assertEqual(COMPACT['merged_compat_sources'](system), set())

    def test_lean_licenses_require_complete_verbatim_copies(self):
        folder = self.root / 'usr/hyphen-data'
        folder.mkdir(parents=True)
        source = folder / 'hyph-ru.lic.txt'
        source.write_bytes(b'license\r\ntext')
        self.assertEqual(COMPACT['merged_notices'](self.root), set())
        notice = folder / 'NOTICE.txt'
        notice.write_bytes(b'hyph-ru.lic.txt\nlicense\n\n')
        self.assertEqual(COMPACT['merged_notices'](self.root), set())
        notice.write_bytes(b'hyph-ru.lic.txt\nlicense\r\ntext\n\n')
        self.assertEqual(COMPACT['merged_notices'](self.root), {source})

    def test_prune_only_newly_empty_dirs_not_webview_or_observed_paths(self):
        runtime = self.root / 'runtime/android17-arm'
        prefix = 'runtime/android17-arm/system/'
        removed = {prefix + p for p in ('etc/init/test.rc', 'etc/used/test.rc',
                                         'product/etc/permissions/test.xml', 'etc/sub/one')}
        files = {name: self.root / name for name in removed | {prefix + 'etc/sub/two'}}
        dirs = COMPACT['empty_runtime_dirs'](self.root, runtime, files, removed, {prefix + 'etc/used'})
        self.assertEqual(dirs, {prefix + 'etc/init', prefix + 'product/etc',
                                prefix + 'product/etc/permissions'})

    def test_both_lean_manifests_preserve_framework_and_networking(self):
        for arch in ('arm64', 'armv7'):
            manifest = HERE.parent / f'rpm/aurora/android17-{arch}-minimal.files'
            files = {Path(p) for p in manifest.read_text().splitlines() if p.startswith('system/')}
            kept = {p for p in files if not COMPACT['extra_data'](p, Path('system'), set(), lean=True)}
            # The source tree still includes all notices and compatibility XML.
            self.assertLessEqual(len(kept), 330, arch)
            self.assertIn(Path('system/etc/compatconfig/framework-platform-compat-config.xml'), kept)
            for path in files:
                if path.name == 'bootclasspath.pb' or path.name in ('core-oj.jar', 'framework.jar',
                        'core-libart.jar', 'conscrypt.jar', 'framework-res.apk', 'build.prop'):
                    self.assertIn(path, kept)
                if 'cacerts' in path.parts or 'fonts' in path.parts:
                    self.assertNotIn(path, kept)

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
