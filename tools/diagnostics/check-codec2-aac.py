#!/usr/bin/env python3
"""Generate and validate the native Codec2 raw AAC data-path fixture.

Input starts with MPEG-4 AudioSpecificConfig, then one access unit per work.
Output is interleaved S16 PCM. Compare stereo signals with an independent
FFmpeg decode; decoder priming and quantization can differ.
"""
import argparse
from array import array
import json
import math
from pathlib import Path
import struct
import subprocess
import sys


RATE = 48000
CHANNELS = 2
SAMPLES = 1024


def make(root, ffmpeg):
    root.mkdir(exist_ok=True, parents=True)
    audio = root / 'fixture.aac'
    subprocess.run([ffmpeg, '-v', 'error', '-y', '-f', 'lavfi', '-i',
                    'aevalsrc=0.3*sin(2*PI*(370*t+590*t*t))|'
                    '0.25*sin(2*PI*(210*t+470*t*t)):s=48000:d=0.45',
                    '-c:a', 'aac', '-b:a', '160k', '-f', 'adts', str(audio)], check=True)
    subprocess.run([ffmpeg, '-v', 'error', '-y', '-i', str(audio), '-c:a', 'pcm_s16le',
                    '-f', 's16le', str(root / 'reference.pcm')], check=True)
    data = audio.read_bytes()
    offset = 0
    packets = []
    config = None
    while offset < len(data):
        # Fixture encoder emits a single AAC-LC raw block with no CRC per ADTS frame.
        head = data[offset:offset + 7]
        if len(head) != 7 or head[0] != 255 or head[1] != 241 or head[6] & 3:
            raise ValueError(f'not an AAC-LC ADTS fixture at byte {offset}')
        object_type = (head[2] >> 6) + 1
        rate_index = (head[2] >> 2) & 15
        channels = ((head[2] & 1) << 2) | (head[3] >> 6)
        size = ((head[3] & 3) << 11) | (head[4] << 3) | (head[5] >> 5)
        if ((object_type, rate_index, channels) != (2, 3, CHANNELS)
                or size <= 7 or offset + size > len(data)):
            raise ValueError(f'unexpected ADTS header at byte {offset}')
        config = struct.pack('>H', (object_type << 11) | (rate_index << 7) | (channels << 3))
        packets.append(data[offset + 7:offset + size])
        offset += size
    if config is None or not 1 <= len(packets) <= 31:
        raise ValueError(f'unexpected AAC fixture length: {len(packets)}')
    with (root / 'fixture.packets').open('wb') as out:
        for packet, pts in [(config, 0), *((unit, round(i * SAMPLES * 1_000_000 / RATE))
                                           for i, unit in enumerate(packets))]:
            out.write(struct.pack('<IQ', len(packet), pts) + packet)
    (root / 'fixture.json').write_text(json.dumps({'rate': RATE, 'channels': CHANNELS,
                                                  'blocks': len(packets)}) + '\n')


def pcm(path):
    samples = array('h', path.read_bytes())
    if sys.byteorder == 'big':
        samples.byteswap()
    return samples


def correlation(a, b):
    dot = sum(x * y for x, y in zip(a, b))
    energy = sum(x*x for x in a) * sum(y*y for y in b)
    return dot / math.sqrt(energy) if energy else 0.0


def check(root, path):
    info = json.loads((root / 'fixture.json').read_text())
    expected_size = info['blocks'] * CHANNELS * SAMPLES
    actual, reference = pcm(path), pcm(root / 'reference.pcm')
    if len(actual) != expected_size or len(reference) != expected_size:
        raise ValueError(f'wrong PCM length actual={len(actual)} reference={len(reference)} '
                         f'expected={expected_size} interleaved samples')
    # Align in samples (not bytes); compare the middle section independently
    # in both channels, so repeated, swapped, or silent samples fail.
    start, stop, max_delay = 4096, info['blocks'] * SAMPLES - 4096, 2048
    mid = [actual[start*2+c:stop*2:2] for c in range(CHANNELS)]

    def scores(delay, skip=8):
        return [correlation(mid[c][::skip], reference[(start+delay)*2+c:(stop+delay)*2:2*skip])
                for c in range(CHANNELS)]

    coarse = max(range(-max_delay, max_delay+1, 8), key=lambda d: min(scores(d)))
    delay = max(range(coarse-7, coarse+8), key=lambda d: min(scores(d, 1)))
    ratios = scores(delay, 1)
    print(f'{info["blocks"]} PCM blocks at {RATE} Hz, stereo; alignment={delay} samples; '
          f'correlation left/right={ratios[0]:.5f}/{ratios[1]:.5f}')
    if min(ratios) < 0.98:
        raise ValueError('decoded PCM does not match the FFmpeg reference signals')


def main():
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


if __name__ == '__main__':
    main()
