#!/usr/bin/env python3
"""Minimal stand-in for Android logd, for running target builds of ART tools
(dex2oat) on a build host: receives liblog datagrams on a unix datagram
socket and prints them as ``PRI/tag[log_id]: message`` on stdout.

liblog (Android 17) sends ``log_id(1) len(2) sec(4) nsec(4)`` followed by the
payload ``priority(1) tag\0message\0``.

usage: aot-fake-logd.py SOCKET_PATH
"""
import os
import socket
import sys

path = sys.argv[1]
try:
    os.unlink(path)
except FileNotFoundError:
    pass
server = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
server.bind(path)
os.chmod(path, 0o666)
print(f"fake-logd: listening on {path}", flush=True)
levels = "??VDIWEF"
while True:
    data = server.recv(64 * 1024)
    if len(data) < 12:
        continue
    payload = data[11:]
    priority = payload[0] & 7
    tag, _, message = payload[1:].partition(b"\0")
    text = message.rstrip(b"\0").decode("utf-8", "replace")
    print(f"{levels[priority]}/{tag.decode('utf-8', 'replace')}[{data[0]}]: {text}", flush=True)
