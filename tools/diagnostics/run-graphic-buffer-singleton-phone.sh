#!/bin/sh
# Private native process, NOT a RuntimeManager app launch or video presentation.
# Must be shipped in a signed regular-profile RPM, never mapped from scratch.
# Exercises the packaged guest libui.so GraphicBuffer lifetime under the
# packaged shim; it does not open the application or touch user data.
set -u
stage=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
base=$(CDPATH= cd -- "$stage/../.." && pwd)
shim="$base/lib/libpengudroid_shim.so"
cache="$HOME/.cache/io.github.denizomer10/MaxNext/cache/graphic-buffer-check"
mkdir -p "$cache" || exit 2
out=$(mktemp -d "$cache/run.XXXXXX") || exit 2
aliases="$out/aliases"
mkdir "$aliases" || exit 2
for name in libc.so libm.so libdl.so liblog.so libdl_android.so; do
    ln -sf "$shim" "$aliases/$name" || exit 2
done
printf 'GraphicBuffer evidence: %s\n' "$out"
/lib/ld-linux-armhf.so.3 --library-path "$aliases:$base/lib:/lib:/usr/lib" \
    --preload "$shim" "$stage/check-graphic-buffer-singleton" "$base/lib" \
    >"$out/run.log" 2>&1 &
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
sha256sum "$shim" "$base/lib/libui.so" "$stage/check-graphic-buffer-singleton" \
    >"$out/hashes.txt" 2>&1 || true
rm -f "$aliases/libc.so" "$aliases/libm.so" "$aliases/libdl.so" \
      "$aliases/liblog.so" "$aliases/libdl_android.so"
rmdir "$aliases" || true
printf 'phone probe exit=%s\n' "$result"
exit "$result"
