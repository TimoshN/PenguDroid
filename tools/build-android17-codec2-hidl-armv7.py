#!/usr/bin/env python3
"""Build an experimental ARM32 Codec2 HIDL adapter from supplied AOSP sources.

This builds the API-37 APEX variant, not the vendor/plugin variant. It does not
fetch sources, transform libraries, package an RPM, enable Codec2, or install
anything on a device. Native-load and C++ ABI checks remain necessary.

Example inputs are documented in docs/AURORA_QT_HOST.md. --include can be
repeated for generated HIDL and platform headers; the NDK alone lacks these.
"""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess

SOURCES = ('Component.cpp', 'ComponentInterface.cpp', 'ComponentStore.cpp',
           'Configurable.cpp', 'InputBufferManager.cpp', 'types.cpp')
# frameworks/av/media/codec2/hal/hidl/1.0/utils/Android.bp, APEX variant.
DEPENDENCIES = (
    'android.hardware.graphics.bufferqueue@1.0',
    'android.hardware.graphics.bufferqueue@2.0',
    'android.hardware.graphics.common@1.0', 'android.hardware.media@1.0',
    'android.hardware.media.bufferpool@2.0', 'android.hardware.media.c2@1.0',
    'android.hardware.media.omx@1.0', 'libbase', 'libcodec2',
    'libcodec2_hal_common', 'libcodec2_vndk', 'libcutils', 'libhidlbase',
    'liblog', 'libstagefright_bufferpool@2.0.1', 'libui', 'libutils', 'libc++', 'libdmabufheap',
)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def arm32_library(system, name):
    candidates = [system / 'apex/com.android.media.swcodec/lib' / (name + '.so'),
                  system / 'lib' / (name + '.so')]
    path = next((p for p in candidates if p.is_file()), None)
    if path is None:
        raise ValueError(f'Missing ARM32 library: {name}')
    header = path.read_bytes()[:20]
    if (header[:6] != b'\x7fELF\x01\x01'
            or int.from_bytes(header[18:20], 'little') != 40):
        raise ValueError(f'Not a little-endian ELF32 ARM library: {path}')
    return path


