#!/bin/sh
# Private ART PNG check against a signed runtime. No user APK or UI is started.
# Usage: sh run-aurora-png-phone.sh DATA_DIR READ_ONLY_PROBE_JAR
set -eu
base=${1:?signed MaxNext data directory required}
probe=${2:?read-only D8 jar built from PngBitmapProbe.java required}
r=$(mktemp -d /tmp/pd-png-probe.XXXXXX)
chmod 700 "$r"
app=
trap '[ -z "$app" ] || kill "$app" 2>/dev/null || true' EXIT
export XDG_CACHE_HOME="$r/cache" XDG_DATA_HOME="$r/data"
mkdir -p "$XDG_CACHE_HOME" "$XDG_DATA_HOME"
export PENGUDROID_SELF_EXE="$base/runtime-bin/pengudroid" PENGUDROID_SPAWN_LOADER=/lib/ld-linux-armhf.so.3
export PENGUDROID_ART_LIBS="$base/lib" PENGUDROID_SOCKET="$r/no-daemon.sock"
export PENGUDROID_NO_CODEC2_SERVICE=1
"$PENGUDROID_SPAWN_LOADER" "$PENGUDROID_SELF_EXE" --cli art-test --sysroot "$base/runtime/android17-arm" \
    --register-natives libandroid_runtime.so,libhwui.so --vm-option -Xint --vm-option -Xcheck:jni \
    --classpath "$probe" --main PngBitmapProbe >"$r/art.log" 2>&1 &
app=$!
for i in $(seq 1 45); do kill -0 "$app" 2>/dev/null || break; sleep 1; done
rc=0
if kill -0 "$app" 2>/dev/null; then rc=124; else wait "$app" || rc=$?; app=; fi
printf 'private PNG probe: logs=%s rc=%s\n' "$r" "$rc"
grep -E 'PNG |stack smashing' "$r/art.log" || true
if [ "$rc" -ne 0 ]; then tail -16 "$r/art.log"; exit "$rc"; fi
grep -Fxq 'PNG full and cropped pixels verified' "$r/art.log"
