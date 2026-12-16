#!/usr/bin/env python3
"""Build an experimental ARM32 Codec2 HIDL adapter from supplied AOSP sources.

This builds the API-37 APEX variant, not the vendor/plugin variant. It does not
fetch sources, transform libraries, package an RPM, enable Codec2, or install
anything on a device. Native-load and C++ ABI checks remain necessary.

Example inputs are documented in docs/AURORA_QT_HOST.md. --include can be
repeated for generated HIDL and platform headers; the NDK alone lacks these.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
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


def prepare_avc_encoder(source, build_dir):
    """Use libavc's worker pool and real-time preset on the ARMv7 camera path."""
    text = source.read_text()
    include = '#include <android_media_swcodec_flags.h>'
    flag = 'android::media::swcodec::flags::avc_keep_threads_active()'
    preset = 'mEncSpeed = DEFAULT_ENC_SPEED;'
    if any(text.count(marker) != 1 for marker in (include, flag, preset)):
        raise ValueError(f'Unsupported AVC encoder flag layout: {source}')
    build_dir.mkdir(parents=True, exist_ok=True)
    generated = build_dir / source.name
    # Android's aconfig service isn't available here. Reuse sleeping
    # libavc workers rather than creating/joining them on every picture.
    # IVE_FAST retains half-pixel search and deblocking.
    generated.write_text(text.replace(include, '').replace(flag, 'true')
                         .replace(preset, 'mEncSpeed = IVE_FAST;'))
    return generated


def prepare_store_source(source, build_dir):
    """Describe real decoder params from the reflector the factories use."""
    text = source.read_text()
    marker = '    mParamReflectors.push_back(mStore->getParamReflector());\n'
    platform = '    std::shared_ptr<C2ComponentStore> platformStore = android::GetCodec2PlatformComponentStore();'
    if text.count(marker) != 1 or text.count(platform) != 1:
        raise ValueError(f'Unsupported Codec2 ComponentStore source: {source}')
    # The stock accessor holds only a weak_ptr. Retain the actual store, not
    # just its reflector, so a later factory can obtain that same reflector.
    text = text.replace(platform, '    static const ' + platform.strip())
    # GetTestComponentStore has a different reflector. Share the real
    # descriptors, not the stock store's unfiltered codec list.
    extra = ('    if (platformStore && platformStore != mStore) {\n'
             '        mParamReflectors.push_back(platformStore->getParamReflector());\n'
             '    }\n')
    build_dir.mkdir(parents=True, exist_ok=True)
    generated = build_dir / source.name
    generated.write_text(text.replace(marker, marker + extra))
    return generated


