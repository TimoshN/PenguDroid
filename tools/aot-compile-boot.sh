#!/bin/bash
# Build a single, profile-guided Android 17 boot image. OUT is the ISA
# directory (e.g. .../system/framework/pengudroid-boot/arm), not a sysroot.
set -euo pipefail
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
fail() { echo "boot image: $*" >&2; exit 1; }
[[ $# == 3 && $1 == --arch ]] || fail 'usage: aot-compile-boot.sh --arch arm|arm64 OUT'
ARCH=$2
case "$ARCH" in
    arm) bits=32; LIBDIR=lib; loader=linker; cpu=arm; cc=arm-linux-gnueabihf-gcc; tree=armv7 ;;
    arm64) bits=64; LIBDIR=lib64; loader=linker64; cpu=aarch64; cc=aarch64-linux-gnu-gcc; tree=arm64 ;;
    *) fail 'expected arm or arm64' ;;
esac
RUNTIME=$(realpath "${PENGUDROID_AOT_RUNTIME:-$ROOT/target/aurora/android17-$tree-minimal/android17-$tree}")
GSI=${PENGUDROID_GSI_ROOT:-$ROOT/target/aurora/android17-arm64-full/android17-arm64}
TOOLCHAIN=$(realpath "${PENGUDROID_AOT_TOOLCHAIN:-$GSI/system}")
CLI=${PENGUDROID_HOST_BIN:-$ROOT/target/debug/pengudroid}
ART=$TOOLCHAIN/apex/com.android.art
[[ -x $CLI && -x $TOOLCHAIN/bin/$loader && -f $ART/bin/dex2oat$bits ]] || fail 'missing host CLI or multilib Android toolchain'
[[ ! -e $3 && ! -L $3 ]] || fail "destination already exists: $3"
mkdir -p "$(dirname -- "$3")"
OUT=$(realpath -m "$3")
WORK=$(mktemp -d "$(dirname -- "$OUT")/.boot-build.XXXXXXXX")
trap 'rm -rf -- "$WORK"' EXIT
ulimit -c 0

# Old linux-user (notably QEMU 6.2) reports success without discarding
# anonymous pages. ART then sees stale objects after a copying collection.
"$cc" -static -O1 -x c -o "$WORK/discard" - <<'C'
#include <sys/mman.h>
#include <string.h>
#include <unistd.h>
int main(void) {
    long n = sysconf(_SC_PAGESIZE);
    if (n <= 0) return 1;
    unsigned char *p = mmap(NULL, n, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) return 1;
    memset(p, 0x5a, n);
    if (madvise(p, n, MADV_DONTNEED)) return 1;
    for (long i = 0; i < n; ++i) if (p[i]) return 1;
    return 0;
}
C
candidates=("qemu-$cpu-static" "qemu-$cpu")
if [[ -n ${PENGUDROID_AURORA_SDK:-} ]]; then
    candidates+=("$PENGUDROID_AURORA_SDK/sdks/aurora_psdk/usr/bin/qemu-$cpu-static")
fi
if [[ -n ${PENGUDROID_BOOT_QEMU:-} ]]; then candidates=("$PENGUDROID_BOOT_QEMU"); fi
qemu=()
for candidate in "${candidates[@]}"; do
    command -v "$candidate" >/dev/null || continue
    if "$candidate" "$WORK/discard"; then qemu=("$candidate"); break; fi
    echo "boot image: $candidate failed MADV_DONTNEED probe" >&2
done
((${#qemu[@]})) || fail 'set PENGUDROID_BOOT_QEMU to a working QEMU user emulator (tested: 8.1.1)'
# Reserve enough VA for Scudo in addition to the low-address ART heap.
if [[ $ARCH == arm64 ]]; then qemu+=(-R 0x1000000000); fi

# sysroot also reports the deliberately missing boot image and external libs.
"$CLI" sysroot "$RUNTIME" > "$WORK/layout" || true
grep -q "API 37 ARM$bits)" "$WORK/layout" || fail 'unexpected runtime architecture or API'
bootcp=$(awk '/^  BOOTCLASSPATH=/{sub(/^  BOOTCLASSPATH=/, ""); print}' "$WORK/layout")
IFS=: read -ra jars <<< "$bootcp"
[[ ${#jars[@]} == 52 ]] || fail 'expected the pinned 52-JAR Android 17 boot classpath'
dex=()
for file in "${jars[@]}"; do
    [[ -s $file && $file == "$RUNTIME/system/"* ]] || fail "invalid boot JAR: $file"
    location=${file#"$RUNTIME"}
    if [[ $location == /system/apex/* ]]; then location=${location#/system}; fi
    dex+=("--dex-file=$file" "--dex-location=$location")
done

source "$ROOT/tools/art/dex2oat-env.sh"
mkdir "$WORK/image"
cmd=("${qemu[@]}" "$TOOLCHAIN/bin/$loader" "$ART/bin/dex2oat$bits"
    "--instruction-set=$ARCH" --instruction-set-variant=generic -j1
    --no-generate-build-id --avoid-storing-invocation --compiler-filter=speed-profile
    --copy-dex-files=false --single-image --base=0x70000000
    "--image=$WORK/image/boot.art" "--oat-file=$WORK/image/boot.oat"
    "--android-root=$RUNTIME/system" "${dex[@]}"
    "--profile-file=$ART/etc/boot-image.prof" "--profile-file=$TOOLCHAIN/etc/boot-image.prof"
    --runtime-arg -Xms128m --runtime-arg -Xmx512m --dump-timings)
printf '%q ' "${cmd[@]}" > "$WORK/command.sh"
echo "boot image: $ARCH, ${#jars[@]} jars, ${qemu[0]}"
if ! run_command_file "$WORK/command.sh"; then
    if [[ -f $WORK/dex2oat.log ]]; then tail -n 40 "$WORK/dex2oat.log" >&2; fi
    fail 'dex2oat failed'
fi
for file in "$WORK/image"/boot.{art,oat,vdex}; do
    [[ -s $file ]] || fail "missing $file"
    chmod 0444 "$file"
done
# Only publish an image for the requested ISA and CC runtime. ART still
# validates the full OAT, boot classpath checksums and runtime GC on device.
python3 - "$ARCH" "$WORK/image/boot.oat" <<'PY'
from pathlib import Path
import sys

elf_class, machine = {'arm': (1, 40), 'arm64': (2, 183)}[sys.argv[1]]
data = Path(sys.argv[2]).read_bytes()
if (data[:6] != b'\x7fELF' + bytes([elf_class, 1]) or
        int.from_bytes(data[18:20], 'little') != machine):
    sys.exit('boot image: wrong OAT target')
if b'\0concurrent-copying\0true\0' not in data:
    sys.exit('boot image: expected an ART concurrent-copying build')
PY
mv -T "$WORK/image" "$OUT"
du -h "$OUT"/boot.*
