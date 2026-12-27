#!/usr/bin/env python3
"""Install the native Android compiler in Packager, never in the guest template."""
import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess

from aurora_art import boot_jars
from aurora_dex2oat_compat import adapt_bionic


def stage(system, isa, runtime, host, dest):
    bits, lib, loader, machine = {
        'arm': ('32', 'lib', 'linker', 40),
        'arm64': ('64', 'lib64', 'linker64', 183),
    }[isa]
    art = system / 'apex/com.android.art'
    search = [system / lib, art / lib, system / 'apex/com.android.runtime' / lib / 'bionic',
              system / 'apex/com.android.os.statsd' / lib]
    (dest / 'lib').mkdir(parents=True)

    def install(source, target, executable=False):
        with source.open('rb') as stream:
            header = stream.read(20)
        if (header[:6] != (b'\x7fELF\x01\x01' if isa == 'arm' else b'\x7fELF\x02\x01')
                or int.from_bytes(header[18:20], 'little') != machine):
            raise ValueError(f'not an {isa} ELF: {source}')
        shutil.copyfile(source, target)
        target.chmod(0o755 if executable else 0o644)

    # The static PIE linker is itself the executable (SONAME ld-android.so).
    # Its private Bionic libraries must NOT undergo the guest de-bionic pass.
    install(system / 'bin' / loader, dest / 'ld-android.so', executable=True)
    compiler = art / 'bin' / ('dex2oat' + bits)
    install(compiler, dest / 'dex2oat')
    # libartpalette opens its platform implementation by name at startup.
    palette = system / lib / 'libartpalette-system.so'
    install(palette, dest / 'lib' / palette.name)
    pending = [compiler, palette]
    while pending:
        dynamic = subprocess.check_output(['readelf', '-dW', pending.pop()], text=True,
                                          env={**os.environ, 'LC_ALL': 'C'})
        for name in re.findall(r'\(NEEDED\).*?\[([^]/]+)\]', dynamic):
            target = dest / 'lib' / name
            if name == 'ld-android.so' or target.exists():
                continue
            source = next((d / name for d in search if (d / name).is_file()), None)
            if not source:
                raise ValueError(f'missing {isa} dex2oat dependency: {name}')
            install(source, target)
            pending.append(source)

    # Android 17's cached arc4random requires MADV_WIPEONFORK (Linux 4.14+).
    # Never modify the source GSI or the libraries packed for guest apps.
    adapt_bionic(dest / 'ld-android.so', isa)
    adapt_bionic(dest / 'lib/libc.so', isa)

    # Preserve the launcher's order. Only paths are duplicated, not the JARs.
    jars = boot_jars(host, runtime.resolve())
    (dest / 'boot.txt').write_text(''.join(f'{jar.relative_to(runtime.resolve())}\n' for jar in jars))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('system', type=Path)
    parser.add_argument('isa', choices=['arm', 'arm64'])
    parser.add_argument('runtime', type=Path)
    parser.add_argument('host', type=Path)
    parser.add_argument('dest', type=Path)
    stage(**vars(parser.parse_args()))
