#!/usr/bin/env python3
"""Run under the installed ARM32 shim preload, optionally passing libEGL.so.

The global fstat is intentionally Bionic. Native graphics code must resolve
its own glibc function instead; never call that global function with an
88-byte glibc stat. All diagnostic calls here use oversized guarded storage.
"""
import ctypes
import os
import sys

host = ctypes.CDLL('libc.so.6', use_errno=True)
guest = ctypes.CDLL(None, use_errno=True)
for library in (host, guest):
    library.fstat.argtypes = [ctypes.c_int, ctypes.c_void_p]
    library.fstat.restype = ctypes.c_int
host.memfd_create.argtypes = [ctypes.c_char_p, ctypes.c_uint]
host.memfd_create.restype = ctypes.c_int
host.ftruncate.argtypes = [ctypes.c_int, ctypes.c_long]
fd = host.memfd_create(b'video-native-stat', 1)
assert fd >= 0
try:
    assert host.ftruncate(fd, 320 * 135 * 4) == 0
    buffers = []
    for name, library in [('native', host), ('interposed', guest)]:
        data = (ctypes.c_ubyte * 160)(*([0xCC] * 160))
        assert library.fstat(fd, data) == 0
        buffers.append(bytes(data))
        changed = max(i for i, value in enumerate(data) if value != 0xCC) + 1
        print(f'{name} fstat writes through byte {changed}', flush=True)
    if ctypes.sizeof(ctypes.c_void_p) == 4:
        assert buffers[0][88:] == b'\xCC' * (160 - 88)
        assert buffers[1][88:104] != b'\xCC' * 16
        assert buffers[1][104:] == b'\xCC' * (160 - 104)
        print('ARM32 mismatch confirmed: native 88 bytes, Bionic 104 bytes', flush=True)
    if len(sys.argv) > 1:
        graphics = ctypes.CDLL(sys.argv[1], mode=ctypes.RTLD_GLOBAL)
        check = graphics.__pengudroid_check_native_fd_stat
        check.argtypes = [ctypes.c_int, ctypes.c_uint64]
        check.restype = ctypes.c_int
        assert check(fd, 320 * 135 * 4) == 0
        assert check(fd, 1) != 0
        assert check(-1, 0) != 0
        print('Graphics native fstat regression passed under guest preload', flush=True)
finally:
    host.close(fd)
