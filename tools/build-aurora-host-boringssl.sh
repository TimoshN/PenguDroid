#!/bin/sh
# Build the Conscrypt BoringSSL pair for the host glibc ABI.
#
# The Android libjavacrypto.so remains unchanged. The matching android17-release
# BoringSSL sources are built as ordinary glibc shared libraries, so their
# pthread/TLS objects have the host size and their GLIBC-versioned imports bypass
# the Bionic compatibility interposer.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

COMMIT=0cd1f6a94b670e6b61af95a06e71e690ae8e3262
SRC="$ROOT/target/aurora/boringssl-host-android17-src"
BUILD="$ROOT/target/aurora/boringssl-host-android17-build"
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
    -DCMAKE_SYSTEM_PROCESSOR=aarch64 \
    -DCMAKE_C_COMPILER=aarch64-linux-gnu-gcc \
    -DCMAKE_CXX_COMPILER=aarch64-linux-gnu-g++ \
    -DCMAKE_ASM_COMPILER=aarch64-linux-gnu-gcc \
    -DCMAKE_BUILD_TYPE=Release \
    -DBUILD_SHARED_LIBS=ON
cmake --build "$BUILD" --target crypto ssl -j"${JOBS:-8}"

# Require the full crypto/ssl symbol contract of the original JNI library.
# Compare against the pristine GSI system pair so unrelated libc/libc++ imports
# do not become false positives. The five C++ allocation symbols below are
# intentionally supplied by the host libstdc++.so.6 loaded by the runtime.
python3 - "$ROOT" "$BUILD" <<'PY'
import subprocess
import sys
from pathlib import Path

root = Path(sys.argv[1])
build = Path(sys.argv[2])
gsi = root / "target/aurora/android17-arm64-full/android17-arm64/system"
java = gsi / "apex/com.android.conscrypt/lib64/libjavacrypto.so"
original = [gsi / "lib64/libcrypto.so", gsi / "lib64/libssl.so"]
candidate = [build / "libcrypto.so", build / "libssl.so"]
allowed = {"_ZdaPv", "_ZdlPvm", "_Znam", "_ZnamRKSt9nothrow_t", "_Znwm"}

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
