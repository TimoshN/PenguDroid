#!/usr/bin/env python3
"""Drive only the synthetic native relay on a dedicated diagnostic daemon socket."""
import argparse
import array
import os
import re
import signal
import socket
import struct
import time
from pathlib import Path


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('socket')
parser.add_argument('fixture', type=Path)
parser.add_argument('--gdb-ready', type=Path, help='GDB log; pause after native open until TRACE_READY')
parser.add_argument('--delay-ms', type=float, default=3)
parser.add_argument('--sessions', type=int, default=2)
parser.add_argument('--no-gpu', action='store_true')
args = parser.parse_args()


def sized(data):
    return struct.pack('<I', len(data)) + data


def read_exact(conn, size):
    data = b''
    fds = []
    while len(data) < size:
        part, controls, flags, _ = conn.recvmsg(size - len(data), socket.CMSG_SPACE(16 * 4))
        if not part or flags & (socket.MSG_TRUNC | socket.MSG_CTRUNC):
            raise RuntimeError('EOF or truncated daemon message')
        data += part
        for level, kind, value in controls:
            if level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS:
                words = array.array('i')
                words.frombytes(value)
                for fd in words:
                    try:
                        stat = os.fstat(fd)
                        fds.append('%d:%d' % (stat.st_dev, stat.st_ino))
                    finally:
                        os.close(fd)
    return data, fds


def exchange(conn, kind, data=b''):
    conn.sendall(sized(bytes([kind]) + data))
    head, fds = read_exact(conn, 4)
    (length,) = struct.unpack('<I', head)
    if not 0 < length <= 8192:
        raise RuntimeError('unexpected daemon message length')
    body, more = read_exact(conn, length)
    if body[0] == 3:
        raise RuntimeError(body[9:].decode(errors='replace'))
    return body, fds + more


def require(conn, req, data, reply):
    body, fds = exchange(conn, req, data)
    if body[0] != reply or fds:
        raise RuntimeError('unexpected daemon reply: %r' % body)
    return body


raw = args.fixture.read_bytes()
nals = [(m.start(), m[1][0] & 31) for m in re.finditer(rb'\x00\x00(?:\x00)?\x01(.)', raw, re.S)]
nals.append((len(raw), 0))
starts = [pos for pos, k in nals if k == 9] + [len(raw)]
if len(starts) != 49:
    raise SystemExit('expected the stamped 48-frame fixture')
extra = b''.join(raw[a:b] for (a, k), (b, _) in zip(nals, nals[1:]) if a < starts[1] and k in (7, 8))
with socket.socket(socket.AF_UNIX) as conn:
    conn.settimeout(20)
    conn.connect(args.socket)
    peer_pid, _, _ = struct.unpack('=iii', conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    cmd = Path('/proc/%d/cmdline' % peer_pid).read_bytes().split(b'\0')
    if b'__daemon' not in cmd or b'--no-wayland' not in cmd or args.socket.encode() not in cmd:
        raise RuntimeError('refusing to use anything but the dedicated diagnostic daemon')
    body = require(conn, 1, struct.pack('<HBi', 16, 1, os.getpid()), 2)
    assert struct.unpack_from('<Hi', body, 1) == (16, peer_pid)
    for session in range(args.sessions):
        require(conn, 121, struct.pack('<HHH', 320, 192, 25) + sized(extra) + bytes([not args.no_gpu]), 93)
        print('CLIENT OPEN session=%d pid=%d' % (session, peer_pid), flush=True)
        if session == 0 and args.gdb_ready:
            os.kill(peer_pid, signal.SIGUSR1)
            until = time.monotonic() + 15
            while 'BQ TRACE_READY' not in args.gdb_ready.read_text():
                if time.monotonic() > until:
                    raise RuntimeError('GDB trace did not become ready')
                time.sleep(.025)
        previous = None
        got = 0
        for i in range(96):
            pts = 1_000_000 + session * 10_000_000 + 40_000 * i
            au = raw[starts[i]:starts[i + 1]] if i < 48 else b''
            body, fds = exchange(conn, 119, struct.pack('<QBB', pts, bool(au and i == 0), i == 48) + sized(au))
            if body[0] != 122:
                raise RuntimeError('unexpected native decode reply')
            drained, available = body[1:3]
            if available:
                idx, ts = struct.unpack_from('<QQ', body, 3)
                print('CLIENT FRAME session=%d id=%d pts=%d fds=%s' % (session, idx, ts, ','.join(fds)), flush=True)
                got += 1
                time.sleep(args.delay_ms / 1000.)
                if previous is not None:
                    require(conn, 123, struct.pack('<Q', previous), 80)
                previous = idx
            if drained:
                break
        if previous is not None:
            require(conn, 123, struct.pack('<Q', previous), 80)
        require(conn, 97, b'', 80)
        print('CLIENT CLOSE session=%d frames=%d drained=%s' % (session, got, bool(drained)), flush=True)
    # The private daemon has no other clients or application state.
    if struct.unpack('=iii', conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[0] == peer_pid:
        exchange(conn, 90)
