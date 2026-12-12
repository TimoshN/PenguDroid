#!/usr/bin/env python3
"""Make a private five-frame 160x96 H.264 fixture and FFmpeg I420 reference."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('out', type=Path)
parser.add_argument('--ffmpeg', default='/usr/bin/ffmpeg')
args = parser.parse_args()
args.out.mkdir(parents=True, exist_ok=True)
stream = args.out / 'fixture.h264'
packets = args.out / 'fixture.packets'
reference = args.out / 'reference.i420'
command = [args.ffmpeg, '-hide_banner', '-loglevel', 'error', '-y',
           '-f', 'lavfi', '-i', 'testsrc2=size=160x96:rate=5', '-frames:v', '5',
           '-c:v', 'libx264', '-bf', '0', '-pix_fmt', 'yuv420p',
           '-x264-params', 'aud=1:repeat-headers=1:keyint=5', '-f', 'h264', str(stream)]
subprocess.run(command, check=True)
subprocess.run([args.ffmpeg, '-hide_banner', '-loglevel', 'error', '-y',
                '-i', str(stream), '-pix_fmt', 'yuv420p', '-f', 'rawvideo', str(reference)],
               check=True)
data = stream.read_bytes()
starts = []
i = 0
while i + 4 < len(data):
    prefix = 4 if data[i:i+4] == b'\0\0\0\1' else 3 if data[i:i+3] == b'\0\0\1' else 0
    if prefix:
        if data[i+prefix] & 31 == 9:
            starts.append(i)
        i += prefix
    else:
        i += 1
assert len(starts) == 5 and starts[0] == 0
starts.append(len(data))
with packets.open('wb') as out:
    for i in range(5):
        packet = data[starts[i]:starts[i+1]]
        out.write(struct.pack('<IQ', len(packet), i * 200000))
        out.write(packet)
assert reference.stat().st_size == 5 * 160 * 96 * 3 // 2
manifest = {
    'width': 160, 'height': 96, 'frames': 5, 'pts_us': [i * 200000 for i in range(5)],
    'command': command,
    'files': {p.name: hashlib.sha256(p.read_bytes()).hexdigest()
              for p in (stream, packets, reference)},
}
(args.out / 'fixture.json').write_text(json.dumps(manifest, indent=2) + '\n')
print(json.dumps(manifest, indent=2))
