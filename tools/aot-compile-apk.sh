#!/bin/bash
# Ahead-of-time compile an APK's DEX for the Aurora runtime (arm64 or arm).
#
# Aurora 5 only executes files the package manager installed (IMA appraisal),
# so this host-side workflow (unlike Packager's bundled compiler) runs Android 17
# dex2oat of the runtime (build CP2A.260605.012) through Android's own
# linker and compiles for the guest ISA. The default Aurora runtime is
# imageless; boot image experiments must use matching ART artifacts.
#
# ART's x86_64 libart carries no arm64 or arm code generator ("Unknown
# InstructionSet: Arm64" in JniCallingConvention::Create), so the native
# x86_64 dex2oat of .toolchain/sysroot-android17 only serves filters that
# generate no machine code (verify, quicken). `speed` and the other codegen
# filters run the dex2oat of the runtime tree under qemu-user
# (qemu-aarch64-static, or qemu-arm-static for `--arch arm` with the 32-bit
# dex2oat32 of the multilib GSI; PENGUDROID_AOT_QEMU=0 forbids the emulator
# and makes such a filter fail fast).
#
# The output mirrors prepare_runtime_dex_class_path() in
# crates/pengudroid-cli/src/apk.rs: the launcher unpacks classes.dex,
# classes2.dex, ... of the first class-path entry as 000-classes.dex,
# 000-classes2.dex, ... and ART looks for each DEX's odex/vdex next to it. A
# PathClassLoader opens element N with the preceding elements as its class
# loader context, whose element names are the locations recorded in the DEX
# files' own odex files (verified with -verbose:oat on the device), so every
# DEX is compiled with the preceding ones as its context. For hosted APKs
# install_class_loader_on uses ApkLoaderParent::System: the application's
# PCL has an empty system PCL parent, not the boot loader directly.
#
# usage: tools/aot-compile-apk.sh [--arch arm64|arm] APK OUTDIR
#   -> OUTDIR/000-classes.odex .vdex, OUTDIR/000-classes2.odex .vdex, ...
#      OUTDIR/dex2oat.log (ART's own log of every compile)
#
# PENGUDROID_AOT_ARCH     arm64 (default) or arm, the 32-bit ARMv7hl phones
# PENGUDROID_AOT_FILTER   compiler filter, default `speed`
# PENGUDROID_AOT_JOBS     dex2oat threads, default: nproc (arm64) or 1 (arm)
# PENGUDROID_AOT_RUNTIME  runtime tree supplying the boot class path,
#                         default: the packaged minimal runtime of the arch
# PENGUDROID_AOT_BOOT_IMAGE  'packaged' for the runtime's single CC image, or
#                         a dex2oat image location (default: imageless)
# PENGUDROID_AOT_XMX      dex2oat heap, default 768m (arm or packaged image),
#                         1024m (imageless arm64)
# PENGUDROID_AOT_DEX_DIR  location recorded for the DEX files (diagnostics only;
#                         ART matches odex files by checksum, not by location)
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ARCH=${PENGUDROID_AOT_ARCH:-arm64}
if [ "${1:-}" = "--arch" ]; then
    shift
    ARCH=${1:?--arch needs arm64 or arm}
    shift
fi
case "$ARCH" in
    arm64)
        RUNTIME=${PENGUDROID_AOT_RUNTIME:-$ROOT/target/aurora/android17-arm64-minimal/android17-arm64}
        [ -d "$RUNTIME/system" ] || [ -d "$RUNTIME" ] || RUNTIME=$ROOT/target/aurora/android17-arm64-full/android17-arm64
        ANDROID_ISA=arm64
        XMX_DEFAULT=1024m
        QEMU_BIN=qemu-aarch64-static
        # -R makes the emulator allocate guest memory bottom-up from address 0
        # inside a reserved range, so ART's "low 4 GiB" heap reservations land
        # there instead of depending on the host's mmap layout.
        QEMU_VA=${PENGUDROID_AOT_QEMU_VA-0x400000000}
        if [[ ${PENGUDROID_AOT_BOOT_IMAGE:-} == packaged ]]; then
            # The fixed-address boot image fragments the low 4 GiB. Keep
            # the CC heap below 2 GiB and leave address space for Scudo.
            XMX_DEFAULT=768m
            QEMU_VA=${PENGUDROID_AOT_QEMU_VA-0x1000000000}
        fi
        LIBDIR=lib64 ;;
    arm)
        RUNTIME=${PENGUDROID_AOT_RUNTIME:-$ROOT/target/aurora/android17-armv7-minimal/android17-armv7}
        [ -d "$RUNTIME/system" ] || [ -d "$RUNTIME" ] || RUNTIME=$ROOT/target/aurora/android17-arm-full/android17-arm
        ANDROID_ISA=arm
        # A 32-bit guest has one 4 GiB address space for code, heap and the
        # compiler's own allocations; 1 GiB of heap does not fit beside them.
        XMX_DEFAULT=768m
        QEMU_BIN=qemu-arm-static
        # qemu-arm already reserves the whole 32-bit space on a 64-bit host.
        QEMU_VA=${PENGUDROID_AOT_QEMU_VA-}
        LIBDIR=lib ;;
    *) echo "error: unsupported --arch: $ARCH" >&2; exit 2 ;;
