"""Adapt the private Android 17 compiler to Aurora's kernel and app sandbox.

The static Android loader has its own copy of arc4random, used before any
shared objects are loaded. The compiler then uses the copy in Bionic libc.
Only adapt the two private copies from the tested Android 17 multilib GSI.
"""
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile


# Fail closed on a different GSI: recheck the ABI and internal callers first.
INPUTS = {
    'arm': {
        'ld-android.so': '1e84b3cfb958bcfe8fcd8592fbb1df08b1357c823375d411391514d09464a6e9',
        'libc.so': '928f970b00239ef1d05d08b5b20c00ed6f0827e0d058aae0cd59e98354f1743d',
    },
    'arm64': {
        'ld-android.so': 'b44fa2ace450ac406fe48dad2b021e595293bf490d19b6417fba5cdde0957b20',
        'libc.so': 'f31b2fe2590ffe428bfe65c02b0887864eeeb1323f41177b88760f1d345144ee',
    },
}


def keep_host_personality(data, init):
    """Omit only Bionic's optional ARM32 uname compatibility request.

    Sailjail denies personality(), including the read-only query. dex2oat
    already has --instruction-set=arm. Keep the host personality, all
    AT_SECURE initialization and the syscall wrapper itself unchanged.
    """
    # Thumb-2, after the last store of the loader's startup flags. Both
    # calls belong to the PER_LINUX32 tail of __libc_init_AT_SECURE.
    calls = bytes.fromhex('19f076e8 411c 15d0 0821 61f30700 19f070e8')
    epilogue = bytes.fromhex('bde8f081')  # pop.w {r4-r8, pc}
    pos = init + 0x19c
    if data[pos:pos + 26] != calls + bytes.fromhex('0130 18bf') + epilogue:
        raise ValueError('unexpected Android 17 ARM32 personality setup')
    # Return at the start of the optional tail, before either syscall.
    data[pos:pos + len(epilogue)] = epilogue


def adapt_bionic(path, isa):
    data = bytearray(path.read_bytes())
    if hashlib.sha256(data).hexdigest() != INPUTS[isa][path.name]:
        raise ValueError(f'unsupported Android 17 {isa} compiler input: {path.name}')
    thumb = isa == 'arm'
    target = 'arm-linux-gnueabihf-' if thumb else 'aarch64-linux-gnu-'
    flags = ['-march=armv7-a', '-mthumb', '-mfloat-abi=soft'] if thumb else ['-march=armv8-a']
    prefix = '__dl_' if path.name == 'ld-android.so' else ''
    symbols = {}
    layout = subprocess.check_output(['readelf', '-Wls', path], text=True, env={**os.environ, 'LC_ALL': 'C'})
    for line in layout.splitlines():
        fields = line.split()
        if fields[:1] == ['LOAD'] and 'E' in fields[6:]:
            offset, start, size = (int(fields[i], 16) for i in (1, 2, 4))
        if len(fields) == 8 and fields[3] == 'FUNC' and fields[6] != 'UND':
            symbols[fields[7]] = (int(fields[1], 16), int(fields[2]))

    def address(name):
        value, length = symbols[prefix + name]
        if bool(value & 1) != thumb or not start <= (value & ~1) < value + length <= start + size:
            raise ValueError(f'unexpected {isa} code range for {name}')
        return value & ~1

    if thumb and path.name == 'ld-android.so':
        init = address('_Z21__libc_init_AT_SECUREPPc')
        keep_host_personality(data, offset + init - start)

    # Let the target linker resolve PC-relative calls. ARM32 needs Thumb
    # function symbols, not absolute --defsym values (which emit ARM BLX).
    refs = '.syntax unified\n.thumb\n' if thumb else ''
    for name in ('getentropy', 'abort'):
        directive = '.thumb_set' if thumb else '.set'
        refs += f'.global {name}\n.type {name}, %function\n{directive} {name}, {address(name):#x}\n'
    entries = {'.entropy_word': 'arc4random', '.entropy_buf': 'arc4random_buf'}
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        (work / 'refs.S').write_text(refs + '.section .note.GNU-stack,"",%progbits\n')
        source = Path(__file__).resolve().parent / 'art/dex2oat-entropy.c'
        subprocess.run([target + 'gcc', *flags, '-Os', '-ffreestanding', '-fno-stack-protector',
                        '-fno-unwind-tables', '-fno-asynchronous-unwind-tables', '-static', '-nostdlib',
                        '-Wl,--build-id=none,-e,arc4random',
                        *(f'-Wl,--section-start={section}={address(name):#x}' for section, name in entries.items()),
                        'refs.S', source, '-o', 'entropy'], cwd=work, check=True)
        for section, name in entries.items():
            subprocess.run([target + 'objcopy', '-O', 'binary', '-j', section, 'entropy', 'body'],
                           cwd=work, check=True)
            body = (work / 'body').read_bytes()
            if not 0 < len(body) <= symbols[prefix + name][1]:
                raise ValueError(f'{isa} {name} replacement does not fit')
            pos = offset + address(name) - start
            data[pos:pos + len(body)] = body
    path.write_bytes(data)
