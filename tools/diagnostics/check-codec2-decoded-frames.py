#!/usr/bin/env python3
"""Verify native Codec2 fixture output; never claims UI/video presentation."""
import argparse
import hashlib
import json
from pathlib import Path
import re

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('fixture', type=Path, help='directory from make-codec2-avc-fixture.py')
parser.add_argument('log', type=Path)
parser.add_argument('decoded', type=Path)
args = parser.parse_args()
fixture = json.loads((args.fixture / 'fixture.json').read_text())
log = args.log.read_text()
for name, expected in fixture['files'].items():
    assert hashlib.sha256((args.fixture / name).read_bytes()).hexdigest() == expected, name
frames = [(int(n), int(pts), int(w), int(h)) for n, pts, w, h in re.findall(
    r'^decoded frame=(\d+) pts=(-?\d+) crop=(\d+)x(\d+)$', log, re.M)]
assert frames == [(i + 1, pts, fixture['width'], fixture['height'])
                  for i, pts in enumerate(fixture['pts_us'])], frames
summary = re.search(r'^native decode: (.+)$', log, re.M)
assert summary, 'missing native decode summary'
fields = {key: int(value) for key, value in re.findall(r'(\w+)=(\d+)', summary[1])}
for key, expected in {'queued': fixture['frames'], 'frames': fixture['frames'],
                      'eos': 1, 'errors': 0, 'pts_ok': 1, 'queue': 0, 'stop': 0,
                      'release': 0, 'completed': 1}.items():
    assert fields.get(key) == expected, (key, fields.get(key), expected)
assert 'creation probe result=0' in log
raw = args.decoded.read_bytes()
frame_size = fixture['width'] * fixture['height'] * 3 // 2
assert len(raw) == frame_size * fixture['frames'], len(raw)
sha = hashlib.sha256(raw).hexdigest()
assert sha == fixture['files']['reference.i420'], (sha, fixture['files']['reference.i420'])
per_frame = [hashlib.sha256(raw[i:i + frame_size]).hexdigest()
             for i in range(0, len(raw), frame_size)]
assert len(set(per_frame)) == fixture['frames'], 'fixture frames must change'
print(json.dumps({'native_codec2_decode': 'passed', 'frames': len(frames),
                  'sha256': sha, 'frame_sha256': per_frame,
                  'presentation_tested': False}, indent=2))
