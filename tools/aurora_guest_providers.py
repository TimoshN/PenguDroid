#!/usr/bin/env python3
"""Prepare the Qt test RPM's platform providers, never the application's DSOs.

glibc 2.38 respects the write bit of PT_DYNAMIC. For a read-only dynamic
array it keeps the original virtual addresses and adds l_addr at lookup,
as Bionic does. Only change the program header of RELRO-protected tables
in the unsigned staging tree. Do not edit the dynamic entries, PT_LOAD
permissions, the host loader, or any running process.
"""
import argparse
from pathlib import Path
import struct
import subprocess
import tempfile


PT_LOAD, PT_DYNAMIC, PT_GNU_RELRO = 1, 2, 0x6474E552
PF_R, PF_W = 4, 2
TARGETS = {'armv7hl': (1, 40, 'arm-linux-gnueabihf-gcc'),
           'aarch64': (2, 183, 'aarch64-linux-gnu-gcc')}
LOG_EXPORTS = Path(__file__).resolve().parents[1] / 'crates/pengudroid-shim/src/log_exports.txt'


def readonly_dynamic(path, arch):
    elf_class, machine, _ = TARGETS[arch]
    if path.is_symlink() or not path.is_file() or path.stat().st_nlink != 1:
        raise ValueError(f'{path}: expected a private staging file')
    image = path.read_bytes()
    if (len(image) < 64 or image[:7] != b'\x7fELF' + bytes([elf_class, 1, 1])
            or struct.unpack_from('<HH', image, 16) != (3, machine)):
        raise ValueError(f'{path}: expected {arch} ET_DYN')
    if elf_class == 1:
        phoff, = struct.unpack_from('<I', image, 28)
        size, count = struct.unpack_from('<HH', image, 42)
        phdr, flag_offset = struct.Struct('<8I'), 24
    else:
        phoff, = struct.unpack_from('<Q', image, 32)
        size, count = struct.unpack_from('<HH', image, 54)
        phdr, flag_offset = struct.Struct('<II6Q'), 4
    if size != phdr.size or not count or phoff + count * size > len(image):
        raise ValueError(f'{path}: invalid program headers')
    entries = []
    for pos in range(phoff, phoff + count * size, size):
        if elf_class == 1:
            kind, offset, addr, _, filesz, memsz, flags, _ = phdr.unpack_from(image, pos)
        else:
            kind, flags, offset, addr, _, filesz, memsz, _ = phdr.unpack_from(image, pos)
        entries.append((kind, offset, addr, filesz, memsz, flags, pos))
    dynamic = [entry for entry in entries if entry[0] == PT_DYNAMIC]
    if len(dynamic) != 1:
        raise ValueError(f'{path}: expected one PT_DYNAMIC')
    _, off, start, length, memsz, flags, pos = dynamic[0]
    if (flags not in (PF_R, PF_R | PF_W) or not length or length != memsz
            or off + length > len(image) or length % (8 * elf_class)):
        raise ValueError(f'{path}: invalid PT_DYNAMIC')
    if not any(kind == PT_LOAD and pf & PF_R and off - offset == start - va
               and offset <= off and off + length <= offset + n
               for kind, offset, va, n, _, pf, _ in entries):
        raise ValueError(f'{path}: dynamic table outside file-backed PT_LOAD')
    if not any(kind == PT_GNU_RELRO and va <= start and start + length <= va + n
               for kind, _, va, _, n, _, _ in entries):
        raise ValueError(f'{path}: dynamic table outside GNU_RELRO')
    if flags & PF_W:
        with path.open('r+b') as out:
            out.seek(pos + flag_offset)
            out.write(struct.pack('<I', PF_R))


