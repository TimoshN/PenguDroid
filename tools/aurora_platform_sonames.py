#!/usr/bin/env python3
"""Give the packaged framework's private BoringSSL pair distinct ELF identities.

The host loader has one namespace. If Conscrypt loads libcrypto.so first, glibc
will otherwise reuse it for an APK's OpenSSL DT_NEEDED, even if the APK ships
its own copy. Only operate on the build host's prepared framework, never APKs.
"""
import argparse
import os
from pathlib import Path
import re
import subprocess


PRIVATE = {'libcrypto.so': 'pdtcrypto.so', 'libssl.so': 'pdtssl.so'}


def prepare(directory):
    for name, private in PRIVATE.items():
        if not (directory / name).is_file() or (directory / private).exists():
            raise ValueError(f'expected an unmodified platform provider for {name}')
    for path in directory.glob('*.so'):
        data = path.read_bytes()
        if path.name not in PRIVATE and not any(name.encode() + b'\0' in data for name in PRIVATE):
            continue
        elf = subprocess.check_output(['readelf', '-SdW', path], text=True,
                                      env=dict(os.environ, LC_ALL='C'))
        tags = re.findall(r'\((NEEDED|SONAME)\).*?\[(.*?)\]', elf)
        if path.name in PRIVATE and ('SONAME', path.name) not in tags:
            raise ValueError(f'{path}: unexpected platform SONAME')
        names = {name for _, name in tags if name in PRIVATE}
        if not names:
            continue
        # readelf decodes the target's ELF32/ELF64 section headers. Only edit
        # unambiguous loader names in .dynstr, never literal dlopen strings.
        table = re.search(r'\]\s+\.dynstr\s+STRTAB\s+\w+\s+(\w+)\s+(\w+)\s', elf)
        if not table:
            raise ValueError(f'{path}: missing dynamic string table')
        start, size = (int(value, 16) for value in table.groups())
        strings = data[start:start + size]
        for name in names:
            old = name.encode() + b'\0'
            new = PRIVATE[name].encode() + b'\0'
            if len(old) != len(new) or strings.count(old) != 1:
                raise ValueError(f'{path}: ambiguous platform dependency {name}')
            strings = strings.replace(old, new)
        path.write_bytes(data[:start] + strings + data[start + size:])
    for name, private in PRIVATE.items():
        (directory / name).rename(directory / private)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    prepare(parser.parse_args().directory)