def prepare_avc_source(source, build_dir):
    """Generate the ARMv7 call-site bridge without modifying upstream sources."""
    text = source.read_text()
    replacements = (
        ('#include "C2SoftAvcDec.h"',
         '#include "C2SoftAvcDec.h"\n#include "codec2-armv7-avc-bridge.h"'),
        ('mDecHandle->pv_fxns = (void *)ivdec_api_function;',
         'mDecHandle->pv_fxns = (void *)ih264d_api_function;'),
        ('uint32_t workIndex = work->input.ordinal.frameIndex.peeku() & 0xFFFFFFFF;',
         'uint32_t workIndex = work->input.ordinal.frameIndex.peeku() & 0xFFFFFFFF;\n'
         '    const PengudroidAvcWork pdWork{work->input.ordinal.timestamp.peekll(), workIndex};'),
        ('nsecs_t delay = mTimeStart - mTimeEnd;\n'
         '            (void) ivdec_api_function(mDecHandle, &s_h264d_decode_ip, &s_h264d_decode_op);',
         'nsecs_t delay = mTimeStart - mTimeEnd;\n'
         '            (void) pengudroid_avc_call(mDecHandle, &s_h264d_decode_ip,\n'
         '                                       &s_h264d_decode_op, &pdWork);'),
    )
    for before, after in replacements:
        if text.count(before) != 1:
            raise ValueError(f'Unsupported ARMv7 AVC source at: {before}')
        text = text.replace(before, after)
    build_dir.mkdir(parents=True, exist_ok=True)
    generated = build_dir / source.name
    generated.write_text(text)
    return generated


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--ndk', type=Path, required=True)
    parser.add_argument('--codec2', type=Path, required=True,
                        help='frameworks/av/media/codec2 directory')
    parser.add_argument('--system', type=Path, required=True,
                        help='original multilib GSI system directory')
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--include', type=Path, action='append', default=[])
    parser.add_argument('--creation-smoke-test', action='store_true',
                        help='also build the real RAW decoder and private creation probe')
    parser.add_argument('--libavc', type=Path,
                        help='also build AVC from this external/libavc source tree; requires '
                             '--creation-smoke-test and media_plugin/openmax/stagefright includes')
    parser.add_argument('--jobs', type=int, default=4)
    args = parser.parse_args()
    if args.libavc and not args.creation_smoke_test:
        parser.error('--libavc requires --creation-smoke-test')
    if args.jobs < 1:
        parser.error('--jobs must be positive')
    root = Path(__file__).resolve().parent.parent
    codec2, system, out = (p.resolve() for p in (args.codec2, args.system, args.out))
    compiler = args.ndk.resolve() / 'toolchains/llvm/prebuilt/linux-x86_64/bin/clang++'
    source_dir = codec2 / 'hal/hidl/1.0/utils'
    includes = [source_dir / 'include', codec2 / 'hal/common/include',
                codec2 / 'core/include', codec2 / 'vndk/include',
                codec2 / 'vndk/internal', *(p.resolve() for p in args.include)]
    sources = [source_dir / name for name in SOURCES]
    sources.append(root / 'tools/diagnostics/codec2-armv7-runtime.cpp')
    for path in [compiler, *sources, *includes]:
        if not path.exists():
            parser.error(f'Missing input: {path}')
    try:
        libraries = [arm32_library(system, name) for name in DEPENDENCIES]
        test_libraries = ([arm32_library(system, 'libcodec2_soft_common'),
                           arm32_library(system, 'libstagefright_foundation'),
                           arm32_library(system, 'libdmabufheap')]
                          if args.creation_smoke_test else [])
    except ValueError as error:
        parser.error(str(error))
    out.mkdir(parents=True, exist_ok=True)
    (out / 'obj').mkdir(exist_ok=True)
    flags = ['--target=armv7a-linux-androideabi29', '-std=c++17',
             '-fno-rtti', '-fno-exceptions', '-D__ANDROID_APEX__',
             '-include', str(root / 'tools/diagnostics/codec2-platform-libcxx.h'),
             '-O2', '-fPIC', *(f'-I{path}' for path in includes)]
    commands = []
    objects = []
    for source in sources:
        obj = out / 'obj' / (source.stem + '.o')
        commands.append([str(compiler), *flags, '-c', str(source), '-o', str(obj)])
        objects.append(obj)
    library = out / 'libcodec2_hidl@1.0.so'
    commands.append([str(compiler), '--target=armv7a-linux-androideabi29',
                     '-shared', '-nostdlib++', '-Wl,--no-undefined',
                     # Our objects must resolve; transitive GSI DSOs are
                     # checked by RTLD_NOW against the prepared runtime.
                     '-Wl,--allow-shlib-undefined',
                     '-Wl,-soname,libcodec2_hidl@1.0.so',
                     *(str(p) for p in objects), *(str(p) for p in libraries),
                     '-o', str(library)])
    test_sources = []
    test_outputs = []
    if args.creation_smoke_test:
        raw_source = codec2 / 'components/raw/C2SoftRawDec.cpp'
        probe_source = root / 'tools/diagnostics/check-codec2-create.cpp'
        test_sources = [raw_source, probe_source,
                        root / 'tools/diagnostics/codec2-decode-probe.h']
        for path in test_sources:
            if not path.is_file():
                parser.error(f'Missing smoke-test source: {path}')
        raw_obj, probe_obj = out / 'obj/rawdec.o', out / 'obj/create-probe.o'
        raw_library, probe_library = out / 'libcodec2_soft_rawdec.so', out / 'create-probe.so'
        commands.extend([
            [str(compiler), *flags, f'-I{codec2 / "components/base/include"}',
             '-c', str(raw_source), '-o', str(raw_obj)],
            [str(compiler), '--target=armv7a-linux-androideabi29', '-shared',
             '-nostdlib++', '-Wl,--no-undefined', '-Wl,--allow-shlib-undefined',
             '-Wl,-soname,libcodec2_soft_rawdec.so', str(raw_obj),
             *(str(p) for p in test_libraries), *(str(p) for p in libraries),
             '-o', str(raw_library)],
            [str(compiler), *flags, '-c', str(probe_source), '-o', str(probe_obj)],
            [str(compiler), '--target=armv7a-linux-androideabi29', '-shared',
             '-nostdlib++', '-Wl,--no-undefined', '-Wl,--allow-shlib-undefined',
             str(probe_obj), str(library), *(str(p) for p in test_libraries),
             *(str(p) for p in libraries),
             '-o', str(probe_library)],
        ])
        test_outputs = [raw_library, probe_library]
    libavc_sources = []
    if args.libavc:
        libavc = args.libavc.resolve()
        for path in [libavc / 'CMakeLists.txt', libavc / 'decoder/ih264d_api.c']:
            if not path.is_file():
                parser.error(f'Missing libavc input: {path}')
        libavc_build = out / 'libavc-build'
        # Only the C/assembly decoder archive is used, never an NDK C++ runtime.
        commands[:0] = [
            ['cmake', '-S', str(libavc), '-B', str(libavc_build), '-G', 'Ninja',
             f'-DCMAKE_TOOLCHAIN_FILE={args.ndk.resolve() / "build/cmake/android.toolchain.cmake"}',
             '-DANDROID_ABI=armeabi-v7a', '-DANDROID_PLATFORM=android-29',
             '-DANDROID_STL=none', '-DSYSTEM_NAME=Android', '-DSYSTEM_PROCESSOR=aarch32',
             '-DCMAKE_BUILD_TYPE=Release', '-DCMAKE_POSITION_INDEPENDENT_CODE=ON',
             '-DCMAKE_EXPORT_COMPILE_COMMANDS=ON'],
            ['cmake', '--build', str(libavc_build), '--target', 'libavcdec',
             '-j', str(args.jobs)],
        ]
        avc_source = codec2 / 'components/avc/C2SoftAvcDec.cpp'
        mapper_source = codec2 / 'sfplugin/utils/Codec2Mapper.cpp'
        for path in [avc_source, mapper_source]:
            if not path.is_file():
                parser.error(f'Missing AVC input: {path}')
        try:
            avc_generated = prepare_avc_source(avc_source, out / 'avc-source')
        except ValueError as error:
            parser.error(str(error))
        test_sources.extend([avc_source, avc_generated, mapper_source,
                             root / 'tools/diagnostics/codec2-armv7-avc-bridge.h'])
        avc_obj, mapper_obj = out / 'obj/avcdec.o', out / 'obj/Codec2Mapper.o'
        avc_flags = [*flags, f'-I{avc_source.parent}', f'-I{root / "tools/diagnostics"}',
                     f'-I{codec2 / "components/base/include"}', f'-I{codec2 / "sfplugin/utils"}',
                     f'-I{libavc / "common"}', f'-I{libavc / "decoder"}']
        avc_library = out / 'libcodec2_soft_avcdec.so'
        commands.extend([
            [str(compiler), *avc_flags, '-c', str(avc_generated), '-o', str(avc_obj)],
            [str(compiler), *avc_flags, '-c', str(mapper_source), '-o', str(mapper_obj)],
            [str(compiler), '--target=armv7a-linux-androideabi29', '-shared',
             '-nostdlib++', '-Wl,--no-undefined', '-Wl,--allow-shlib-undefined',
             '-Wl,-soname,libcodec2_soft_avcdec.so', str(avc_obj), str(mapper_obj),
             str(libavc_build / 'libavcdec.a'),
             *(str(p) for p in test_libraries), *(str(p) for p in libraries),
             '-o', str(avc_library)],
        ])
        test_outputs.append(avc_library)
        libavc_sources = sorted(p for p in libavc.rglob('*')
                                if p.is_file() and '.git' not in p.parts)
    manifest = {
        'experimental': True, 'variant': 'API-37 APEX ARM32',
        'source_files': {str(p): digest(p) for p in [*sources, *test_sources]},
        'dependency_files': {str(p): digest(p) for p in [*libraries, *test_libraries]},
        'libavc_source_files': {str(p): digest(p) for p in libavc_sources},
        'compiler': subprocess.check_output([str(compiler), '--version'], text=True),
        'include_directories': [str(p) for p in includes],
        'commands': commands,
    }
    for command in commands:
        print('Building', command[-1], flush=True)
        subprocess.run(command, check=True)
    manifest['output_sha256'] = digest(library)
    manifest['smoke_test_output_sha256'] = {str(p): digest(p) for p in test_outputs}
    (out / 'build-manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
    print(f'Experimental library: {library}')


if __name__ == '__main__':
    main()
