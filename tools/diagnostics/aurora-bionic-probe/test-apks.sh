#!/usr/bin/env bash
# Build the private platform once, then smoke-test signed standalone APKs.
# Never attach host filesystems, send input or share app data between runs.
set -euo pipefail
ulimit -c 0
umask 077
src=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$src/../../.." && pwd)
[[ $# -gt 0 ]] || { echo "usage: $0 APP.apk [APP.apk ...]" >&2; exit 2; }
apps=()
for apk in "$@"; do apps+=("$(realpath -e "$apk")"); done
cd "$root"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
runtime=$work/runtime
if [[ -z ${PENGUDROID_CLI:-} ]]; then
    cargo +1.93 build --offline --locked -p pengudroid-cli
    PENGUDROID_CLI=${CARGO_TARGET_DIR:-target}/debug/pengudroid
fi
python3 -B tools/stage-aurora-bionic.py --framework \
    "${PENGUDROID_GSI_ROOT:-.toolchain/bionic-api37}/system" \
    "${PENGUDROID_BIONIC_AOSP:-.toolchain/bionic-aosp-17}" "$runtime" arm arm64
bash tools/aurora-bionic/framework/build.sh "$runtime" --test-runtime arm arm64
cc -static -O2 -Wall -Werror -Wno-unused-function -Itools/aurora-bionic \
    "$src/app-window.c" -o "$work/run"

failed=0
for apk in "${apps[@]}"; do
    for isa in arm arm64; do
        cpu=arm
        if [[ $isa = arm64 ]]; then cpu=aarch64; fi
        printf '\n%s: %s\n' "$isa" "$(basename "$apk")"
        if ! "$PENGUDROID_CLI" bionic stage-apk "$apk" "$work/app" "$isa"; then
            failed=1
            continue
        fi
        cmp "$apk" "$work/app/base.apk"
        lib=$runtime/$isa
        rc=0
        timeout -k 3 "${PROBE_TIMEOUT:-400}" bwrap --die-with-parent --unshare-all \
            --new-session --uid 0 --gid 0 --clearenv --proc /proc --dev /dev \
            --tmpfs /tmp --tmpfs /private --chdir /private \
            --ro-bind "/usr/bin/qemu-$cpu-static" /qemu --ro-bind "$work/run" /run-test \
            --ro-bind "$runtime/boot" /opt/app/data/boot \
            --ro-bind "$work/app" /opt/app/data/boot/app --ro-bind "$lib" /opt/app/data/lib \
            --ro-bind "$lib/ld-android.so" /opt/app/libexec/ld \
            --ro-bind "$lib/process" /opt/app/libexec/pd-process \
            -- /run-test </dev/null >"$work/output" 2>&1 || rc=$?
        # Keep raw stderr (including application exceptions) private.
        LC_ALL=C grep -aE '^(framework: (app_process |native target SDK=|archive |bound |resumed |frame |failure depth=|JNI_OnLoad status=|activity destroyed)|display: (frame=|frames=))' \
            "$work/output" | cut -c1-160 || :
        if [[ $rc != 0 ]] || ! grep -aq '^framework: archive .* verified=true ' "$work/output" ||
                ! grep -aq '^framework: activity destroyed$' "$work/output"; then
            echo "FAILED: $isa (runner status $rc)" >&2
            failed=1
        fi
        rm -rf -- "$work/app"
    done
done
exit "$failed"