def aac_commands(compiler, flags, codec2, aac, out, libraries, recording):
    """Use AOSP FDK and its Codec2 client, never an ARM64 or NDK C++ DSO."""
    cpp = aac / 'cpp'
    components = [codec2 / 'components/aac' / name
                  for name in ('C2SoftAacDec.cpp', 'DrcPresModeWrap.cpp')]
    if not (cpp / 'libAACdec/include/aacdecoder_lib.h').is_file():
        raise ValueError(f'Missing external/aac FDK headers: {cpp}')
    encoder = codec2 / 'components/aac/C2SoftAacEnc.cpp'
    for path in [*components, *([encoder] if recording else [])]:
        if not path.is_file():
            raise ValueError(f'Missing AAC component source: {path}')
    sources = sorted(cpp.glob('*/src/*.cpp'))
    includes = sorted(path for path in cpp.glob('*/include') if path.is_dir())
    fdk_flags = [*flags, '-DSUPPRESS_BUILD_DATE_INFO', *(f'-I{path}' for path in includes)]
    common_link = [str(compiler), '--target=armv7a-linux-androideabi29', '-shared',
                   '-nostdlib++', '-Wl,--no-undefined', '-Wl,--allow-shlib-undefined']
    fdk, plugin = out / 'libFraunhoferAAC.so', out / 'libcodec2_soft_aacdec.so'
    fdk_objects = [out / 'obj' / f'fdk-{path.parent.parent.name}-{path.stem}.o' for path in sources]
    comp_objects = [out / 'obj' / (path.stem + '.o') for path in components]
    compile_commands = [[str(compiler), *fdk_flags, '-c', str(src), '-o', str(obj)]
                        for src, obj in zip(sources, fdk_objects)]
    compile_commands += [[str(compiler), *fdk_flags, f'-I{codec2 / "components/base/include"}',
                          f'-I{codec2 / "sfplugin/utils"}', '-c', str(src), '-o', str(obj)]
                         for src, obj in zip(components, comp_objects)]
    links = [
        [*common_link, f'-Wl,-soname,{fdk.name}', *(str(p) for p in fdk_objects),
         *(str(p) for p in libraries if p.name in ('liblog.so', 'libc++.so')), '-o', str(fdk)],
        [*common_link, f'-Wl,-soname,{plugin.name}', *(str(p) for p in comp_objects),
         str(fdk), *(str(p) for p in libraries), '-o', str(plugin)],
    ]
    inputs = sorted(path for path in cpp.rglob('*') if path.is_file())
    inputs += sorted(path for path in components[0].parent.iterdir() if path.is_file())
    outputs = [fdk, plugin]
    if recording:
        # Each component defines CreateCodec2Factory: keep the encoder in
        # its own DSO but reuse the same FDK implementation as the decoder.
        obj = out / 'obj/C2SoftAacEnc.o'
        encoder_lib = out / 'libcodec2_soft_aacenc.so'
        compile_commands.append([str(compiler), *fdk_flags, f'-I{codec2 / "components/base/include"}',
                                 '-c', str(encoder), '-o', str(obj)])
        links.append([*common_link, f'-Wl,-soname,{encoder_lib.name}', str(obj), str(fdk),
                      *(str(p) for p in libraries), '-o', str(encoder_lib)])
        outputs.append(encoder_lib)
    return compile_commands, links, inputs, outputs


