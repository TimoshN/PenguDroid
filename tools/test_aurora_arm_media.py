"""ARM32 build-host checks. No target device or Android source tree required."""
import importlib.util
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


media = load('stage-aurora-codec2-armv7')
gles = load('build-aurora-gles-forwarder')
CC = 'arm-linux-gnueabihf-gcc'
FACTORIES = 'void CreateCodec2Factory(void) {} void DestroyCodec2Factory(void) {}'
STORE = '''
void pengudroid_codec2_arm32_store(void) {}
void pengudroid_codec2_arm32_allocate(void) {}
void pengudroid_codec2_arm32_import(void) {}
const char aac[] = "PENGUDROID_CODEC2_AAC";
'''


@unittest.skipUnless(shutil.which(CC), 'requires ARM cross compiler')
class ArmMedia(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.src = Path(work.name)
        self.dst = self.src / 'lib'
        self.host = self.src / 'host'
        # Inputs are already glibc ARM DSOs; stand in only for the transform.
        self.host.write_text('#!/bin/sh\n[ "$1" = de-bionic ] && cp "$2" "$3"\n')
        self.host.chmod(0o755)

    def library(self, name, source):
        subprocess.run([CC, '-nostdlib', '-shared', '-fPIC', '-x', 'c', '-', '-o', self.src / name],
                       input=source, text=True, check=True)

    def test_playback_and_recording_are_independent(self):
        self.library(media.STORE, STORE)
        self.library(media.AVC, FACTORIES + ' void pengudroid_avc_armv7_bridge_v1(void) {}')
        for name in (media.COMMON, *media.AAC):
            self.library(name, FACTORIES)
        self.assertEqual(media.stage(self.src, self.dst, self.host), 'playback')
        with self.assertRaises(ValueError):
            media.stage(self.src, self.dst, self.host, require_video=True)
        self.library(media.OPUS, FACTORIES)
        with self.assertRaisesRegex(ValueError, 'updated ARM32 store'):
            media.stage(self.src, self.dst, self.host)
        self.library(media.STORE, STORE + 'int pengudroid_codec2_arm32_recording_ready(void) {return 0;}')
        self.assertEqual(media.stage(self.src, self.dst, self.host), 'playback')
        self.assertTrue((self.dst / media.OPUS).exists())
        self.library(media.ENCODERS[0], FACTORIES)
        with self.assertRaises(FileNotFoundError):
            media.stage(self.src, self.dst, self.host)
        self.assertFalse((self.dst / media.ENCODERS[0]).exists())
        self.library(media.ENCODERS[1], FACTORIES)
        self.assertEqual(media.stage(self.src, self.dst, self.host, require_video=True), 'recording')
        self.assertTrue((self.dst / media.OPUS).exists())
        self.library(media.AVC, FACTORIES)
        with self.assertRaisesRegex(ValueError, 'avc_armv7_bridge'):
            media.stage(self.src, self.dst, self.host)

    def test_extra_decoders_require_store_support_and_do_not_enable_recording(self):
        store = STORE + 'int pengudroid_codec2_arm32_recording_ready(void) {return 0;}'
        self.library(media.STORE, store)
        self.library(media.AVC, FACTORIES + ' void pengudroid_avc_armv7_bridge_v1(void) {}')
        for name in (media.COMMON, *media.AAC, *media.EXTRA):
            self.library(name, FACTORIES)
        with self.assertRaisesRegex(ValueError, 'cannot register'):
            media.stage(self.src, self.dst, self.host)
        self.library(media.STORE, store + ''.join(
            f'const char plugin{i}[] = "{name}";' for i, name in enumerate(media.EXTRA)))
        self.assertEqual(media.stage(self.src, self.dst, self.host), 'playback')
        for name in media.EXTRA:
            self.assertTrue((self.dst / name).is_file())
            (self.src / name).unlink()
        self.assertEqual(media.stage(self.src, self.dst, self.host), 'playback')
        self.assertFalse(any((self.dst / name).exists() for name in media.EXTRA))

    def test_gles_facade_is_loadable_by_hard_float_loader(self):
        functions = 'void glGetString(void) {} void glDrawArrays(void) {} void glBindFramebuffer(void) {}'
        self.library('libEGL.so', functions)
        self.library('libGLESv2.so', functions)
        facade = self.src / 'libGLESv2.so'
        subprocess.run(['python3', gles.__file__, '--cc', CC, facade, self.src / 'libEGL.so', facade], check=True)
        self.assertIn(b'PENGUDROID_ARMV7_GLES_FORWARDER_1\0', facade.read_bytes())
        headers = subprocess.check_output(['readelf', '-h', '-d', facade], text=True)
        self.assertIn('hard-float ABI', headers)
        self.assertIn('[libEGL.so]', headers)
        with self.assertRaisesRegex(ValueError, 'glClearColor'):
            gles.arm_facade(['glClearColor'], self.src / 'libEGL.so')


if __name__ == '__main__':
    unittest.main()