def facade(directory, arch, soname, exports):
    """Use PLT tail calls, including for variadic API calls, not IFUNC/dlsym."""
    _, _, cc = TARGETS[arch]
    arm = arch == 'armv7hl'
    code = ['.text']
    if arm:
        code += ['.syntax unified', '.arm', '.eabi_attribute 28, 1']
    versions = {}
    for version, name, target in exports:
        versions.setdefault(version, []).append(name)
        code += ['.p2align 2', f'.global {name}', f'.type {name}, %function', f'{name}:']
        if not arm:
            code.append('hint #34')  # BTI c on supported CPUs
        if '@' in target:
            code.append(f'.symver host_{name}, {target}')
            target = 'host_' + name
        code += [f'b {target}', f'.size {name}, .-{name}']
    code.append('.section .note.GNU-stack,"",%progbits')
    with tempfile.TemporaryDirectory() as work:
        script = Path(work) / 'exports.map'
        script.write_text(''.join(f'{v} {{ global: {"; ".join(names)}; }};\n'
                                  for v, names in versions.items()))
        output = Path(work) / soname
        libraries = [directory / 'pengudroid-bionic/libc.so']
        if soname == 'libm.so' and not arm:
            libraries.append('-l:libm.so.6')
        subprocess.run([cc, '-shared', '-nostdlib', '-fPIC', '-Wl,-s,--no-as-needed',
                        '-Wl,-z,now,-z,relro,-z,defs,--hash-style=both',
                        f'-Wl,-soname,{soname},--version-script={script}',
                        '-x', 'assembler', '-', '-x', 'none',
                        *libraries, '-o', output],
                       input='\n'.join(code) + '\n', text=True, check=True)
        readonly_dynamic(output, arch)
        dest = directory / soname
        with dest.open('xb') as f:
            f.write(output.read_bytes())
        dest.chmod(0o644)


def prepare(directory, arch):
    # The Qt stage keeps the prepared platform in lib/*.so, and private
    # APK libraries below lib/<package>/. Never descend into those directories.
    # A guest may inspect any loaded framework dependency, not just its direct
    # imports. Mixing absolute and relative dynamic tables in that graph is
    # unsafe even if the first few lookups succeed.
    bionic = directory / 'pengudroid-bionic'
    if directory.is_symlink() or bionic.is_symlink() or not (directory / 'libandroid.so').is_file():
        raise ValueError(f'{directory}: expected a private platform staging directory')
    readonly_dynamic(bionic / 'libc.so', arch)
    for path in sorted(directory.glob('*.so')):
        readonly_dynamic(path, arch)
    log = [line.split() for line in LOG_EXPORTS.read_text().splitlines()]
    facade(directory, arch, 'liblog.so', [(v, name, '__pengudroid' + name) for v, name in log])
    dl = [('LIBC', name, '__loader_' + name)
          for name in ('dlopen', 'dlclose', 'dlsym', 'dladdr', 'dlerror',
                       'dl_iterate_phdr', 'android_dlopen_ext')]
    dl.extend(('LIBC_N', name, '__loader_' + name)
              for name in ('dlvsym', 'android_get_application_target_sdk_version'))
    if arch == 'armv7hl':
        dl.append(('LIBC', 'dl_unwind_find_exidx', '__pengudroid_dl_unwind_find_exidx'))
    facade(directory, arch, 'libdl.so', dl)
    # ARM guest calls use softfp. Only AArch64 can call the host libm
    # directly, and then only through explicit GLIBC symbol versions.
    math = ('sin cos tan asin acos atan atan2 sinh cosh tanh exp exp2 expm1 '
            'log log2 log10 log1p pow sqrt cbrt fabs floor ceil trunc round '
            'fmod fmin fmax copysign hypot').split()
    names = [name + suffix for name in math for suffix in ('', 'f')]
    facade(directory, arch, 'libm.so', [
        ('LIBC', name, '__pengudroid_math_' + name if arch == 'armv7hl'
         else name + '@GLIBC_2.17') for name in names
    ])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('arch', choices=TARGETS)
    args = parser.parse_args()
    prepare(args.directory, args.arch)