def run_command(command):
    print('Building', command[-1], flush=True)
    subprocess.run(command, check=True)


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
    parser.add_argument('--aac', type=Path, help='also build AAC from this AOSP external/aac tree; '
                        'requires --creation-smoke-test')
    parser.add_argument('--opus', type=Path, help='build Opus decoder from external/libopus')
    parser.add_argument('--extended-decoders', type=Path, metavar='AOSP_ROOT',
                        help='also build MP3, Vorbis, FLAC, HEVC, VP8, VP9 and dav1d AV1; '
                             'requires --libavc and --aac')
    parser.add_argument('--playback-only', action='store_true',
                        help='omit AVC/AAC encoders when both source trees are supplied')
    parser.add_argument('--jobs', type=int, default=4)
    args = parser.parse_args()
    if (args.libavc or args.aac or args.opus) and not args.creation_smoke_test:
        parser.error('--libavc/--aac/--opus require --creation-smoke-test')
    if args.extended_decoders and not (args.libavc and args.aac):
        parser.error('--extended-decoders requires --libavc and --aac')
    recording = bool(args.libavc and args.aac and not args.playback_only)
    if args.jobs < 1:
        parser.error('--jobs must be positive')
    root = Path(__file__).resolve().parent.parent
    codec2, system, out = (p.resolve() for p in (args.codec2, args.system, args.out))
    compiler = args.ndk.resolve() / 'toolchains/llvm/prebuilt/linux-x86_64/bin/clang++'
    source_dir = codec2 / 'hal/hidl/1.0/utils'
    includes = [source_dir / 'include', codec2 / 'hal/common/include',
                codec2 / 'core/include', codec2 / 'vndk/include',
                codec2 / 'vndk/internal', *(p.resolve() for p in args.include)]
    upstream_store = source_dir / 'ComponentStore.cpp'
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
    try:
        sources[sources.index(upstream_store)] = prepare_store_source(upstream_store, out / 'hidl-source')
    except ValueError as error:
        parser.error(str(error))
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
                        root / 'tools/diagnostics/codec2-decode-probe.h',
                        root / 'tools/diagnostics/codec2-encode-probe.h']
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
        # Use the C/assembly archives, never an NDK C++ runtime.
        commands[:0] = [
            ['cmake', '-S', str(libavc), '-B', str(libavc_build), '-G', 'Ninja',
             f'-DCMAKE_TOOLCHAIN_FILE={args.ndk.resolve() / "build/cmake/android.toolchain.cmake"}',
             '-DANDROID_ABI=armeabi-v7a', '-DANDROID_PLATFORM=android-29',
             '-DANDROID_STL=none', '-DSYSTEM_NAME=Android', '-DSYSTEM_PROCESSOR=aarch32',
             '-DCMAKE_BUILD_TYPE=Release', '-DCMAKE_POSITION_INDEPENDENT_CODE=ON',
             '-DCMAKE_EXPORT_COMPILE_COMMANDS=ON'],
            ['cmake', '--build', str(libavc_build), '--target', 'libavcdec',
             *(['libavcenc'] if recording else []), '-j', str(args.jobs)],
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
        if recording:
            encoder = codec2 / 'components/avc/C2SoftAvcEnc.cpp'
            if not encoder.is_file():
                parser.error(f'Missing AVC encoder: {encoder}')
            # RGB -> planar conversion and C2GraphicView helpers are in the
            # 32-bit APEX's sfplugin utility library, not the decoder plugin.
            utils = arm32_library(system, 'libsfplugin_ccodec_utils')
            try:
                enc_generated = prepare_avc_encoder(encoder, out / 'avc-source')
            except (OSError, ValueError) as error:
                parser.error(str(error))
            enc_obj = out / 'obj/avcenc.o'
            enc_lib = out / 'libcodec2_soft_avcenc.so'
            commands.extend([
                [str(compiler), *flags, f'-I{codec2 / "components/base/include"}',
                 f'-I{codec2 / "sfplugin/utils"}', f'-I{libavc / "common"}',
                 f'-I{libavc / "encoder"}', f'-I{encoder.parent}',
                 '-c', str(enc_generated), '-o', str(enc_obj)],
                [str(compiler), '--target=armv7a-linux-androideabi29', '-shared',
                 '-nostdlib++', '-Wl,--no-undefined', '-Wl,--allow-shlib-undefined',
                 f'-Wl,-soname,{enc_lib.name}', str(enc_obj), str(mapper_obj),
                 str(libavc_build / 'libavcenc.a'), str(utils),
                 *(str(p) for p in test_libraries), *(str(p) for p in libraries),
                 '-o', str(enc_lib)],
            ])
            test_sources.extend([encoder, enc_generated, utils])
            test_outputs.append(enc_lib)
        libavc_sources = sorted(p for p in libavc.rglob('*')
                                if p.is_file() and '.git' not in p.parts)
    if args.opus:
        opus = args.opus.resolve()
        plugin = codec2 / 'components/opus/C2SoftOpusDec.cpp'
        for path in [opus / 'CMakeLists.txt', opus / 'include/opus.h', plugin]:
            if not path.is_file():
                parser.error(f'Missing Opus input: {path}')
        build = out / 'opus-build'
        opus_lib = out / 'libcodec2_soft_opusdec.so'
        commands.extend([
            ['cmake', '-S', str(opus), '-B', str(build), '-G', 'Ninja',
             f'-DCMAKE_TOOLCHAIN_FILE={args.ndk.resolve() / "build/cmake/android.toolchain.cmake"}',
             '-DANDROID_ABI=armeabi-v7a', '-DANDROID_PLATFORM=android-29', '-DANDROID_STL=none',
             '-DCMAKE_BUILD_TYPE=Release', '-DCMAKE_POSITION_INDEPENDENT_CODE=ON',
             # Android 17's celt/stack_alloc.h requires the NEON padding
             # supplied by external/libopus/Android.bp but not by CMake.
             '-DCMAKE_C_FLAGS=-DSIMD_EXTRA_ALLOC_BYTES=16',
             '-DBUILD_SHARED_LIBS=OFF', '-DOPUS_BUILD_SHARED_LIBRARY=OFF'],
            ['cmake', '--build', str(build), '--target', 'opus', '-j', str(args.jobs)],
            [str(compiler), *flags, f'-I{codec2 / "components/base/include"}',
             f'-I{opus / "include"}', '-shared', '-nostdlib++', '-Wl,--no-undefined',
             '-Wl,--allow-shlib-undefined', '-Wl,--exclude-libs,libopus.a',
             f'-Wl,-soname,{opus_lib.name}', str(plugin),
             str(build / 'libopus.a'), *(str(p) for p in test_libraries),
             *(str(p) for p in libraries), '-o', str(opus_lib)],
        ])
        test_sources.append(plugin)
        test_sources.extend(p for p in sorted(opus.rglob('*')) if p.is_file() and '.git' not in p.parts)
        test_outputs.append(opus_lib)
    aac_builds, aac_links, aac_sources, aac_outputs = [], [], [], []
    if args.aac:
        try:
            aac_builds, aac_links, aac_sources, aac_outputs = aac_commands(
                compiler, flags, codec2, args.aac.resolve(), out, [*test_libraries, *libraries], recording)
        except ValueError as error:
            parser.error(str(error))
    manifest = {
        'experimental': True, 'variant': 'API-37 APEX ARM32',
        'source_files': {str(p): digest(p) for p in [upstream_store, *sources, *test_sources]},
        'dependency_files': {str(p): digest(p) for p in [*libraries, *test_libraries]},
        'libavc_source_files': {str(p): digest(p) for p in libavc_sources},
        'compiler': subprocess.check_output([str(compiler), '--version'], text=True),
        'include_directories': [str(p) for p in includes],
        'commands': [*commands, *aac_builds, *aac_links],
    }
    if aac_sources:
        manifest['aac_source_files'] = {str(p): digest(p) for p in aac_sources}
    for command in commands:
        run_command(command)
    if aac_builds:
        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            list(pool.map(run_command, aac_builds))
        for command in aac_links:
            run_command(command)
        manifest['aac_output_sha256'] = {str(p): digest(p) for p in aac_outputs}
    if args.libavc and args.aac:
        import codec2_extra_armv7 as extra
        plugins = [out / f'libcodec2_soft_{name}.so' for name in extra.DECODERS]
        if args.extended_decoders:
            utils = arm32_library(system, 'libsfplugin_ccodec_utils')
            manifest['dependency_files'][str(utils)] = digest(utils)
            trees = extra.build(args.extended_decoders.resolve(), codec2, args.ndk.resolve(), out,
                                flags, [utils, *test_libraries, *libraries], args.jobs, manifest)
            trees.extend(codec2 / 'components' / name for name in
                         ('mp3', 'vorbis', 'flac', 'hevc', 'vpx', 'dav1d'))
            manifest['extended_source_files'] = {
                str(p): digest(p) for tree in trees for p in sorted(tree.rglob('*'))
                if p.is_file() and '.git' not in p.parts}
            test_outputs.extend(plugins)
        else:
            for plugin in plugins:
                plugin.unlink(missing_ok=True)
        # Stage a self-contained input directory for both Aurora builders.
        # Leave the actual de-bionic transform to the staging step.
        from shutil import copyfile
        copyfile(arm32_library(system, 'libcodec2_soft_common'), out / 'libcodec2_soft_common.so')
        if not recording:
            for name in ('libcodec2_soft_avcenc.so', 'libcodec2_soft_aacenc.so'):
                (out / name).unlink(missing_ok=True)
        if not args.opus:
            (out / 'libcodec2_soft_opusdec.so').unlink(missing_ok=True)
    manifest['output_sha256'] = digest(library)
    manifest['smoke_test_output_sha256'] = {str(p): digest(p) for p in test_outputs}
    (out / 'build-manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
    print(f'Experimental library: {library}')


if __name__ == '__main__':
    main()
