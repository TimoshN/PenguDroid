"""Extra software decoders for the Android 17 ARM32 Codec2 source build.

Uses only the supplied Android sources, platform DSOs and the NDK. In
particular, libvpx and dav1d ship their generated ARM config headers in AOSP.
"""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import re
import subprocess


DECODERS = ('mp3dec', 'vorbisdec', 'flacdec', 'hevcdec', 'vp8dec', 'vp9dec', 'av1dec_dav1d')


def bp_sources(root, text):
    # Only the literal ARM source lists in Android 17 external/libvpx and
    # external/libdav1d are supported. Do not evaluate Blueprint expressions.
    names = re.findall(r'^\s*"([a-zA-Z0-9_./-]+\.(?:c|S))",?\s*$', text, re.MULTILINE)
    if not names or any('..' in Path(n).parts or n.startswith('/') or not (root/n).is_file()
                        for n in names):
        raise ValueError(f'Unsupported Android.bp source list in {root}')
    return [root / n for n in names]


def listed(root, text, marker):
    _, sep, rest = text.partition(marker)
    if not sep or ']' not in rest:
        raise ValueError(f'Missing {marker} in {root}/Android.bp')
    return bp_sources(root, rest.split(']', 1)[0])


def dav1d_sources(root):
    bp = (root / 'Android.bp').read_text()
    templates = listed(root, bp, 'libdav1d_tmpl_srcs = [')
    for depth in (8, 16):
        block = bp.partition(f'name: "libdav1d_{depth}bit",')[2]
        for src in templates + listed(root, block, 'arm: {'):
            yield src, [f'-DBITDEPTH={depth}']
    block = bp.partition('name: "libdav1d",')[2]
    for src in listed(root, block, 'srcs: [') + listed(root, block, 'arm: {'):
        yield src, []