esac
FILTER=${PENGUDROID_AOT_FILTER:-speed}
QEMU=()
case "$FILTER" in
    verify|quicken|assume-verified|extract)
        TOOLCHAIN=${PENGUDROID_AOT_TOOLCHAIN:-$ROOT/.toolchain/sysroot-android17/system} ;;
    *)
        # Machine code needs the guest's code generator: the dex2oat of the
        # runtime tree, under the user-mode emulator.
        TOOLCHAIN=${PENGUDROID_AOT_TOOLCHAIN:-$ROOT/target/aurora/android17-arm64-full/android17-arm64/system}
        if [[ ${PENGUDROID_AOT_BOOT_IMAGE:-} == packaged ]]; then
            # Prefer the same user emulator as the boot-image builder without
            # putting the SDK's other host binaries on PATH.
            sdk_qemu=${PENGUDROID_AURORA_SDK:-}/sdks/aurora_psdk/usr/bin/$QEMU_BIN
            if [[ -n ${PENGUDROID_AURORA_SDK:-} && -x $sdk_qemu ]]; then
                QEMU_BIN=$sdk_qemu
            fi
            QEMU_BIN=${PENGUDROID_BOOT_QEMU:-$QEMU_BIN}
        fi
        QEMU=("$QEMU_BIN")
        [ -z "$QEMU_VA" ] || QEMU+=(-R "$QEMU_VA")
        [ "${PENGUDROID_AOT_QEMU:-1}" != 0 ] || { echo "error: --compiler-filter=$FILTER needs $QEMU_BIN (PENGUDROID_AOT_QEMU=0)" >&2; exit 1; } ;;
esac
# Under qemu-arm the parallel compile of the larger DEX files died with
# nested fatal signals inside ART's own fault handler (dex2oat32, 12 threads,
# classes2.dex of MAX); one thread compiles all of them in about two minutes.
if [ "$ARCH" = arm ]; then
    JOBS=${PENGUDROID_AOT_JOBS:-1}
else
    JOBS=${PENGUDROID_AOT_JOBS:-$(nproc)}
fi
DEX_DIR=${PENGUDROID_AOT_DEX_DIR:-code_cache/pengudroid-dex-v2}
XMX=${PENGUDROID_AOT_XMX:-$XMX_DEFAULT}
LINKER=$TOOLCHAIN/bin/linker
DEX2OAT=$TOOLCHAIN/apex/com.android.art/bin/dex2oat32
if [ "$ARCH" = arm64 ]; then
    LINKER=$TOOLCHAIN/bin/linker64
    DEX2OAT=$TOOLCHAIN/apex/com.android.art/bin/dex2oat64
fi
BOOT_IMAGE=${PENGUDROID_AOT_BOOT_IMAGE:-/apex/com.android.art/javalib/$ANDROID_ISA/boot.art}
if [[ $BOOT_IMAGE == packaged ]]; then
    # dex2oat inserts the ISA into this location, just like ART's -Ximage.
    image_dir="$RUNTIME/system/framework/pengudroid-boot"
    for component in boot.art boot.oat boot.vdex; do
        [[ -s "$image_dir/$ANDROID_ISA/$component" ]] || {
            echo "error: packaged boot image missing $ANDROID_ISA/$component" >&2
            exit 1
        }
    done
    BOOT_IMAGE="$image_dir/boot.art"
fi

[ -f "${1:-}" ] || { echo "usage: $0 [--arch arm64|arm] APK OUTDIR" >&2; exit 2; }
APK=$(CDPATH= cd -- "$(dirname -- "$1")" && pwd)/$(basename -- "$1")
mkdir -p -- "$2"
OUT=$(CDPATH= cd -- "$2" && pwd)
# A world-writable directory: the compile runs as root inside a user namespace.
WORK=$(mktemp -d -t pengudroid-aot.XXXXXX)
# PENGUDROID_AOT_KEEP=1 keeps the scratch directory (unpacked DEX, ART log).
[ "${PENGUDROID_AOT_KEEP:-0}" = 1 ] || trap 'rm -rf "$WORK"' EXIT
chmod 755 "$WORK"

