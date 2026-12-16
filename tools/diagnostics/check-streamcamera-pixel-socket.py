#!/usr/bin/env python3
"""Exercise the packed StreamCamera route of a private PenguDroid broker."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import socket
import struct
import time


START_CODE = re.compile(b"\x00\x00(?:\x00)?\x01(.)", re.S)
PROTOCOL = 27


def access_units(path):
    data = path.read_bytes()
    nals = list(START_CODE.finditer(data))
    cuts = [(match.start(), match[1][0] & 31) for match in nals] + [(len(data), 0)]
    extra = b"".join(data[a:b] for (a, kind), (b, _) in zip(cuts, cuts[1:]) if kind in (7, 8))
    starts = [a for a, kind in cuts if kind == 9] + [len(data)]
    return extra, [data[a:b] for a, b in zip(starts, starts[1:])]


def receive_exact(conn, size):
    data = bytearray(size)
    view = memoryview(data)
    received = 0
    while received < size:
        count = conn.recv_into(view[received:])
        if count == 0:
            raise EOFError(f"broker closed the stream after {received}/{size} bytes")
        received += count
    return data


def visible_digest(pixels, coded_width, coded_height, width, height):
    """Hash visible planar bytes without macroblock padding."""
    assert coded_width >= width and coded_height >= height
    digest = hashlib.sha256()
    offset = 0
    for divisor in (1, 2, 2):
        stride = (coded_width + divisor - 1) // divisor
        rows = (height + divisor - 1) // divisor
        row_bytes = (width + divisor - 1) // divisor
        for row in range(rows):
            start = offset + stride * row
            digest.update(pixels[start:start + row_bytes])
        offset += stride * ((coded_height + divisor - 1) // divisor)
    return digest.hexdigest()


def run(args):
    extra, packets = access_units(args.input)
    with args.pts.open() as timestamps:
        pts = [round(float(line.strip()) * 1_000_000) for line in timestamps if line.strip()]
    if not packets or len(pts) != len(packets):
        raise ValueError(f"access units={len(packets)}, timestamps={len(pts)}")
    pts = [stamp + 10_000_000 for stamp in pts]
    reference = [line.split(',')[-1].strip() for line in args.framehash.read_text().splitlines()
                 if line.strip() and not line.startswith('#')] if args.framehash else []
    if args.framehash and len(reference) != len(packets):
        raise ValueError(f'framehash lines={len(reference)}, packets={len(packets)}')
    visible_hashes = []
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(8)
        conn.connect(args.socket)
        remaining_delay = args.pause_ms

        def request(body, slow_frame=False):
            nonlocal remaining_delay
            conn.sendall(struct.pack('<I', len(body)) + body)
            (size,) = struct.unpack('<I', receive_exact(conn, 4))
            if not 0 < size <= 16 * 1024 * 1024:
                raise ValueError(f"bad reply size {size}")
            if slow_frame and size > 1024 * 1024 and remaining_delay:
                print(f"pausing {remaining_delay} ms after reading length of {size}-byte frame", flush=True)
                time.sleep(remaining_delay / 1000)
                remaining_delay = 0
            reply = receive_exact(conn, size)
            if reply[0] == 3:
                raise RuntimeError(f"broker error: {reply[9:].decode(errors='replace')}")
            return reply

        welcome = request(struct.pack('<BHBi', 1, PROTOCOL, 3, os.getpid()))
        assert welcome[0] == 2 and struct.unpack_from('<H', welcome, 1)[0] == PROTOCOL
        assert request(struct.pack('<BHHI', 118, args.width, args.height, len(extra)) + extra) == b'\x5d'
        decoded = []
        actual_size = None
        started = time.monotonic()

        def decode(stamp, data, keyframe=False, eos=False):
            nonlocal actual_size
            reply = request(struct.pack('<BQBBI', 119, stamp, keyframe, eos, len(data)) + data, True)
            assert reply[0] == 120
            if reply[2]:
                timestamp, width, height, size = struct.unpack_from('<QHHI', reply, 3)
                assert size == len(reply) - 19 == width * height + 2 * ((width + 1)//2) * ((height + 1)//2)
                decoded.append(timestamp)
                if reference:
                    visible_hashes.append(visible_digest(memoryview(reply)[19:], width, height,
                                                          args.width, args.height))
                actual_size = width, height
            return reply[1], reply[2]

        for stamp, data in zip(pts, packets):
            keyframe = any((match[1][0] & 31) == 5 for match in START_CODE.finditer(data))
            decode(stamp, data, keyframe=keyframe)
        for attempt in range(len(packets) + 1):
            if len(decoded) == len(packets):
                break
            drained, got_frame = decode(0, b'', eos=attempt == 0)
            if drained or not got_frame:
                break
        elapsed = time.monotonic() - started
        mismatches = sum(a != b for a, b in zip(decoded, sorted(pts)))
        print(f"decoded={len(decoded)}/{len(packets)} size={actual_size} pts_mismatches={mismatches} "
              f"elapsed={elapsed:.3f}s rate={len(decoded)/elapsed:.1f}/s")
        for index, (reported, expected) in enumerate(zip(decoded, sorted(pts))):
            if reported != expected:
                match = None if not reference else visible_hashes[index] == reference[index]
                print(f'timestamp mismatch frame={index} reported={reported} expected={expected} '
                      f'expected_pixels_match={match}')
        if reference:
            bad = [index for index, (a, b) in enumerate(zip(visible_hashes, reference)) if a != b]
            print(f'visible I420 matches={len(visible_hashes) - len(bad)}/{len(reference)} '
                  f'mismatch_indices={bad[:24]}')
            assert not bad, 'visible frame order or pixels differ from reference'
        assert remaining_delay == 0, 'test never exercised the requested large reply pause'
        assert len(decoded) == len(packets)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('socket')
    parser.add_argument('input', type=Path, help='Annex B H.264 with access unit delimiters')
    parser.add_argument('pts', type=Path, help='one PTS in seconds per packet, in decode order')
    parser.add_argument('--width', type=int, required=True)
    parser.add_argument('--height', type=int, required=True)
    parser.add_argument('--pause-ms', type=int, default=0, help='pause once after a large reply header')
    parser.add_argument('--framehash', type=Path, help='FFmpeg SHA-256 framehash of visible I420')
    args = parser.parse_args()
    if not 0 <= args.pause_ms <= 1000:
        parser.error('pause must be 0..1000 ms')
    run(args)


if __name__ == '__main__':
    main()
