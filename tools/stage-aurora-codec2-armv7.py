#!/usr/bin/env python3
"""Validate and stage the API-37 ARM32 player, optionally with recording and Opus."""
import argparse
from pathlib import Path
import subprocess
import tempfile


STORE = 'libcodec2_hidl@1.0.so'
COMMON = 'libcodec2_soft_common.so'
AVC = 'libcodec2_soft_avcdec.so'
AAC = ('libcodec2_soft_aacdec.so', 'libFraunhoferAAC.so')
ENCODERS = ('libcodec2_soft_avcenc.so', 'libcodec2_soft_aacenc.so')
OPUS = 'libcodec2_soft_opusdec.so'
EXTRA = tuple(f'libcodec2_soft_{name}.so' for name in (
    'mp3dec', 'vorbisdec', 'flacdec', 'hevcdec', 'vp8dec', 'vp9dec', 'av1dec_dav1d'))


def check_library(path, required=()):
    with path.open('rb') as stream:
        header = stream.read(20)
    if header[:6] != b'\x7fELF\x01\x01' or header[16:20] != b'\x03\x00\x28\x00':
        raise ValueError(f'not an ELF32 ARM shared library: {path}')
    exports = subprocess.check_output(['readelf', '--dyn-syms', '--wide', path], text=True)
    names = {fields[7].split('@')[0] for line in exports.splitlines()
             if len(fields := line.split()) >= 8 and fields[3] == 'FUNC'
             and fields[4] in ('GLOBAL', 'WEAK') and fields[6] != 'UND'}
    if path.name.startswith('libcodec2_soft_') and path.name != COMMON:
        required = (*required, 'CreateCodec2Factory', 'DestroyCodec2Factory')
    for name in required:
        if name not in names:
            raise ValueError(f'{path} does not export {name}')
    return names


def stage(src, dst, host, require_video=False, allow_avc_only=False):
    exports = check_library(src / STORE, ['pengudroid_codec2_arm32_' + suffix
                                          for suffix in ('store', 'allocate', 'import')])
    check_library(src / AVC, ['pengudroid_avc_armv7_bridge_v1'])
    names = [STORE, AVC, COMMON]
    audio = not allow_avc_only or require_video or any((src / name).exists() for name in AAC)
    if audio:
        names.extend(AAC)
        if b'PENGUDROID_CODEC2_AAC\0' not in (src / STORE).read_bytes()[:128 * 1024]:
            raise ValueError('ARM32 store does not support AAC')
    video = require_video or any((src / name).exists() for name in ENCODERS)
    opus = (src / OPUS).exists()
    extra = [name for name in EXTRA if (src / name).exists()]
    if video or opus or extra:
        if not audio or 'pengudroid_codec2_arm32_recording_ready' not in exports:
            raise ValueError('additional components require the updated ARM32 store and AAC')
        if extra:
            store = (src / STORE).read_bytes()
            for name in extra:
                if name.encode() + b'\0' not in store:
                    raise ValueError(f'ARM32 store cannot register {name}')
            names.extend(extra)
        if video:
            names.extend(ENCODERS)
        if opus:
            names.append(OPUS)
            if (src / 'libopus.so').exists():
                names.append('libopus.so')
    dst.mkdir(parents=True, exist_ok=True)
    # Validate the entire set before replacing anything, including when
    # rechecking a --pack-only tree. Never copy arbitrary files from src.
    with tempfile.TemporaryDirectory(dir=dst) as work:
        for name in names:
            original = src / name
            if name == COMMON and not original.exists():
                original = dst / name
            check_library(original)
            output = Path(work) / name
            subprocess.run([host, 'de-bionic', original, output], check=True, stdout=subprocess.DEVNULL)
            output.chmod(0o644)
        for name in names:
            (Path(work) / name).replace(dst / name)
        for name in (*ENCODERS, OPUS, *EXTRA, *AAC):
            if name not in names:
                (dst / name).unlink(missing_ok=True)
    return 'recording' if video else ('playback' if audio else 'avc-only')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    parser.add_argument('destination', type=Path)
    parser.add_argument('--host-bin', type=Path, required=True)
    parser.add_argument('--require-video', action='store_true')
    parser.add_argument('--allow-avc-only', action='store_true', help='diagnostic Qt host only')
    args = parser.parse_args()
    try:
        print(stage(args.source, args.destination, args.host_bin, args.require_video, args.allow_avc_only))
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        parser.error(str(exc))


if __name__ == '__main__':
    main()