[ -x "$LINKER" ] && [ -f "$DEX2OAT" ] || {
    echo "error: $TOOLCHAIN has no Android 17 $(basename "$DEX2OAT")/$(basename "$LINKER")" >&2
    exit 1
}
if [ "${#QEMU[@]}" -gt 0 ]; then
    command -v "${QEMU[0]}" >/dev/null || { echo "error: ${QEMU[0]} not found (apt install qemu-user-static)" >&2; exit 1; }
    echo "aot: $ARCH dex2oat under ${QEMU[*]} (compiler filter $FILTER, -Xmx$XMX)"
fi
[ -f "$RUNTIME/system/framework/framework.jar" ] || {
    echo "error: $RUNTIME is not an Android 17 runtime tree for $ARCH" >&2
    exit 1
}

# The boot class path exactly as the launcher derives it on the device.
CLI=$ROOT/target/debug/pengudroid
[ -x "$CLI" ] || (cd "$ROOT" && cargo +1.93 build -q -p pengudroid-cli --offline)
# The check exits non-zero when it misses files the device does not need
# (boot image, linker); only the class path it prints matters here.
"$CLI" sysroot "$RUNTIME" > "$WORK/sysroot.txt" 2>&1 || true
sed -n '/^boot classpath/,/^$/p' "$WORK/sysroot.txt" | sed -n 's/^  //p' > "$WORK/boot.txt"
BOOTCP=$(paste -sd: "$WORK/boot.txt")
# Host tree path -> location the runtime reports: <tree>/system/apex/<a>/...
# is /apex/<a>/..., <tree>/system/framework/x.jar is /system/framework/x.jar.
BOOTLOC=$(sed "s|^$RUNTIME/system/apex/|/apex/|; t; s|^$RUNTIME/system/|/system/|" "$WORK/boot.txt" | paste -sd:)
if [ -z "$BOOTCP" ]; then
    echo "error: pengudroid sysroot $RUNTIME printed no boot class path:" >&2
    tail -n 5 "$WORK/sysroot.txt" >&2
    exit 1
fi
echo "aot: $(wc -l < "$WORK/boot.txt") boot class path jars from $RUNTIME"

# DEX entries in ZIP order, named as prepare_runtime_dex_class_path() names them.
python3 - "$APK" "$WORK" <<'PY'
import re, sys, zipfile
apk, work = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(apk) as archive:
    names = [entry.filename for entry in archive.infolist()
             if re.fullmatch(r"classes\d*\.dex", entry.filename)]
    if not names:
        sys.exit("error: no classes*.dex in " + apk)
    for name in names:
        with archive.open(name) as source, open(f"{work}/000-{name}", "wb") as target:
            target.write(source.read())
with open(f"{work}/dex-list.txt", "w") as out:
    out.write("\n".join("000-" + name for name in names) + "\n")
print("aot: " + str(len(names)) + " dex files: " + ", ".join(names))
PY
chmod a-w "$WORK"/000-*.dex

source "$ROOT/tools/art/dex2oat-env.sh"

context=${PENGUDROID_AOT_CONTEXT-}
# The context's relative element names resolve inside the scratch directory.
mkdir -p "$WORK/$DEX_DIR"
for dex in $(cat "$WORK/dex-list.txt"); do
    ln "$WORK/$dex" "$WORK/$DEX_DIR/$dex"
