import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from aurora_platform_sonames import prepare


class PlatformSonamesTest(unittest.TestCase):
    def check_libraries(self, cc):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)

            def compile_library(name, source, *dependencies):
                subprocess.run([cc, '-shared', '-nostdlib', '-fPIC', '-x', 'c', '-',
                                '-Wl,-soname,' + name, '-Wl,--no-as-needed', '-L', work,
                                *dependencies, '-o', str(root / name)],
                               input=source, text=True, check=True)

            def tags(name):
                return subprocess.check_output(['readelf', '-dW', root / name], text=True,
                                               env=dict(os.environ, LC_ALL='C'))

            compile_library('libcrypto.so', 'int provider(void) { return 1; }')
            compile_library('libssl.so', 'extern int provider(void); int use(void) { return provider(); }',
                            '-lcrypto')
            compile_library('libconsumer.so', 'void call(void) {}', '-lcrypto', '-lssl')
            compile_library('libother.so', 'const char *name = "libcrypto.so";')
            literal = (root / 'libother.so').read_bytes()
            prepare(root)
            self.assertIn('[pdtcrypto.so]', tags('pdtcrypto.so'))
            self.assertIn('[pdtssl.so]', tags('pdtssl.so'))
            self.assertIn('[pdtcrypto.so]', tags('pdtssl.so'))
            self.assertIn('[pdtcrypto.so]', tags('libconsumer.so'))
            self.assertIn('[pdtssl.so]', tags('libconsumer.so'))
            self.assertNotIn('[libcrypto.so]', tags('libconsumer.so'))
            self.assertEqual((root / 'libother.so').read_bytes(), literal)

    def test_native(self):
        self.check_libraries('cc')

    @unittest.skipUnless(shutil.which('arm-linux-gnueabihf-gcc'), 'no ARMv7 compiler')
    def test_arm(self):
        self.check_libraries('arm-linux-gnueabihf-gcc')

    @unittest.skipUnless(shutil.which('aarch64-linux-gnu-gcc'), 'no AArch64 compiler')
    def test_arm64(self):
        self.check_libraries('aarch64-linux-gnu-gcc')


if __name__ == '__main__':
    unittest.main()