def build(root, codec2, ndk, out, flags, libraries, jobs, manifest):
    """Build the seven optional plugins; never stage an incomplete group."""
    compiler = ndk / 'toolchains/llvm/prebuilt/linux-x86_64/bin/clang++'
    cxx = [str(compiler), *flags, f'-I{codec2}/components/base/include']
    cc = [str(compiler.with_name('clang')), flags[0], '-O2', '-fPIC', '-fvisibility=hidden',
          *(x for x in flags if x.startswith('-I'))]
    commands = manifest['commands']
    obj = out / 'obj'
    external = root / 'external'
    media = root / 'frameworks/av/media/module/codecs'
    mp3, flacdec = media / 'mp3dec', media / 'flac/dec'
    vorbis, flac = external / 'tremolo', external / 'flac'
    hevc, vpx, dav = (external / name for name in ('libhevc', 'libvpx', 'libdav1d'))
    audio = root / 'system/media/audio_utils/include'
    roots = [mp3, flacdec, vorbis, flac, hevc, vpx, dav, audio]
    for path in roots:
        if not path.is_dir():
            raise ValueError(f'Missing extended decoder input: {path}')

    def run(command):
        commands.append(command)
        subprocess.run(command, check=True)

    def objects(name, inputs, opts):
        batch = []
        outputs = []
        for i, (src, extra) in enumerate(inputs):
            target = str(obj / f'{name}-{i}.o')
            driver = cxx if src.suffix == '.cpp' else cc
            batch.append([*driver, *opts, *extra, '-c', str(src), '-o', target])
            outputs.append(target)
        commands.extend(batch)
        with ThreadPoolExecutor(max_workers=jobs) as pool:
            list(pool.map(lambda cmd: subprocess.run(cmd, check=True), batch))
        return outputs

    def archive(name, inputs, opts):
        lib = out / f'{name}.a'
        files = objects(name, inputs, ['-O3', '-ffunction-sections', '-fdata-sections',
                                     '-marm', '-mfpu=neon', *opts])
        lib.unlink(missing_ok=True)
        run([str(compiler.with_name('llvm-ar')), 'rcs', str(lib), *files])
        return lib

    def link(name, sources, opts, inputs):
        lib = out / f'libcodec2_soft_{name}.so'
        print(f'Building {lib}', flush=True)
        run([*cxx, *opts, '-shared', '-nostdlib++', '-Wl,--no-undefined',
             '-Wl,--allow-shlib-undefined', '-Wl,--gc-sections', '-Wl,--exclude-libs,ALL',
             f'-Wl,-soname,{lib.name}', *map(str, sources), *map(str, inputs),
             *map(str, libraries), '-o', str(lib)])

    def audio_plugin(name, cpp, srcs, opts):
        files = objects(name, ((src, []) for src in srcs), opts)
        link(name + 'dec', [codec2 / 'components' / name / cpp], opts, files)

    audio_plugin('mp3', 'C2SoftMp3Dec.cpp', sorted((mp3/'src').glob('pvmp3_*.cpp')),
                 ['-DOSCL_UNUSED_ARG(x)=(void)(x)', f'-I{mp3}/include', f'-I{mp3}/src'])
    audio_plugin('vorbis', 'C2SoftVorbisDec.cpp', sorted((vorbis/'Tremolo').glob('*.c')),
                 ['-DONLY_C', '-D_GNU_SOURCE', '-funsigned-char', f'-I{vorbis}', f'-I{vorbis}/Tremolo'])
    flac_files = ('bitmath bitreader bitwriter cpu crc fixed float format lpc memory md5 '
                  'stream_decoder stream_encoder stream_encoder_framing window').split()
    audio_plugin('flac', 'C2SoftFlacDec.cpp',
                 [flac / 'src/libFLAC' / (f + '.c') for f in flac_files] + [flacdec / 'FLACDecoder.cpp'],
                 ['-DHAVE_CONFIG_H', '-DFLAC__NO_MD5', '-DFLAC__INTEGER_ONLY_LIBRARY',
                  f'-I{flac}', f'-I{flac}/include', f'-I{flac}/src/libFLAC/include',
                  f'-I{flacdec}', f'-I{audio}'])

    def video_plugin(name, directory, files, opts, lib):
        src = codec2 / 'components' / directory
        link(name, [src / f for f in files], [f'-I{src}', f'-I{codec2}/sfplugin/utils', *opts],
             [obj / 'Codec2Mapper.o', lib])

    # Android.bp explicitly requires ARM, not Thumb: some NEON routines
    # return to an ARM-mode caller and fail on the second frame otherwise.
    build_dir = out / 'hevc-build'
    run(['cmake', '-S', str(hevc), '-B', str(build_dir), '-G', 'Ninja',
         f'-DCMAKE_TOOLCHAIN_FILE={ndk}/build/cmake/android.toolchain.cmake',
         '-DANDROID_ABI=armeabi-v7a', '-DANDROID_PLATFORM=android-29', '-DANDROID_STL=none',
         '-DANDROID_ARM_MODE=arm', '-DCMAKE_C_FLAGS=-fno-tree-vectorize', '-DSYSTEM_NAME=Android',
         '-DSYSTEM_PROCESSOR=aarch32', '-DCMAKE_BUILD_TYPE=Release', '-DCMAKE_POSITION_INDEPENDENT_CODE=ON'])
    run(['cmake', '--build', str(build_dir), '--target', 'libhevcdec', '-j', str(jobs)])
    video_plugin('hevcdec', 'hevc', ['C2SoftHevcDec.cpp'],
                 [f'-I{hevc}/common', f'-I{hevc}/decoder'], build_dir / 'libhevcdec.a')
    bp = (vpx / 'Android.bp').read_text()
    srcs = [(src, []) for kind in ('c', 'asm')
            for src in listed(vpx, bp, f'libvpx_arm_neon_{kind}_srcs = [')]
    lib = archive('vpx', srcs, [f'-I{vpx}', f'-I{vpx}/config/arm-neon'])
    for name in ('vp8dec', 'vp9dec'):
        video_plugin(name, 'vpx', ['C2SoftVpxDec.cpp'],
                     [f'-I{vpx}'] + (['-DVP9'] if name == 'vp9dec' else []), lib)
    lib = archive('dav1d', dav1d_sources(dav),
                  ['-D_FILE_OFFSET_BITS=64', '-D_ISOC99_SOURCE', '-ffast-math', '-std=c99',
                   f'-I{dav}', *(f'-I{dav}/{d}' for d in
                                 ('include', 'include/common', 'include/dav1d', 'src', 'src/arm', 'config/arm32'))])
    video_plugin('av1dec_dav1d', 'dav1d', ['C2SoftDav1dDec.cpp', 'C2SoftDav1dDump.cpp'],
                 [f'-I{dav}/include', '-DCODECNAME="c2.android.av1-dav1d.decoder"'], lib)
    return roots
