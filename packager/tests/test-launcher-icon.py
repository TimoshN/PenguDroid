#!/usr/bin/env python3
"""Usage: python3 packager/tests/test-launcher-icon.py PACKAGER_COMMAND [ARGS...]."""

import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import zipfile
import zlib


NO_INDEX = 0xffffffff
ENTRY_INDEX = 5


def string_pool(strings):
    data = b''
    offsets = []
    for value in strings:
        offsets.append(len(data))
        data += bytes((len(value), len(value))) + value.encode('ascii') + b'\0'
    data += b'\0' * (-len(data) % 4)
    start = 28 + 4 * len(offsets)
    return (struct.pack('<HH6I', 1, 28, start + len(data), len(offsets), 0, 0x100, start, 0)
            + struct.pack(f'<{len(offsets)}I', *offsets) + data)


def manifest():
    def element(name, key, kind, value):
        raw = value if kind == 3 else NO_INDEX
        attr = struct.pack('<IIIHBBI', NO_INDEX, key, raw, 8, 0, kind, value)
        return struct.pack('<HH5I6H', 0x102, 16, 36 + len(attr), 1, NO_INDEX,
                           NO_INDEX, name, 20, 20, 1, 0, 0, 0) + attr

    def end(name):
        return struct.pack('<HH5I', 0x103, 16, 24, 1, NO_INDEX, NO_INDEX, name)

    xml = (string_pool(['manifest', 'package', 'org.pengudroid.icontest', 'application', 'icon'])
           + element(0, 1, 3, 2) + element(3, 4, 1, 0x7f010000 | ENTRY_INDEX) + end(3) + end(0))
    return struct.pack('<HHI', 3, 8, 8 + len(xml)) + xml


def type_chunk(density, value, flags, compact):
    config = bytearray(28)
    struct.pack_into('<I', config, 0, len(config))
    struct.pack_into('<H', config, 14, density)
    if flags == 1:
        count, offsets = 1, struct.pack('<HH', ENTRY_INDEX, 0)
    else:
        count = ENTRY_INDEX + 1
        fmt, missing = ('H', 0xffff) if flags == 2 else ('I', NO_INDEX)
        offsets = struct.pack(f'<{count}{fmt}', *([missing] * ENTRY_INDEX), missing if value is None else 0)
    if value is None:
        entry = b''
    elif compact:
        entry = struct.pack('<HBBI', 0, 8, 3, value)
    else:
        entry = struct.pack('<HHIHBBI', 8, 0, 0, 8, 0, 3, value)
    header = 20 + len(config)
    start = header + len(offsets)
    return struct.pack('<HHIBBHII', 0x201, header, start + len(entry), 1, flags, 0, count, start) + config + offsets + entry


def table(configs):
    paths = [path for _, path, _, _ in configs if path is not None]
    types = b''.join(type_chunk(density, paths.index(path) if path is not None else None, flags, compact)
                     for density, path, flags, compact in configs)
    package = struct.pack('<HHII', 0x200, 288, 288 + len(types), 0x7f) + bytes(276) + types
    body = string_pool(paths) + package
    return struct.pack('<HHII', 2, 12, 12 + len(body), 1) + body


def png(size, color):
    def chunk(tag, data):
        return struct.pack('>I', len(data)) + tag + data + struct.pack('>I', zlib.crc32(tag + data))

    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', size, size, 8, 6, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress((b'\0' + bytes(color) * size) * size)) + chunk(b'IEND', b''))


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        env = dict(os.environ, HOME=work, XDG_CONFIG_HOME=work,
                   XDG_DATA_HOME=str(root / 'data'), XDG_CACHE_HOME=str(root / 'cache'))

        def check(name, configs, files, source):
            apk = root / (name + '.apk')
            with zipfile.ZipFile(apk, 'w') as archive:
                archive.writestr('AndroidManifest.xml', manifest())
                archive.writestr('resources.arsc', table(configs))
                for path, data in files.items():
                    archive.writestr(path, data)
            output = subprocess.check_output([*sys.argv[1:], '--tool', 'analyze', '--apk', str(apk),
                                              '--work', str(root / name)], env=env, text=True)
            result = next(json.loads(line) for line in output.splitlines() if json.loads(line).get('event') == 'analysis')
            assert result['ok'] and result['iconSource'] == source, (name, result)
            assert Path(result['iconPreview']).read_bytes().startswith(b'\x89PNG\r\n\x1a\n'), result

        visible = png(8, (240, 150, 0, 255))
        blank = png(1, (0, 0, 0, 0))
        check('density', [(0, 'res/a.png', 0, False), (320, 'res/b.png', 2, False), (640, 'res/c.png', 1, True)],
              {'res/a.png': blank, 'res/b.png': visible, 'res/c.png': visible}, 'drawable:res/c.png')
        check('missing-default', [(0, None, 0, False), (320, 'res/b.png', 2, False)],
              {'res/b.png': visible}, 'drawable:res/b.png')
        check('adaptive', [(0, 'res/a.png', 0, False), (640, 'res/z.webp', 0, False),
                           (0xfffe, 'res/other.xml', 0, False), (0xfffe, 'res/ad.xml', 0, False)],
              {'res/a.png': blank, 'res/z.webp': b'not decodable', 'res/other.xml': '<unsupported/>',
               'res/ad.xml': '<adaptive-icon><background drawable="#ffff00"/>'
                             '<foreground drawable="res/fg.png"/></adaptive-icon>', 'res/fg.png': visible},
              'adaptive:res/ad.xml fg=res/fg.png bg=')
        check('transparent-only', [(0, 'res/mipmap-mdpi/ic_launcher.png', 0, False)],
              {'res/mipmap-mdpi/ic_launcher.png': blank}, 'none')
    print('Per-configuration icon resources, sparse and 16-bit offsets, and visible fallbacks verified.')


if __name__ == '__main__':
    main()
