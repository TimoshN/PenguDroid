#!/usr/bin/env python3
"""Stage a separately signed Java/resource provider and the matching ABI's DSOs.

The original GSI APK is never modified. The new APK has a different signer;
never use an Aurora RPM signing key for this. Android still verifies the APK.
"""
import argparse
import copy
import hashlib
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import zipfile


# Android 17 CP2A.260605.012, com.android.webview 145.0.7632.218.
PROVIDER_SHA256 = 'b4f76cb027b927cca44ed8ccda74e371458e9f9a1965230ad908d959d0fb484a'
LIBRARIES = ('libwebviewchromium.so', 'libcrashpad_handler_trampoline.so')
ABIS = {'arm64-v8a': (2, 183), 'armeabi-v7a': (1, 40)}


def repack(source, unsigned):
    """Keep the DEX, binary manifest, resources and Chromium assets unchanged."""
    names = source.namelist()
    native = {f'lib/{abi}/{name}' for abi in ABIS for name in LIBRARIES}
    if (len(names) != len(set(names)) or {n for n in names if n.startswith('lib/')} != native
            or not {'AndroidManifest.xml', 'classes.dex', 'resources.arsc'} <= set(names)):
        raise ValueError('unexpected provider APK contents')
    with zipfile.ZipFile(unsigned, 'w') as dest:
        for entry in source.infolist():
            if entry.filename in native:
                continue
            item = copy.copy(entry)
            item.extra = b''
            # Stored resources must remain mmap-able. Add a ZIP alignment extra
            # field, not padding inside the resource, before APK v2/v3 signing.
            if item.compress_type == zipfile.ZIP_STORED:
                offset = dest.fp.tell() + 30 + len(item.filename.encode('utf-8'))
                if offset % 4:
                    padding = (-(offset + 6)) % 4
                    item.extra = struct.pack('<HHH', 0xd935, 2 + padding, 4) + bytes(padding)
            dest.writestr(item, source.read(entry))


def verify_payload(source, signed):
    with zipfile.ZipFile(signed) as result, signed.open('rb') as raw:
        expected = [n for n in source.namelist() if not n.startswith('lib/')]
        if result.namelist() != expected:
            raise ValueError('unexpected signed APK entry list')
        for entry in result.infolist():
            name = entry.filename
            if entry.compress_type != source.getinfo(name).compress_type or result.read(entry) != source.read(name):
                raise ValueError(f'provider resource changed: {name}')
            if entry.compress_type == zipfile.ZIP_STORED:
                raw.seek(entry.header_offset + 26)
                if (entry.header_offset + 30 + sum(struct.unpack('<HH', raw.read(4)))) % 4:
                    raise ValueError(f'unaligned provider resource: {name}')


def stage(apk, out, abi, host, key, cert):
    if apk.resolve() == (out / 'webview.apk').resolve():
        raise ValueError('source and destination APK must differ')
    digest = hashlib.sha256()
    with apk.open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    if digest.hexdigest() != PROVIDER_SHA256:
        raise ValueError('unknown WebView build; check the GSI and provider before updating the pin')
    subprocess.run(['apksigner', 'verify', apk], check=True)
    (out / 'lib').mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out) as tmp, zipfile.ZipFile(apk) as source:
        work = Path(tmp)
        unsigned, signed = work / 'unsigned.apk', work / 'webview.apk'
        repack(source, unsigned)
        subprocess.run(['apksigner', 'sign', '--key', key, '--cert', cert,
                        '--v1-signing-enabled', 'false', '--v2-signing-enabled', 'true',
                        '--v3-signing-enabled', 'true', '--v4-signing-enabled', 'false',
                        '--out', signed, unsigned], check=True)
        subprocess.run(['apksigner', 'verify', '--verbose', '--print-certs', signed], check=True)
        verify_payload(source, signed)
        for name in LIBRARIES:
            raw = work / 'source.so'
            with source.open(f'lib/{abi}/{name}') as src, raw.open('wb') as dst:
                shutil.copyfileobj(src, dst, 1024 * 1024)
            subprocess.run([host, 'de-bionic', raw, work / name], check=True)
            with (work / name).open('rb') as stream:
                header = stream.read(20)
            if header[:4] != b'\x7fELF' or (header[4], int.from_bytes(header[18:20], 'little')) != ABIS[abi]:
                raise ValueError(f'wrong ABI for {name}')
        for name in LIBRARIES:
            (work / name).chmod(0o644)
            (work / name).replace(out / 'lib' / name)
        signed.chmod(0o444)
        signed.replace(out / 'webview.apk')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument('out', type=Path, help='template/webview staging directory')
    parser.add_argument('--abi', choices=ABIS, required=True)
    parser.add_argument('--host-bin', type=Path, required=True)
    parser.add_argument('--key', type=Path, required=True, help='dedicated Android PKCS#8 DER signing key')
    parser.add_argument('--cert', type=Path, required=True, help='matching X.509 certificate')
    args = parser.parse_args()
    stage(args.apk, args.out, args.abi, args.host_bin, args.key, args.cert)
