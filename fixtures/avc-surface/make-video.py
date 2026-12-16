"""Generate an Annex B fixture with indexed CSD and access units."""
import os
import re
import struct
import subprocess
import sys

colors = [(235, 128, 128), (81, 90, 240), (41, 240, 110), (145, 54, 34)]
width, height, count = 720, 1280, 24

def frame(i):
    data = bytearray()
    for ch in range(3):
        w, h = (width, height) if ch == 0 else (width // 2, height // 2)
        for row in (0, 2):
            line = b''.join(bytes([colors[q ^ i][ch]]) * (w // 2) for q in (row, row + 1))
            data.extend(line * (h // 2))
    return data

frames = [frame(i) for i in range(4)]
video = subprocess.check_output([
    os.environ.get('FFMPEG', 'ffmpeg'), '-v', 'error', '-f', 'rawvideo', '-pix_fmt', 'yuv420p',
    '-s', f'{width}x{height}', '-r', '30', '-i', '-', '-c:v', 'libx264', '-profile:v', 'high',
    '-level:v', '3.1', '-x264-params', 'aud=1:bframes=0:keyint=30:scenecut=0',
    '-f', 'h264', '-'], input=b''.join(frames[i % 4] for i in range(count)))
csd, units = {}, []
for nal in re.split(b'\x00\x00\x00?\x01', video):
    if not nal:
        continue
    kind = nal[0] & 31
    packet = b'\x00\x00\x00\x01' + nal
    if kind in (7, 8):
        csd[kind] = packet
    elif kind == 9:
        units.append(bytearray())
    elif kind in (1, 5):
        units[-1].extend(packet)
assert len(units) == count and all(units)
with open(sys.argv[1], 'wb') as out:
    out.write(struct.pack('>III', width, height, count))
    for block in [csd[7], csd[8], *units]:
        out.write(struct.pack('>I', len(block)))
        out.write(block)
