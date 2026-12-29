#!/usr/bin/env bash
# Called by the regular diagnostic RPM builder after staging the pinned GSI.
set -euo pipefail
src=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$src/../../.." && pwd)
runtime=$(realpath "$1")
shift
ndk=${ANDROID_NDK_HOME:?}/toolchains/llvm/prebuilt/linux-x86_64/bin
work=$(mktemp -d "$runtime/../framework.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
cd "$root"
unsigned=false
if [[ ${1:-} = --test-runtime ]]; then
    # Test each APK in a separate read-only mount. No unsigned exception,
    # even when PROBE_APK is unset.
    shift
    mkdir "$runtime/boot/app"
else
    apk=${PROBE_APK:-fixtures/simple-activity/SimpleActivity.apk}
    if [[ -z ${PROBE_APK:-} ]]; then unsigned=true; fi
    if [[ -z ${PENGUDROID_CLI:-} ]]; then
        cargo +1.93 build --offline --locked -p pengudroid-cli
        PENGUDROID_CLI=${CARGO_TARGET_DIR:-target}/debug/pengudroid
    fi
    "$PENGUDROID_CLI" bionic stage-apk "$apk" "$runtime/boot/app" "$@"
fi
trace=false
if [[ ${PROBE_TRACE_STARTUP_EXCEPTION:-0} = 1 ]]; then trace=true; fi
printf 'final class ProbeBuild { static final boolean UNSIGNED_FIXTURE = %s, TRACE_STARTUP = %s; }\n' \
    "$unsigned" "$trace" > "$work/ProbeBuild.java"
"${JAVAC:-javac}" --release 8 -cp "${ANDROID_JAR:?set ANDROID_JAR to an Android platform jar}" \
    -d "$work" "$src/FrameworkMain.java" "$work/ProbeBuild.java"
"${JAVA:-java}" -cp "${R8_JAR:?}" com.android.tools.r8.D8 --min-api 29 --release \
    --lib "$ANDROID_JAR" --output "$work" "$work"/*.class
(cd "$work"; zip -q -0 "$runtime/boot/framework-host.jar" classes.dex)

export CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER=$ndk/armv7a-linux-androideabi30-clang
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$ndk/aarch64-linux-android30-clang
for isa in "$@"; do
    case $isa in
        arm) target=armv7-linux-androideabi; cc=$CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER ;;
        arm64) target=aarch64-linux-android; cc=$CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER ;;
        *) exit 2 ;;
    esac
    cargo +1.93 build --offline --locked --target "$target" --release -p pengudroid-bionic-binder
    dir=$runtime/$isa
    install -m644 "${CARGO_TARGET_DIR:-target}/$target/release/libpengudroid_bionic_binder.so" "$dir/"
    flags=(-std=gnu11 -Wall -Wextra -Werror -fPIC -shared -O2 -Wl,-z,defs,-z,now,-z,relro)
    bash "$src/build-platform.sh" "$cc" "$dir" "$dir/libpdplatform.so"
    "$cc" "${flags[@]}" "$src/framework.c" -L"$dir" -lpengudroid_bionic_binder -o "$dir/libpdframework.so"
done
