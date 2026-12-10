#!/usr/bin/env python3
"""Resolve the `name+0xoffset` addresses of native late-frame samples to functions.

usage: symbolize-samples.py LAUNCHLOG [--summary]

Reads `[late-frame-native]` lines of the late-frame watchdog, finds every
library by name in the search directories (payload, droid-hybris, vendor,
the Android 17 sysroot, the Rust build), and resolves the offsets with
llvm-symbolizer. Prints the samples with function names and, with --summary,
the most common program counters per thread."""
import collections, os, re, subprocess, sys

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..')
BUILD = os.path.join(ROOT, 'target', 'aarch64-unknown-linux-gnu', 'release')
SEARCH = [
    os.path.join(ROOT, 'target', 'aurora', 'fps110', 'pkg455', 'rpm', 'BUILD', 'pengudroid-aurora', 'usr', 'share', 'io.github.denizomer10.MaxNext', 'lib'),
    os.path.join(ROOT, 'target', 'aurora', 'symbols', 'hybris'),
    os.path.join(ROOT, 'target', 'aurora', 'symbols', 'vendor'),
    os.path.join(ROOT, 'target', 'aurora', 'symbols'),
    os.path.join(ROOT, 'target', 'aurora', 'android17-arm64-full', 'android17-arm64', 'system', 'lib64'),
    os.path.join(ROOT, 'target', 'aurora', 'android17-arm64-full', 'android17-arm64', 'apex', 'com.android.vndk.v31', 'lib64'),
    BUILD,
]
ADDR2LINE = os.environ.get('ADDR2LINE', 'aarch64-linux-gnu-addr2line')
MINI = os.path.join(ROOT, 'target', 'aurora', 'symbols', 'mini')
FRAME = re.compile(r'^(\S+)\+0x([0-9a-f]+)$')

def find(name):
    for d in SEARCH:
        p = os.path.join(d, name)
        if os.path.exists(p):
            return p
    return None

def with_symbols(path, name):
    """Android's system libraries carry `.gnu_debugdata`, an xz-compressed
    mini symbol table that addr2line reads once extracted; stripped libraries
    (glibc, the GPU driver) resolve to their nearest exported symbol."""
    out = os.path.join(MINI, name)
    if os.path.exists(out):
        return out
    section = subprocess.run(['aarch64-linux-gnu-readelf', '-S', path], capture_output=True, text=True).stdout
    if '.gnu_debugdata' in section:
        os.makedirs(MINI, exist_ok=True)
        xz = out + '.xz'
        subprocess.run(['aarch64-linux-gnu-objcopy', '--dump-section', '.gnu_debugdata=' + xz, path, os.devnull],
                       capture_output=True)
        with open(xz, 'rb') as f, open(out, 'wb') as g:
            g.write(subprocess.run(['xz', '-dc'], stdin=f, capture_output=True).stdout)
        os.remove(xz)
        return out
    return path

def resolve(lib, offsets):
    path = find(lib)
    if not path or not offsets:
        return {}
    path = with_symbols(path, lib)
    unique = sorted(set(offsets))
    out = subprocess.run([ADDR2LINE, '-f', '-i', '-C', '-e', path],
                         input='\n'.join(f'0x{o:x}' for o in unique), capture_output=True, text=True).stdout
    lines = out.splitlines()
    names = {}
    # One "function" line per address when -i finds no inlining; take the
    # function paired with each "??:?" location line.
    funcs = [lines[i] for i in range(0, len(lines) - 1, 2)]
    for o, f in zip(unique, funcs):
        names[o] = f.strip() or '?'
    return names

def main():
    args = [a for a in sys.argv[1:] if not a.startswith('--')]
    summary = '--summary' in sys.argv
    needed = collections.defaultdict(set)
    samples = []
    for line in open(args[0], errors='replace'):
        if '[late-frame-native]' not in line:
            continue
        samples.append(line.rstrip())
        for frame in line.split(': ', 1)[-1].split(' | '):
            m = FRAME.match(frame.strip())
            if m:
                needed[m.group(1)].add(int(m.group(2), 16))
    names = {lib: resolve(lib, offs) for lib, offs in needed.items()}
    missing = sorted(lib for lib in needed if lib not in names or not names[lib])
    if missing:
        print('unresolved libraries:', ' '.join(missing), file=sys.stderr)
    def sym(frame):
        m = FRAME.match(frame.strip())
        if not m:
            return frame
        return f"{m.group(1)}:{names.get(m.group(1), {}).get(int(m.group(2), 16), '?')}+0x{m.group(2)}"
    pcs = collections.defaultdict(collections.Counter)
    chains = collections.Counter()
    per_stall = collections.OrderedDict()
    stall = None
    for line in open(args[0], errors='replace'):
        if line.startswith('[late-frame] no frame for'):
            stall = collections.Counter()
            per_stall[line.strip()] = stall
        elif '[late-frame-native]' in line:
            s = line.rstrip()
            head, chain = s.split(': ', 1)
            thread = head.split()[3]
            funcs = [sym(f) for f in chain.split(' | ')]
            pcs[thread][funcs[0].split('+')[0]] += 1
            chains[(thread, ' | '.join(f.split('+')[0] for f in funcs[:6]))] += 1
            if stall is not None:
                stall[(thread, funcs[0].split('+')[0], ' | '.join(f.split('+')[0] for f in funcs[1:3]))] += 1
            if not summary:
                print(head + ': ' + ' | '.join(funcs))
    if summary:
        print('per stall (pc and two callers, by thread):')
        for header, counter in per_stall.items():
            print(' ', header[:70])
            for (thread, pc, callers), n in counter.most_common(3):
                print(f'      {n:3d} {thread}: {pc} <- {callers}')
        for thread, counter in pcs.items():
            print(f'{thread}: {sum(counter.values())} samples; program counter:')
            for name, n in counter.most_common(8):
                print(f'  {n:4d}  {name}')
        print('most common chains (6 frames):')
        for (thread, chain), n in chains.most_common(12):
            print(f'  {n:4d}  {thread}: {chain}')

if __name__ == '__main__':
    main()
