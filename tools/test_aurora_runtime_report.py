"""Exercise the read-only library audit independently of any app or device."""
import csv
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import zipfile


REPORT = Path(__file__).parent / 'diagnostics/aurora-runtime-report.py'


class RuntimeReportTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.package = 'org.example.CameraTest'
        self.trace = self.root / 'start.json'
        self.trace.write_text(json.dumps(dict(package=self.package, version='1',
                                              mapped=['data/lib/libart.so'], read=[],
                                              open=['data/lib/libaudio_test.so'], executable=[])))

    def stage(self, data, abi):
        (data / 'lib').mkdir(parents=True)
        for stem in ('art', 'audio_test', 'audio_spare', 'public_api', 'optional', 'unrelated'):
            (data / 'lib' / f'lib{stem}.so').touch()
        public = data / f'runtime/android17-{abi}/system/etc/public.libraries.txt'
        public.parent.mkdir(parents=True)
        public.write_text('libpublic_api.so nopreload # public API\n')
        (data / 'apps').mkdir()
        with zipfile.ZipFile(data / 'apps/arbitrary.apk', 'w') as archive:
            archive.writestr('classes2.dex', b'\x08optional\0')
            archive.writestr('assets/example', b'\x09unrelated\0')

    def test_policy_is_not_observation(self):
        for abi, folder in [('arm', 'data'), ('arm64', 'share/' + self.package)]:
            with self.subTest(abi=abi):
                prefix = self.root / abi
                data = prefix / folder
                self.stage(data, abi)
                (prefix / 'bin').mkdir()
                (prefix / 'bin' / self.package).touch()
                result = subprocess.run([sys.executable, REPORT, data, self.trace],
                                        text=True, capture_output=True, check=True)
                rows = {r['path']: r for r in csv.DictReader(result.stdout.splitlines(), delimiter='\t')}
                self.assertEqual(rows['lib/libaudio_test.so']['evidence'], 'observed')
                self.assertEqual(rows['lib/libaudio_spare.so']['decision'], 'protected')
                self.assertEqual(rows['lib/libaudio_spare.so']['evidence'], 'unconfirmed')
                self.assertEqual(rows['lib/libpublic_api.so']['evidence'], 'baseline')
                self.assertEqual(rows['lib/liboptional.so']['evidence'], 'dex-name:apps/arbitrary.apk!classes2.dex')
                self.assertEqual(rows['lib/libunrelated.so']['decision'], 'review')

    def test_reject_other_package(self):
        data = self.root / 'data'
        self.stage(data, 'arm')
        (self.root / 'bin').mkdir()
        (self.root / 'bin/org.example.Other').touch()
        result = subprocess.run([sys.executable, REPORT, data, self.trace], text=True, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('not a org.example.Other ART session', result.stderr)


if __name__ == '__main__':
    unittest.main()
