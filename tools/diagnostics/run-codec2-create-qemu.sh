#!/usr/bin/env bash
# Private ARM32 QEMU test; never connects to or installs on a device.
# Usage: bash run-codec2-create-qemu.sh SDK LIBDIR SHIM BUILD GSI_SYSTEM OUT [COMPONENT]
# BUILD comes from build-android17-codec2-hidl-armv7.py --creation-smoke-test.
# For AVC/AAC/Opus also pass --libavc/--aac/--opus to that builder, respectively.
set -euo pipefail
if (( $# < 6 || $# > 7 )); then
    echo "usage: $0 SDK LIBDIR SHIM BUILD GSI_SYSTEM OUT [COMPONENT]" >&2
    exit 2
fi
root=$(cd "$(dirname "$0")/../.." && pwd)
sdk=$(realpath "$1")
libs=$(realpath "$2")
shim=$(realpath "$3")
build=$(realpath "$4")
system=$(realpath "$5")
mkdir -p "$6"
out=$(realpath "$6")
component=${7:-c2.android.raw.decoder}
factory=libcodec2_soft_rawdec.so
extra=()
case "$component" in
    c2.android.avc.decoder) factory=libcodec2_soft_avcdec.so ;;
    c2.android.avc.encoder) factory=libcodec2_soft_avcenc.so ;;
    c2.android.aac.encoder)
        factory=libcodec2_soft_aacenc.so
        extra=(libFraunhoferAAC.so)
        ;;
    c2.android.opus.decoder) factory=libcodec2_soft_opusdec.so ;;
    c2.android.av1-dav1d.decoder) factory=libcodec2_soft_av1dec_dav1d.so ;;
    c2.android.mp3.decoder|c2.android.vorbis.decoder|c2.android.flac.decoder|\
    c2.android.hevc.decoder|c2.android.vp8.decoder|c2.android.vp9.decoder)
        codec=${component#c2.android.}
        factory="libcodec2_soft_${codec%.decoder}dec.so"
        ;;
    c2.android.aac.decoder)
        factory=libcodec2_soft_aacdec.so
        extra=(libFraunhoferAAC.so)
        ;;
esac
stage="$out/stage"
mkdir -p "$stage"
host=${PENGUDROID_HOST_BIN:-}
if [[ -z $host ]]; then
    for candidate in "$root/target/debug/pengudroid" "$root/target/release/pengudroid"; do
        if [[ -x $candidate ]]; then host=$candidate; break; fi
    done
fi
[[ -n $host && -x $host && -f $shim ]]
for name in 'libcodec2_hidl@1.0.so' create-probe.so "$factory" "${extra[@]}"; do
    "$host" de-bionic "$build/$name" "$stage/$name"
done
soft_common="$system/apex/com.android.media.swcodec/lib/libcodec2_soft_common.so"
[[ -f $soft_common ]]
"$host" de-bionic "$soft_common" "$stage/libcodec2_soft_common.so"
for name in libc.so libm.so libdl.so liblog.so libdl_android.so; do
    ln -sf "$shim" "$stage/$name"
done
"${CC_ARMV7:-arm-linux-gnueabihf-gcc}" --sysroot="$sdk" -Wall -Wextra -Werror \
    "$root/tools/diagnostics/check-codec2-hidl-load.c" -ldl -o "$stage/load"
command=("${QEMU_ARM:-qemu-arm-static}" -cpu max -L "$sdk"
    -E "PENGUDROID_CODEC2_PROBE_FACTORY=$stage/$factory"
    "$sdk/lib/ld-linux-armhf.so.3"
    --library-path "$stage:$libs:$sdk/lib:$sdk/usr/lib"
    --preload "$shim" "$stage/load" "$stage/libcodec2_hidl@1.0.so"
    "$stage/create-probe.so" "$component")
printf '%q ' "${command[@]}" >"$out/run-command.txt"
printf '\n' >>"$out/run-command.txt"
# _Exit preserves the probe's return code while avoiding the unrelated
# process-global InputBufferManager thread destructor. Per-component
# stop/release and C++ object destruction run inside the probe before return.
timeout --kill-after=3 30 "${command[@]}" 2>&1 | tee "$out/run.log"