done
started=$(date +%s)
while read -r dex; do
    [ -n "$dex" ] || continue
    base=${dex%.dex}
    loader_context="PCL[$context];PCL[]"
    command=("${QEMU[@]}" "$LINKER" "$DEX2OAT"
        # No feature list: the generic variant's baseline (ARMv8.0, ARMv7-A
        # with the generic features) is what every device accepts;
        # `--instruction-set-features=none` is rejected.
        "--instruction-set=$ANDROID_ISA" --instruction-set-variant=generic
        # Do not publish host paths or scratch directories in dex2oat-cmdline.
        "--compiler-filter=$FILTER" --copy-dex-files=false "-j$JOBS" --no-generate-build-id
        --avoid-storing-invocation
        "--dex-file=$WORK/$dex" "--dex-location=$DEX_DIR/$dex"
        "--boot-image=$BOOT_IMAGE" \
        "--oat-file=$OUT/$base.odex" "--output-vdex=$OUT/$base.vdex"
        "--class-loader-context=$loader_context" "--classpath-dir=$WORK"
        "--android-root=$RUNTIME/system"
        --runtime-arg "-Xbootclasspath:$BOOTCP" --runtime-arg "-Xbootclasspath-locations:$BOOTLOC"
        # ART's default concurrent-copying heap reserves twice the capacity
        # below 4 GiB on target builds, so -Xmx stays small. The
        # generated code must carry the same read-barrier configuration as the
        # device runtime ("Read barrier state mismatch" otherwise), which is
        # the default one; PENGUDROID_AOT_XGC can override the collector.
        --runtime-arg -Xms512m --runtime-arg "-Xmx$XMX" --dump-timings)
    if [ -n "${PENGUDROID_AOT_XGC:-}" ]; then
        command+=(--runtime-arg "-Xgc:$PENGUDROID_AOT_XGC")
    fi
    printf '%q ' "${command[@]}" > "$WORK/command.sh"
    echo >> "$WORK/command.sh"
    echo "aot: compiling $dex ($FILTER, context $loader_context)"
    # ART picks ASLR-dependent start addresses for its low-4GiB heap
    # reservations and gives up when one does not fit; such a run is retried.
    attempt=1
    until run_command_file "$WORK/command.sh"; do
        if [ $attempt -ge 10 ]; then
            echo "error: dex2oat failed for $dex" >&2
            [ -n "$LOGD" ] && grep -E "^[EF]/" "$WORK/dex2oat.log" | tail -n 20 >&2
            exit 1
        fi
        if [ -n "$LOGD" ] && ! grep -q "low-memory space\|cannot fit in low_4gb" "$WORK/dex2oat.log"; then
            echo "error: dex2oat failed for $dex" >&2
            grep -E "^[EF]/" "$WORK/dex2oat.log" | tail -n 20 >&2
            exit 1
        fi
        echo "aot: $dex: heap reservation did not fit below 4 GiB in this address-space layout (attempt $attempt); retrying"
        rm -f "$OUT/$base.odex" "$OUT/$base.vdex"
        attempt=$((attempt + 1))
    done
    [ -s "$OUT/$base.odex" ] && [ -s "$OUT/$base.vdex" ] || {
        echo "error: dex2oat produced no output for $dex" >&2
        exit 1
    }
    chmod 0444 "$OUT/$base.odex" "$OUT/$base.vdex"
    [ -z "$context" ] || context="$context:"
    context="$context$DEX_DIR/$dex"
done < "$WORK/dex-list.txt"

if [[ ${PENGUDROID_AOT_BOOT_IMAGE:-} == packaged ]]; then
    # dex2oat can succeed by falling back to an imageless compile. Require
    # the exact single-image dependency instead of packaging unusable ODEX.
    python3 - "$image_dir/$ANDROID_ISA/boot.art" "$WORK/boot.txt" "$WORK/dex-list.txt" "$OUT" <<'PY'
from pathlib import Path
import struct
import sys

image, jars, dex_list, out = map(Path, sys.argv[1:])
with image.open('rb') as stream:
    header = stream.read(28)
# Android 17 ImageHeader v119, little-endian on both ARM targets.
if len(header) != 28 or header[:8] != b'art\n119\0':
    sys.exit('error: unsupported packaged ART image header')
count, checksum = struct.unpack_from('<I8xI', header, 12)
if count != len(jars.read_text().splitlines()):
    sys.exit('error: boot image does not cover the complete boot class path')
dependency = f'i;{count}/{checksum:08x}'
for dex in dex_list.read_text().splitlines():
    odex = out / Path(dex).with_suffix('.odex')
    with odex.open('rb') as stream:
        metadata = stream.read(65536)
    if b'\0bootclasspath-checksums\0' + dependency.encode() + b'\0' not in metadata:
        sys.exit(f'error: {odex.name} not compiled against packaged boot image {dependency}')
print(f'aot: confirmed packaged boot image {dependency} for all DEX files')
PY
fi

if [ -n "$LOGD" ]; then
    grep -E "dex2oat took|^[WEF]/|class loader context|Setup compiler" "$WORK/dex2oat.log" > "$OUT/dex2oat.log" || true
fi
echo "aot: $(ls "$OUT"/*.odex | wc -l) odex files in $OUT ($(( $(date +%s) - started )) s)"
ls -la "$OUT"
