#!/bin/sh
# Private native process, NOT a RuntimeManager app launch or video presentation.
# Must be shipped in a signed regular-profile RPM, never mapped from scratch.
# Drives the packaged shim and graphics shim end to end: a gralloc-backed
# decoder output buffer written by the CPU and sampled as a YUV EGLImage.
set -u
stage=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
base=$(CDPATH= cd -- "$stage/../.." && pwd)
lib="$base/lib"
shim="$lib/libpengudroid_shim.so"
cache="$HOME/.cache/io.github.denizomer10/MaxNext/cache/zero-copy-video-check"
mkdir -p "$cache" || exit 2
out=$(mktemp -d "$cache/run.XXXXXX") || exit 2
aliases="$out/aliases"
mkdir "$aliases" || exit 2
for name in libc.so libm.so libdl.so liblog.so libdl_android.so; do
    ln -sf "$shim" "$aliases/$name" || exit 2
done
printf 'zero-copy evidence: %s\n' "$out"
# The same environment the launcher gives the guest, minus the window system.
export GLIBC_TUNABLES=glibc.rtld.optional_static_tls=32768
export PENGUDROID_HYBRIS_BIONIC_PRELOAD=1
export HYBRIS_LD_LIBRARY_PATH="/usr/libexec/droid-hybris/system/lib:/system/lib:/odm/lib:/vendor/lib:$lib"
export PENGUDROID_GLESHIM="$lib/libEGL.so"
export HYBRIS_EGLPLATFORM=null
export PENGUDROID_VIDEO_ZERO_COPY=1 PENGUDROID_VIDEO_TEXTURES=1 PENGUDROID_CODEC2_ARM32=1
export PENGUDROID_TRACE_VIDEO=1 PENGUDROID_TRACE_AHB=1
/lib/ld-linux-armhf.so.3 --library-path "$aliases:$lib:/lib:/usr/lib" \
    --preload "$shim" "$stage/check-zero-copy-video" "$lib" "$lib" \
    >"$out/run.log" 2>&1 &
p=$!
n=0
while kill -0 "$p" 2>/dev/null && [ "$n" -lt 60 ]; do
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
sha256sum "$shim" "$lib/libEGL.so" "$stage/check-zero-copy-video" >"$out/hashes.txt" 2>&1 || true
for name in libc.so libm.so libdl.so liblog.so libdl_android.so; do rm -f "$aliases/$name"; done
rmdir "$aliases" || true
printf 'phone probe exit=%s\n' "$result"
exit "$result"
