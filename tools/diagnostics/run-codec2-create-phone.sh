#!/bin/sh
# Private native process, NOT a RuntimeManager app launch or video presentation.
# Must be shipped in a signed regular-profile RPM, never mapped from scratch.
set -u
stage=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
base=$(CDPATH= cd -- "$stage/../.." && pwd)
shim="$base/lib/libpengudroid_shim.so"
cache="$HOME/.cache/io.github.denizomer10/MaxNext/cache/codec2-armv7-check"
mkdir -p "$cache" || exit 2
out=$(mktemp -d "$cache/decode.XXXXXX") || exit 2
aliases="$out/aliases"
mkdir "$aliases" || exit 2
for name in libc.so libm.so libdl.so liblog.so libdl_android.so; do
    ln -sf "$shim" "$aliases/$name" || exit 2
done
printf 'Codec2 evidence: %s\n' "$out"
case ${1:-avc} in
    avc)
        component=c2.android.avc.decoder
        export PENGUDROID_CODEC2_PROBE_FACTORY="$stage/libcodec2_soft_avcdec.so"
        export PENGUDROID_CODEC2_PROBE_INPUT="$stage/fixture.packets"
        export PENGUDROID_CODEC2_PROBE_OUTPUT="$out/decoded.i420"
        # The AVC fixture manifest has one decimal dimension per line.
        width=$(awk '/^ *"width": [0-9]+,?$/ { gsub(/[^0-9]/, ""); print; exit }' "$stage/fixture.json" 2>/dev/null)
        height=$(awk '/^ *"height": [0-9]+,?$/ { gsub(/[^0-9]/, ""); print; exit }' "$stage/fixture.json" 2>/dev/null)
        export PENGUDROID_CODEC2_PROBE_WIDTH="${width:-160}"
        export PENGUDROID_CODEC2_PROBE_HEIGHT="${height:-96}"
        ;;
    aac)
        # Usage: sh run.sh aac /path/to/check-codec2-aac/fixture.packets
        component=c2.android.aac.decoder
        export PENGUDROID_CODEC2_PROBE_FACTORY="$base/lib/libcodec2_soft_aacdec.so"
        export PENGUDROID_CODEC2_PROBE_INPUT="${2:?AAC fixture packets required}"
        export PENGUDROID_CODEC2_PROBE_OUTPUT="$out/decoded.pcm"
        export PENGUDROID_CODEC2_ARM32=1 PENGUDROID_CODEC2_AAC=1 PENGUDROID_NO_CODEC2_SERVICE=0
        export PENGUDROID_CODEC2_PROBE_IPC=1 PENGUDROID_CODEC2_PROBE_RUNTIME_ALLOC=1
        export PENGUDROID_CODEC2_PROBE_SERVICE=1 PENGUDROID_STREAMCAMERA=0 PENGUDROID_CODEC2_AVC=0
        ;;
    *) printf 'unknown fixture: %s\n' "$1" >&2; exit 2 ;;
esac
/lib/ld-linux-armhf.so.3 --library-path "$aliases:$stage:$base/lib:/lib:/usr/lib" \
    --preload "$shim" "$stage/load" "$stage/libcodec2_hidl@1.0.so" \
    "$stage/create-probe.so" "$component" >"$out/run.log" 2>&1 &
p=$!
n=0
while kill -0 "$p" 2>/dev/null && [ "$n" -lt 40 ]; do
    sleep 1
    n=$((n + 1))
done
if kill -0 "$p" 2>/dev/null; then
    kill "$p" 2>/dev/null || true
    sleep 1
    kill -9 "$p" 2>/dev/null || true
    result=124
else
    wait "$p"
    result=$?
fi
printf '%s\n' "$result" >"$out/exit-code"
sha256sum "$PENGUDROID_CODEC2_PROBE_INPUT" "$PENGUDROID_CODEC2_PROBE_OUTPUT" >"$out/hashes.txt" 2>&1 || true
rm -f "$aliases/libc.so" "$aliases/libm.so" "$aliases/libdl.so" \
      "$aliases/liblog.so" "$aliases/libdl_android.so"
rmdir "$aliases" || true
printf 'phone probe exit=%s\n' "$result"
exit "$result"
