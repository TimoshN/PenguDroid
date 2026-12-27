"""Compiler compatibility tests. Set PENGUDROID_GSI_ROOT to test both Android loaders."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from aurora_dex2oat_compat import adapt_bionic


class CompilerCompatibility(unittest.TestCase):
    def test_unknown_bionic_is_not_modified(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'libc.so'
            path.write_bytes(b'unknown')
            for isa in ('arm', 'arm64'):
                with self.assertRaisesRegex(ValueError, 'unsupported Android'):
                    adapt_bionic(path, isa)
                self.assertEqual(path.read_bytes(), b'unknown')

    def test_getentropy_limits_and_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / 'entropy-test'
            source = Path(__file__).parent / 'art/dex2oat-entropy.c'
            subprocess.run(['cc', '-std=c11', '-ffreestanding', '-o', binary, source, '-x', 'c', '-'],
                           check=True, text=True, input=r'''
#include <assert.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
void arc4random_buf(void *, size_t);
unsigned int arc4random(void);
static unsigned calls;
int getentropy(void *p, size_t n) {
    assert(n > 0 && n <= 256);
    if (++calls == 5) return -1;
    memset(p, calls, n);
    return 0;
}
void abort(void) { _Exit(calls == 5 ? 0 : 1); }
int main(void) {
    unsigned char buf[514] = {0};
    arc4random_buf(NULL, 0);
    arc4random_buf(buf, 513);
    for (unsigned i = 0; i < 513; ++i) assert(buf[i] == 1 + i / 256);
    assert(buf[513] == 0 && arc4random() == 0x04040404);
    arc4random_buf(buf, 1); /* entropy failure must abort, never return */
    return 1;
}
''')
            subprocess.run([binary], check=True)

    @unittest.skipUnless(os.environ.get('PENGUDROID_GSI_ROOT'), 'requires the multilib GSI')
    def test_android17_loaders(self):
        system = Path(os.environ['PENGUDROID_GSI_ROOT']) / 'system'
        for isa, suffix, qemu in [('arm', '', 'arm'), ('arm64', '64', 'aarch64')]:
            with self.subTest(isa=isa), tempfile.TemporaryDirectory() as directory:
                staged = Path(directory) / 'ld-android.so'
                shutil.copy(system / 'bin' / ('linker' + suffix), staged)
                command = ['unshare', '-rmpf', '--mount-proc', f'qemu-{qemu}-static', '-strace', staged, '--help']
                original = subprocess.run(command, capture_output=True, check=True)
                # QEMU 6 prints raw arguments, QEMU 8 decodes the advice.
                wipe = rb'madvise\([^,]+,[^,]+,(?:18|MADV_WIPEONFORK)[,)]'
                self.assertRegex(original.stderr, wipe)
                # --help exits before ARM32's personality setup. --list
                # reaches it and does not run any application code.
                libs = 'lib64' if suffix else 'lib'
                libdir = system / 'apex/com.android.runtime' / libs / 'bionic'
                listing = command[:-2] + ['-E', f'LD_LIBRARY_PATH={libdir}', staged,
                                          '--list', libdir / 'libm.so']
                baseline = subprocess.run(listing, capture_output=True)
                if isa == 'arm':
                    self.assertIn(b' personality(', baseline.stderr)
                adapt_bionic(staged, isa)
                listed = subprocess.run(listing, capture_output=True, check=True)
                self.assertNotIn(b' personality(', listed.stderr)
                self.assertIn(b'libc.so', listed.stdout)
                result = subprocess.run(command, capture_output=True, check=True)
                self.assertNotRegex(result.stderr, wipe)
                self.assertIn(b'getrandom(', result.stderr)
                self.assertEqual(result.stdout, original.stdout)


if __name__ == '__main__':
    unittest.main()
