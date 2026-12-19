#!/bin/sh
# Build the deliberately slow PulseAudio stub in a private directory. The
# runner is optional, e.g. a QEMU wrapper for a cross-compiled shim.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
SHIM_DIR=${SHIM_DIR:-$ROOT/target/debug}
TMP=$(mktemp -d)
trap 'rm -rf -- "$TMP"' EXIT
cd "$ROOT/fixtures/opensl-app"
${CC:-cc} ${CFLAGS:-} -Wall -Wextra -O2 -fPIC -shared slow-pulse.c -Wl,-soname,libpulse-simple.so.0 -o "$TMP/libpulse-simple.so.0"
${CC:-cc} ${CFLAGS:-} -Wall -Wextra -O2 cadence.c -L"$TMP" -L"$SHIM_DIR" -Wl,--allow-shlib-undefined -Wl,--disable-new-dtags,-rpath,"$TMP:$SHIM_DIR" -l:libpulse-simple.so.0 -l:libpengudroid_shim.so -o "$TMP/cadence"
${CC:-cc} ${CFLAGS:-} -Wall -Wextra -O2 -I. -DSLOW_REFILL -DSTANDARD_QUEUE app.c -L"$TMP" -L"$SHIM_DIR" -Wl,--allow-shlib-undefined -Wl,--disable-new-dtags,-rpath,"$TMP:$SHIM_DIR" -Wl,--no-as-needed -l:libpulse-simple.so.0 -l:libpengudroid_shim.so -o "$TMP/refill"
export PENGUDROID_AUDIO_BACKEND=pulseaudio
rc=0
${RUNNER:-} "$TMP/cadence" || rc=1
${RUNNER:-} "$TMP/refill" || rc=1
exit "$rc"
