#!/usr/bin/env python3
"""Probe the packaged API-37 ARM32 HIDL Parcel without starting a codec service.

Run on the Aurora ARMv7 device with the *signed* package libraries:
  LD_LIBRARY_PATH=COMPAT:.../data/lib LD_PRELOAD=.../data/lib/libpengudroid_shim.so \
    python3 check-armv7-codec2-abi.py .../data/lib

COMPAT must supply libc.so/libm.so/libdl.so/liblog.so/libdl_android.so as
symlinks to the signed shim (the same aliases used by the ART launcher).

This does not enable Codec2, patch libraries, or exercise playback. The
separate StreamCamera fixture must establish native decoder functionality.
"""
import ctypes as c
import json
from pathlib import Path
import sys


def main():
    if c.sizeof(c.c_void_p) != 4:
        raise SystemExit('This probe requires a 32-bit process')
    root = Path(sys.argv[1])
    required = ('libhidlbase.so', 'libcodec2_hidl@1.0.so',
                'android.hardware.media.c2@1.0.so', 'libcodec2_vndk.so',
                'libcodec2_soft_avcdec.so')
    report = {'pointer_bytes': 4, 'libraries': {
        name: (root / name).is_file() for name in required}}
    lib = c.CDLL(str(root / 'libhidlbase.so'), mode=c.RTLD_GLOBAL)

    def fn(symbol, result, *args):
        f = getattr(lib, symbol)
        f.restype, f.argtypes = result, args
        return f

    prefix = '_ZN7android8hardware6Parcel'
    const_prefix = '_ZNK7android8hardware6Parcel'
    ctor = fn(prefix + 'C1Ev', None, c.c_void_p)
    dtor = fn(prefix + 'D1Ev', None, c.c_void_p)
    write = fn(prefix + '5writeEPKvj', c.c_int, c.c_void_p, c.c_void_p, c.c_uint)
    write_buffer = fn(prefix + '11writeBufferEPKvjPj', c.c_int, c.c_void_p,
                      c.c_void_p, c.c_uint, c.POINTER(c.c_uint))
    position = fn(const_prefix + '15setDataPositionEj', None, c.c_void_p, c.c_uint)
    data = fn(const_prefix + '4dataEv', c.c_void_p, c.c_void_p)
    size = fn(const_prefix + '8dataSizeEv', c.c_uint, c.c_void_p)
    objects = fn(const_prefix + '7objectsEv', c.c_void_p, c.c_void_p)
    count = fn(const_prefix + '12objectsCountEv', c.c_uint, c.c_void_p)
    # Pointer-align the object; leave canaries outside the generous storage.
    raw = c.create_string_buffer(576)
    base = (c.addressof(raw) + 47) & ~15
    c.memset(base - 16, 0xA5, 16)
    c.memset(base + 512, 0x5A, 16)
    word = lambda offset: c.c_uint32.from_address(base + offset).value
    ctor(base)
    try:
        assert data(base) is None and size(base) == 0
        assert objects(base) is None and count(base) == 0
        payload = c.create_string_buffer(b'pd-arm32-parcel')
        assert write(base, payload, len(payload)) == 0
        assert data(base) == word(0x14)
        assert c.string_at(data(base), len(payload)) == payload.raw
        assert word(0x18) == size(base) and size(base) >= len(payload)
        assert word(0x20) == size(base)
        position(base, 0)
        assert word(0x20) == 0
        assert objects(base) is None and word(0x24) == 0
        assert count(base) == 0 and word(0x28) == 0
        report['parcel_offsets'] = {
            'data': 0x14, 'data_size': 0x18, 'data_position': 0x20,
            'objects': 0x24, 'objects_size': 0x28,
        }
        report['parcel_round_trip'] = True
        position(base, size(base))
        handle = c.c_uint()
        assert write_buffer(base, payload, len(payload), c.byref(handle)) == 0
        assert count(base) == word(0x28) == 1
        assert objects(base) == word(0x24)
        # Binder v8 uses 64-bit object offsets/addresses even though the
        # Parcel's own data pointers and size_t fields are 32-bit.
        offset = c.c_uint64.from_address(objects(base)).value
        assert offset + 40 <= size(base), (offset, size(base))
        wire = c.string_at(data(base) + offset, 40)
        assert int.from_bytes(wire[:4], 'little') == 0x70742A85
        assert int.from_bytes(wire[8:16], 'little') == c.addressof(payload)
        assert int.from_bytes(wire[16:24], 'little') == len(payload)
        report['binder_wire_offset_bytes'] = 8
        report['binder_buffer_object_bytes'] = 40
    finally:
        dtor(base)
    assert c.string_at(base - 16, 16) == b'\xA5' * 16
    assert c.string_at(base + 512, 16) == b'\x5A' * 16
    report['storage_canaries_intact'] = True
    print(json.dumps(report, indent=2), flush=True)


if __name__ == '__main__':
    main()
