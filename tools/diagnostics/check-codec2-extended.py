#!/usr/bin/env python3
"""Exercise the seven optional ARMv7 decoders and two encoders using synthetic data.

Usage: check-codec2-extended.py SDK LIBDIR SHIM BUILD GSI_SYSTEM OUT
Arguments are the same as run-codec2-create-qemu.sh. Requires FFmpeg with
libmp3lame, libvorbis, x265, libvpx and libaom; put ffmpeg and ffprobe on PATH.
"""
from array import array
import json
import math
import os
from pathlib import Path
import struct
import subprocess
import sys


def ff(*args):
    subprocess.run(['ffmpeg', '-v', 'error', '-y', *args], check=True)


def packets(path):
    report = subprocess.check_output(['ffprobe', '-v', 'error', '-show_packets',
                                      '-show_entries', 'packet=pos,size', '-of', 'json', path])
    data = path.read_bytes()
    for item in json.loads(report)['packets']:
        start, size = int(item['pos']), int(item['size'])
        yield data[start:start + size]


def ogg_packets(data):
    pos, packet = 0, bytearray()
    while pos < len(data):
        if data[pos:pos+4] != b'OggS':
            raise ValueError('invalid generated Ogg page')
        start = pos + 27
        pos = start + data[start-1]
        for size in data[start:pos]:
            packet.extend(data[pos:pos+size])
            pos += size
            if size < 255:
                yield bytes(packet)
                packet.clear()


def audio_fixture(root, codec, encoder):
    path = root / ('tone.ogg' if codec == 'vorbis' else 'tone.' + codec)
    opts = ['-write_xing', '0'] if codec == 'mp3' else []
    ff('-f', 'lavfi', '-i', 'sine=frequency=997:sample_rate=48000:duration=0.25',
       '-c:a', encoder, *opts, path)
    ff('-i', path, '-f', 's16le', root / 'ref')
    if codec == 'mp3':
        return [(p, max(0, i * 1152 - 529) * 1000000 // 48000) for i, p in enumerate(packets(path))]
    if codec == 'flac':
        info = bytearray(path.read_bytes()[:42])
        info[4] |= 128  # STREAMINFO is the only metadata block sent to C2
        return [(info, 0)] + [(p, i * 96000) for i, p in enumerate(packets(path))]
    # MediaCodec receives identification and setup but not the comment.
    # A signed page sample count of -1 indicates no end trimming.
    parts = list(ogg_packets(path.read_bytes()))
    return [(parts[0], 0), (parts[2], 0)] + [
        (p + struct.pack('<i', -1), i * 20000) for i, p in enumerate(parts[3:])]


def video_fixture(root, codec, encoder):
    path = root / ('video.hevc' if codec == 'hevc' else 'video.ivf')
    opts = (['-x265-params', 'bframes=0:pools=1:log-level=error'] if codec == 'hevc'
            else ['-cpu-used', '6', '-lag-in-frames', '0'])
    ff('-f', 'lavfi', '-i', 'testsrc2=size=160x96:rate=5', '-frames:v', '5',
       '-pix_fmt', 'yuv420p', '-c:v', encoder, *opts, path)
    ff('-i', path, '-pix_fmt', 'yuv420p', '-f', 'rawvideo', root / 'ref')
    if codec == 'hevc':
        units = list(packets(path))
    else:
        data, pos, units = path.read_bytes(), 32, []
        while pos < len(data):
            size = struct.unpack_from('<I', data, pos)[0]
            pos += 12
            units.append(data[pos:pos+size])
            pos += size
    if len(units) != 5:
        raise ValueError('expected five video frames')
    return [(p, i * 200000) for i, p in enumerate(units)]


def compare(root, codec):
    actual, ref = ((root / name).read_bytes() for name in ('actual', 'ref'))
    if not ref or len(actual) != len(ref):
        raise ValueError(f'{codec}: output size {len(actual)}, reference {len(ref)}')
    if codec not in ('mp3', 'vorbis'):
        if actual != ref:
            raise ValueError(f'{codec}: mismatch with reference')
        return
    a, b = array('h', actual), array('h', ref)
    if sys.byteorder == 'big':
        a.byteswap()
        b.byteswap()
    if codec == 'mp3':
        a, b = a[:-529], b[529:]  # PacketVideo compensates decoder delay
    energy = sum(x*x for x in a) * sum(y*y for y in b)
    if not energy or sum(x*y for x, y in zip(a, b)) / math.sqrt(energy) < 0.99:
        raise ValueError(f'{codec}: decoded waveform differs from reference')


def main(sdk, libs, shim, build, system, directory):
    base = Path(directory).resolve()
    probe = Path(__file__).with_name('run-codec2-create-qemu.sh')
    env = {k: v for k, v in os.environ.items() if not k.startswith('PENGUDROID_CODEC2_')}
    env.update(PENGUDROID_CODEC2_ARM32='1', PENGUDROID_CODEC2_AAC='1',
               PENGUDROID_ART_LIBS=str(Path(libs).resolve()))

    def run(root, component, **options):
        with (root / 'probe.log').open('w') as log:
            subprocess.run(['bash', probe, sdk, libs, shim, build, system, root, 'c2.android.' + component],
                           env={**env, **options}, check=True, stdout=log, stderr=subprocess.STDOUT)

    audio = {'mp3': 'libmp3lame', 'flac': 'flac', 'vorbis': 'libvorbis'}
    video = {'hevc': 'libx265', 'vp8': 'libvpx', 'vp9': 'libvpx-vp9', 'av1-dav1d': 'libaom-av1'}
    for codec, encoder in {**audio, **video}.items():
        root = base / codec
        root.mkdir(exist_ok=True, parents=True)
        make = audio_fixture if codec in audio else video_fixture
        with (root / 'fixture.packets').open('wb') as f:
            for unit, pts in make(root, codec, encoder):
                f.write(struct.pack('<IQ', len(unit), pts) + unit)
        run(root, codec + '.decoder', PENGUDROID_CODEC2_PROBE_INPUT=root / 'fixture.packets',
            PENGUDROID_CODEC2_PROBE_OUTPUT=root / 'actual')
        compare(root, codec)
        print(codec, 'decode OK')

    for codec, fmt in [('aac', 'aac'), ('avc', 'h264')]:
        root = base / codec
        root.mkdir(exist_ok=True, parents=True)
        encoded = root / ('encoded.' + fmt)
        run(root, codec + '.encoder', PENGUDROID_CODEC2_ENCODE_OUTPUT=encoded)
        if codec == 'avc':
            ff('-i', encoded, '-f', 'framemd5', root / 'frames')
            frames = [line.split(',')[-1] for line in (root / 'frames').read_text().splitlines()
                      if not line.startswith('#')]
            if len(set(frames)) != 12:
                raise ValueError('expected 12 distinct AVC frames')
        else:
            ff('-i', encoded, '-f', 's16le', root / 'pcm')
            pcm = array('h', (root / 'pcm').read_bytes())
            if len(pcm) < 12 * 1024 or max(map(abs, pcm)) < 1000:
                raise ValueError('missing or silent AAC output')
        print(codec, 'encode OK')


if __name__ == '__main__':
    main(*sys.argv[1:])
