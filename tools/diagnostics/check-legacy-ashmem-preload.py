#!/usr/bin/env python3
"""Run on a legacy ashmem device: LD_PRELOAD=/path/to/shim.so python3 script.py.

Loading the shim after libc (e.g. by ctypes alone) can hide an ARM32 ABI
mismatch: the shim's own calls may bind to different symbols than in ART.
"""
import ctypes
import errno
import mmap
import os


shim = ctypes.CDLL(os.environ['LD_PRELOAD'], use_errno=True)
host = ctypes.CDLL('libc.so.6', use_errno=True)
host.mmap.restype = ctypes.c_void_p
# offset is unconditionally zero in this probe; use the host off_t width.
host.mmap.argtypes = [
    ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int,
    ctypes.c_int, ctypes.c_long,
]
host.munmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
shim.ashmem_create_region.argtypes = [ctypes.c_char_p, ctypes.c_size_t]

n = mmap.PAGESIZE
read = mmap.PROT_READ
write = mmap.PROT_WRITE
failed = ctypes.c_void_p(-1).value
fd = shim.ashmem_create_region(b'ashmem-preload-probe', n)
assert fd >= 0, ctypes.get_errno()
assert os.readlink(f'/proc/self/fd/{fd}') == '/dev/ashmem'
writer = host.mmap(None, n, read | write, mmap.MAP_SHARED, fd, 0)
assert writer != failed, ctypes.get_errno()
print('Mapped the original writer', flush=True)
assert shim.ashmem_set_prot_region(fd, read) == 0, ctypes.get_errno()
assert shim.ashmem_get_size_region(fd) == n
copy = os.dup(fd)
assert shim.ashmem_get_size_region(copy) == n
ctypes.c_ubyte.from_address(writer).value = 42
assert host.mmap(None, n, read | write, mmap.MAP_SHARED, copy, 0) == failed
assert ctypes.get_errno() == errno.EPERM
reader = host.mmap(None, n, read, mmap.MAP_SHARED, copy, 0)
assert reader != failed and ctypes.c_ubyte.from_address(reader).value == 42
assert shim.ashmem_set_prot_region(copy, read | write) == -1
host.munmap(reader, n)
host.munmap(writer, n)
os.close(copy)
os.close(fd)
print('Legacy ashmem preload regression passed')
