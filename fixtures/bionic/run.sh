#!/usr/bin/env bash
# Full, pristine multilib Android 17 sysroot; JDK, D8, clang and LLD.
set -euo pipefail
root=$(realpath "${1:?usage: run.sh SYSROOT [pengudroid [APK [Application [Factory]]]]}")
pd=$(realpath "${2:-target/debug/pengudroid}")
if (( $# >= 3 )); then
    archive=$(realpath "$3")
fi
src=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cd "$tmp"
mkdir classes pkg
export TMPDIR="$tmp"
"${JAVAC:-javac}" --release 8 -d classes "$src/BionicSmoke.java" "$src/ArchiveProbe.java"
"${JAVA:-java}" -cp "${R8_JAR:?set R8_JAR}" com.android.tools.r8.D8 --min-api 29 --release --output pkg classes/*.class
for arch in arm arm64; do
    if [[ $arch == arm ]]; then
        abi=armeabi-v7a; lib=lib; target=armv7a-linux-androideabi29
    else
        abi=arm64-v8a; lib=lib64; target=aarch64-linux-android29
    fi
    dir=pkg/lib/$abi
    mkdir -p "$dir"
    cc=("${CLANG:-clang}" --target="$target" -fuse-ld="${LLD:-lld}" -fPIC -nostdlib -shared -Wl,-z,defs)
    "${cc[@]}" -Wl,-soname,libpdpeer.so -x c - -o "$dir/libpdpeer.so" <<'C'
double pd_sum(double x, double y) { return x + y; }
C
    "${cc[@]}" -Wl,-soname,libpdprobe.so "$src/probe.c" "$dir/libpdpeer.so" \
        "$root/system/apex/com.android.runtime/$lib/bionic/libc.so" -o "$dir/libpdprobe.so"
done
(cd pkg && zip -qr ../smoke.apk .)
sha256sum smoke.apk > before
if [[ -n ${archive:-} ]]; then
    mkdir archive-probe
    "${JAVA:-java}" -cp "$R8_JAR" com.android.tools.r8.D8 --min-api 29 --release \
        --output archive-probe classes/ArchiveProbe.class
    sha256sum "$archive" >> before
fi
for arch in arm arm64; do
    cmd=("$pd" bionic --sysroot "$root" --arch "$arch" --qemu --apk smoke.apk)
    timeout 60s "${cmd[@]}" --list > list
    grep -F 'libpdpeer.so => /app/lib/libpdpeer.so' list
    # A host Android installation must be neither required nor inherited.
    ANDROID_ROOT=/host-only/system ANDROID_DATA=/host-only/data \
        ANDROID_RUNTIME_ROOT=/host-only/runtime ANDROID_ART_ROOT=/host-only/art \
        BOOTCLASSPATH=/host-only/framework.jar ANDROID_PROPERTY_WORKSPACE=99999,4096 \
        PENGUDROID_ORIGINAL_LIB_DIR=/host-only \
        timeout 180s "${cmd[@]}" --main BionicSmoke -- "$arch" 'a b' | tee log
    grep -q "^BionicSmoke: $arch .* OK$" log
    if [[ -n ${archive:-} ]]; then
        timeout 180s "$pd" bionic --sysroot "$root" --arch "$arch" --qemu \
            --classpath archive-probe/classes.dex --apk "$archive" --main ArchiveProbe -- "${@:4}" | tee log
        grep -q "^ArchiveProbe: .* resolved without initialization$" log
    fi
done
sha256sum -c before
