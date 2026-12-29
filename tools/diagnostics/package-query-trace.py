#!/usr/bin/env python3
"""Read one PenguDroid PENGUDROID_TRACE_BINDER=1 launch from stdin.

Report API-37 package metadata queries, not parcel contents or package names.
Only attribute an adjacent command/parcel/dispatch/reply sequence. The shim
doesn't log thread IDs, so guessing across other transactions is unsafe.
"""
import re
import struct
import sys
from collections import deque


METHODS = {3: "PackageInfo", 9: "ApplicationInfo"}
FLAGS = {
    0x40: "GET_SIGNATURES",
    0x80: "GET_META_DATA",
    0x08000000: "GET_SIGNING_CERTIFICATES",
    0x10000000: "MATCH_DIRECT_BOOT_AUTO",
}
DESCRIPTOR = "android.content.pm.IPackageManager"
COMMAND = re.compile(r"cmd=0x[0-9a-f]+ target=(\d+) code=(\d+) flags=0x[0-9a-f]+ data=(\d+) offsets=0")
DISPATCH = re.compile(r"dispatch target=(\d+) \(package\) code=(3|9)")


def string16(data, pos):
    size, = struct.unpack_from("<i", data, pos)
    start = pos + 4
    if size == -1:
        return None, start
    end = start + 2 * size
    if size < 0 or data[end:end + 2] != b"\0\0":
        raise ValueError("invalid String16")
    return data[start:end].decode("utf-16le"), (end + 5) & ~3


def arguments(data):
    # AIDL uses 4-byte alignment and a 64-bit flags argument on both ABIs.
    token, pos = string16(data, 12 if data[8:12] == b"TSYS" else 0)
    if token != DESCRIPTOR:
        raise ValueError("wrong interface")
    name, pos = string16(data, pos)
    flags, user = struct.unpack("<Qi", data[pos:])
    return (name, user), flags


def report(lines):
    history = deque(maxlen=4)
    targets = {}
    for line in lines:
        _, marker, body = line.partition("[binder]")
        if not marker:
            continue
        body = body.strip()
        history.append(body)
        if len(history) == 4 and (dispatch := DISPATCH.fullmatch(history[2])):
            kind = METHODS[int(dispatch[2])]
            cmd = COMMAND.fullmatch(history[0])
            reply = re.fullmatch(r"-> " + kind + r"(?: .*?)? \((\d+) bytes\)", body)
            if (not cmd or cmd.groups()[:2] != dispatch.groups() or not reply
                    or not history[1].startswith("parcel: ")):
                continue
            try:
                raw = bytes.fromhex(history[1][8:])
                if len(raw) != int(cmd[3]):
                    continue
                target, flags = arguments(raw)
            except (ValueError, struct.error):
                continue
            label = targets.setdefault(target, len(targets) + 1)
            names = "|".join(name for bit, name in FLAGS.items() if flags & bit)
            yield (f"get{kind} target={label} flags={flags:#x} "
                   f"known={names or '-'} metadata_bytes={int(reply[1])}")


def main():
    count = 0
    for row in report(sys.stdin):
        print(row)
        count += 1
    if not count:
        sys.exit("No complete API-37 package metadata transactions in trace.")


if __name__ == "__main__":
    main()
