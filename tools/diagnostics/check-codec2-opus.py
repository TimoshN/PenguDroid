#!/usr/bin/env python3
"""Generate a mono Opus tone for the phone and check a native ARM32 C2 decode.

--make writes fixture.ogg for Codec2OpusDecodeProbe and fixture.packets for
run-codec2-create-qemu.sh. The native test uses the first 20 packets so that
it fits the probe's bounded queue and doesn't need Ogg end trimming.
"""
import argparse
from array import array
import math
from pathlib import Path
import struct
import subprocess
import sys


RATE = 48000
BLOCKS = 20
SAMPLES = 960  # 20 ms


def make(root, ffmpeg):
    root.mkdir(exist_ok=True, parents=True)
    ogg = root / 'fixture.ogg'
    subprocess.run([ffmpeg, '-v', 'error', '-y', '-f', 'lavfi', '-i',
                    'sine=frequency=997:sample_rate=48000:duration=1',
                    '-c:a', 'libopus', '-frame_duration', '20', str(ogg)], check=True)
    # Ogg lacing for this single-stream synthetic fixture only.
    data = ogg.read_bytes()
    packets, packet, pos = [], bytearray(), 0
    while pos < len(data):
        if data[pos:pos + 4] != b'OggS' or pos + 27 > len(data):
            raise ValueError('bad fixture page')
        start = pos + 27
        pos = start + data[start - 1]
        for size in data[start:pos]:
            packet.extend(data[pos:pos + size])
            pos += size
            if size < 255:
                packets.append(bytes(packet))
                packet.clear()
    if (pos != len(data) or packet or len(packets) != 53 or len(packets[0]) != 19
            or not packets[0].startswith(b'OpusHead\x01\x01')):
        raise ValueError('expected one second of mono Opus')
    skip = int.from_bytes(packets[0][10:12], 'little')
    delay = struct.pack('<Q', skip * 1_000_000_000 // RATE)
    preroll = struct.pack('<Q', 80_000_000)
    with (root / 'fixture.packets').open('wb') as out:
        for i, unit in enumerate([packets[0], delay, preroll] + packets[2:2 + BLOCKS]):
            pts = max(0, ((i - 3) * SAMPLES - skip) * 1_000_000 // RATE)
            out.write(struct.pack('<IQ', len(unit), pts) + unit)
    pcm = subprocess.check_output([ffmpeg, '-v', 'error', '-i', str(ogg), '-f', 's16le', '-'])
    (root / 'reference.pcm').write_bytes(pcm[:2 * (SAMPLES * BLOCKS - skip)])


def check(root, path):
    ref = array('h', (root / 'reference.pcm').read_bytes())
    actual = array('h', path.read_bytes())
    if sys.byteorder == 'big':
        ref.byteswap()
        actual.byteswap()
    if not ref or len(actual) != len(ref):
        raise ValueError(f'wrong PCM length: {len(actual)} vs {len(ref)}')
    noise = sum((x - y)**2 for x, y in zip(actual, ref))
    signal = sum(y*y for y in ref)
    if not signal or noise * 1000 > signal:
        raise ValueError('decoded PCM does not match the reference tone')
    print(f'{len(actual)} mono samples, peak={max(map(abs, actual))}, '
          f'relative RMS error={math.sqrt(noise / signal):.6f}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('fixture_dir', type=Path)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument('--make', action='store_true')
    action.add_argument('--check', type=Path, metavar='DECODED_PCM')
    parser.add_argument('--ffmpeg', default='ffmpeg')
    args = parser.parse_args()
    if args.make:
        make(args.fixture_dir, args.ffmpeg)
    else:
        check(args.fixture_dir, args.check)
