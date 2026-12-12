#!/usr/bin/env bash
# Compile-only ABI probe: no device installation and no codec-service enablement.
# Usage: bash tools/diagnostics/probe-codec2-layout.sh NDK CODEC2 OUT INCLUDE...
# NDK is the NDK root; CODEC2 is frameworks/av/media/codec2 from pinned AOSP.
# INCLUDE directories must provide hardware/, system/, and cutils/ headers.
set -euo pipefail
if (( $# < 4 )); then
    echo "usage: $0 NDK CODEC2 OUT INCLUDE..." >&2
    exit 2
fi
ndk=$(realpath "$1")
codec2=$(realpath "$2")
out=$3
shift 3
root=$(cd "$(dirname "$0")/../.." && pwd)
clang="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/clang++"
objdump="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-objdump"
[[ -x $clang && -x $objdump && -f $codec2/core/include/C2Work.h ]]
includes=("-I$codec2/core/include" "-I$codec2/vndk/include")
for include in "$@"; do
    [[ -d $include ]]
    includes+=("-I$(realpath "$include")")
done
mkdir -p "$out"
"$clang" --version >"$out/compiler.txt"
for target in armv7a-linux-androideabi29 aarch64-linux-android29; do
    # Platform Android libraries use __1, not the NDK's __ndk1 namespace.
    # This is a layout-only test, not a way to link an NDK C++ runtime into ART.
    "$clang" --target="$target" -std=c++17 \
        -include "$root/tools/diagnostics/codec2-platform-libcxx.h" \
        "${includes[@]}" -c "$root/tools/diagnostics/probe-codec2-layout.cpp" \
        -o "$out/layout-$target.o"
    "$objdump" -s -j .pengudroid_c2_abi "$out/layout-$target.o" \
        | tee "$out/layout-$target.txt"
done
