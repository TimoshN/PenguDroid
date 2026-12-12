#!/bin/sh
# Private, signed runtime check. Pass the deployed application's data directory.
# The private socket and properties never replace the running app's broker.
set -eu
base=$(CDPATH= cd -- "${1:?expected deployed data directory}" && pwd)
loader=/lib/ld-linux-armhf.so.3
cache="$HOME/.cache/io.github.denizomer10/MaxNext/cache/codec2-armv7-check"
mkdir -p "$cache"
out=$(mktemp -d "$cache/streamcamera.XXXXXX")
broker=$(mktemp -d /tmp/pd-sc-arm.XXXXXX)
pid=
cleanup() {
    if [ -n "$pid" ]; then
        kill "$pid" 2>/dev/null || true
        n=0
        while kill -0 "$pid" 2>/dev/null && [ "$n" -lt 3 ]; do sleep 1; n=$((n + 1)); done
        kill -KILL "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    rm -f "$broker/broker.sock" "$broker/pengudroid.properties"
    rmdir "$broker" 2>/dev/null || true
}
trap cleanup EXIT
export PENGUDROID_SOCKET="$broker/broker.sock"
"$loader" --library-path /lib:/usr/lib "$base/runtime-bin/pengudroid" __daemon \
    --no-wayland --socket "$PENGUDROID_SOCKET" >"$out/broker.log" 2>&1 &
pid=$!
n=0
while [ ! -S "$PENGUDROID_SOCKET" ] && kill -0 "$pid" 2>/dev/null && [ "$n" -lt 10 ]; do
    sleep 1
    n=$((n + 1))
done
printf 'StreamCamera evidence: %s\n' "$out"
if [ ! -S "$PENGUDROID_SOCKET" ]; then
    grep -E 'error|warn|socket' "$out/broker.log" >&2 || true
    exit 2
fi
export PENGUDROID_STREAMCAMERA=1 PENGUDROID_CODEC2_ARM32=1 PENGUDROID_NO_CODEC2_SERVICE=0
export PENGUDROID_CODEC2_PROBE_IPC=1 PENGUDROID_CODEC2_PROBE_RUNTIME_ALLOC=1
export PENGUDROID_CODEC2_PROBE_SERVICE=1 PENGUDROID_TRACE_VIDEO=1
rc=0
sh "$base/runtime-bin/codec2-armv7-probe/run.sh" >"$out/probe.log" 2>&1 || rc=$?
grep -E 'Codec2 evidence:|probe exit=' "$out/probe.log" || true
probe=$(awk '/^Codec2 evidence: / { print $3; exit }' "$out/probe.log")
if [ -n "$probe" ]; then
    grep -E 'avc-streamcamera|native decode:' "$probe/run.log" || true
    grep -F 'decoded.i420' "$probe/hashes.txt" || true
    [ "$rc" != 0 ] || grep -q '\[avc-streamcamera\] 5 submitted' "$probe/run.log" || rc=3
    [ "$rc" != 0 ] || ! grep -q 'falling back to software' "$probe/run.log" || rc=4
elif [ "$rc" = 0 ]; then
    rc=5
fi
grep -E 'StreamCamera AVC decoder|StreamCamera decode' "$out/broker.log" || true
exit "$rc"
