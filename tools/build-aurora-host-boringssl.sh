#!/bin/sh
# Build the Conscrypt BoringSSL pair for the host glibc ABI.
#
# The Android libjavacrypto.so remains unchanged. The matching android17-release
# BoringSSL sources are built as ordinary glibc shared libraries, so their
# pthread/TLS objects have the host size and their GLIBC-versioned imports bypass
# the Bionic compatibility interposer.
#
# Usage: tools/build-aurora-host-boringssl.sh [--arch aarch64|armv7hl]
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

ARCH=aarch64
if [ "${1:-}" = "--arch" ]; then
    ARCH=${2:?--arch needs aarch64 or armv7hl}
fi
case "$ARCH" in
    aarch64)
        TRIPLE=aarch64-linux-gnu
        PROCESSOR=aarch64
        SUFFIX=""
        # The pristine GSI: 64-bit libraries under lib64, 32-bit under lib.
        GSI_LIBDIR=lib64
        ;;
    armv7hl)
        TRIPLE=arm-linux-gnueabihf
        PROCESSOR=arm
        SUFFIX="-armv7hl"
        GSI_LIBDIR=lib
        ;;
    *) echo "error: unsupported architecture: $ARCH" >&2; exit 2 ;;
esac

COMMIT=0cd1f6a94b670e6b61af95a06e71e690ae8e3262
SRC="$ROOT/target/aurora/boringssl-host-android17-src"
BUILD="$ROOT/target/aurora/boringssl-host-android17-build$SUFFIX"
ARCHIVE="$ROOT/target/aurora/boringssl-android17-$COMMIT.tar.gz"

if [ ! -f "$SRC/CMakeLists.txt" ]; then
    rm -rf "$SRC"
    mkdir -p "$SRC"
    if [ ! -f "$ARCHIVE" ]; then
        curl -fsSL --retry 2 \
            "https://android.googlesource.com/platform/external/boringssl/+archive/$COMMIT.tar.gz" \
            -o "$ARCHIVE.tmp"
        mv "$ARCHIVE.tmp" "$ARCHIVE"
    fi
    tar -xzf "$ARCHIVE" -C "$SRC"
fi

cmake -S "$SRC" -B "$BUILD" -G Ninja \
    -DCMAKE_SYSTEM_NAME=Linux \
    -DCMAKE_SYSTEM_PROCESSOR="$PROCESSOR" \
    -DCMAKE_C_COMPILER="$TRIPLE-gcc" \
    -DCMAKE_CXX_COMPILER="$TRIPLE-g++" \
    -DCMAKE_ASM_COMPILER="$TRIPLE-gcc" \
    -DCMAKE_BUILD_TYPE=Release \
    -DBUILD_SHARED_LIBS=ON
cmake --build "$BUILD" --target crypto ssl -j"${JOBS:-8}"
echo "host BoringSSL for $ARCH in $BUILD"

# Require the full crypto/ssl symbol contract of the original JNI library.
# Compare against the pristine GSI system pair so unrelated libc/libc++ imports
# do not become false positives. The five C++ allocation symbols below are
# intentionally supplied by the host libstdc++.so.6 loaded by the runtime.
# The C++ allocation symbols come from the host libstdc++.so.6 loaded by the
# runtime (their mangling differs between 64-bit `unsigned long` and 32-bit
# `unsigned int`); on ARM32 the pristine libcrypto.so additionally carries
# libc++'s verbose abort, which the payload's own libc++.so exports as well.
case "$ARCH" in
    aarch64) ALLOWED="_ZdaPv,_ZdlPvm,_Znam,_ZnamRKSt9nothrow_t,_Znwm" ;;
    armv7hl) ALLOWED="_ZdaPv,_ZdlPvj,_Znaj,_ZnajRKSt9nothrow_t,_Znwj,_ZnwjRKSt9nothrow_t,_ZNSt3__122__libcpp_verbose_abortEPKcz" ;;
esac
python3 - "$ROOT" "$BUILD" "$GSI_LIBDIR" "$ALLOWED" <<'PY'
import subprocess
import sys
from pathlib import Path

root = Path(sys.argv[1])
build = Path(sys.argv[2])
gsi = root / "target/aurora/android17-arm64-full/android17-arm64/system"
java = gsi / "apex/com.android.conscrypt" / sys.argv[3] / "libjavacrypto.so"
original = [gsi / sys.argv[3] / "libcrypto.so", gsi / sys.argv[3] / "libssl.so"]
candidate = [build / "libcrypto.so", build / "libssl.so"]
allowed = set(sys.argv[4].split(","))

def rows(path):
    output = subprocess.check_output(["readelf", "-Ws", str(path)], text=True)
    for line in output.splitlines():
        fields = line.split()
        if len(fields) >= 8:
            yield fields

def undefined(path):
    return {f[7].split("@")[0] for f in rows(path)
            if f[4] == "GLOBAL" and f[6] == "UND"}

def defined(path):
    return {f[7].split("@")[0] for f in rows(path)
            if f[4] in ("GLOBAL", "WEAK") and f[6] != "UND"}

required = undefined(java)
original_defined = set().union(*(defined(path) for path in original))
candidate_defined = set().union(*(defined(path) for path in candidate))
missing = sorted((required & original_defined) - candidate_defined - allowed)
if missing:
    raise SystemExit("host BoringSSL is missing libjavacrypto symbols: " + ", ".join(missing))
print(f"host BoringSSL satisfies {len((required & original_defined) - allowed)} JNI crypto/ssl symbols")
PY

readelf -Ws "$BUILD/libcrypto.so" | grep -q 'pthread_mutex_lock@GLIBC_'
readelf -Ws "$BUILD/libcrypto.so" | grep -q 'pthread_setspecific@GLIBC_'
readelf -d "$BUILD/libcrypto.so" | grep -q 'Shared library: \[libc.so.6\]'
printf '%s\n%s\n' "$BUILD/libcrypto.so" "$BUILD/libssl.so"
