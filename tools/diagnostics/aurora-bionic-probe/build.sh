#!/usr/bin/env bash
# Build locally only. No installation, app launch, or device configuration.
set -euo pipefail
src=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$src/../../.." && pwd)
arch=${1:?usage: build.sh armv7hl|aarch64 [release]}
release=${2:-18}
[[ $release =~ ^[1-9][0-9]*$ ]]
case $arch in
    armv7hl) cc=armv7a-linux-androideabi29-clang; lib=lib; linker=linker ;;
    aarch64) cc=aarch64-linux-android29-clang; lib=lib64; linker=linker64 ;;
    *) exit 2 ;;
esac
work=$root/target/aurora/bionic-probe/$arch
sdk=${PENGUDROID_AURORA_SDK:-$HOME/AuroraPlatformSDK-5.2.0.180}
chroot=$sdk/sdks/aurora_psdk/sdk-chroot
target=AuroraOS-5.2.0.180-base-$arch
system=${BIONIC_SYSROOT:-$root/.toolchain/bionic-api37}/system
runtime=$system/apex/com.android.runtime
ndk=${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME}/toolchains/llvm/prebuilt/linux-x86_64/bin
mkdir -p "$work"
(cd "$system"; sha256sum -c "$root/crates/pengudroid-cli/src/bionic/CP2A.260605.012.sha256")
flags=(-std=gnu11 -O2 -Wall -Wextra -Werror -fPIE -pie -Wl,-z,now,-z,relro)
guest=$src/guest.c
window=${PROBE_WINDOW:-0}
[[ $window = 0 || $window = 1 ]]
framework=${PROBE_FRAMEWORK:-$window}
if [[ -n ${PROBE_APK:-} ]]; then
    [[ $framework = 1 ]] || { echo "PROBE_APK requires PROBE_FRAMEWORK=1" >&2; exit 2; }
    export PROBE_APK
    PROBE_APK=$(realpath -e "$PROBE_APK")
    [[ -s $PROBE_APK && -f $PROBE_APK ]]
fi
[[ $window = 0 || $framework = 1 ]]
[[ $framework = 0 || $framework = 1 ]]
art=${PROBE_ART:-$framework}
[[ $framework = 0 || $art = 1 ]]
[[ $art = 0 || $art = 1 ]]
portable=${PROBE_PORTABLE:-$art}
[[ $art = 0 || $portable = 1 ]]
[[ $portable = 0 || $portable = 1 ]]
isa=arm
if [[ $arch = aarch64 ]]; then isa=arm64; fi
if [[ $portable = 1 ]]; then
    guest=$src/portable.c
    flags+=(-DPROBE_PORTABLE)
    staging=$(mktemp -d "$work/portable.XXXXXXXX")
    trap 'rm -rf -- "$staging"' EXIT
    targets=("$isa")
    if [[ $isa = arm && ${PROBE_MULTILIB:-0} = 1 ]]; then targets+=(arm64); fi
    opts=()
    if [[ $art = 1 ]]; then opts+=(--art); fi
    if [[ $framework = 1 ]]; then opts+=(--framework); fi
    python3 -B "$root/tools/stage-aurora-bionic.py" "${opts[@]}" "$system" \
        "${BIONIC_SOURCE:-$root/.toolchain/bionic-aosp-17}" "$staging/runtime" "${targets[@]}"
    runtime=$staging/runtime
    if [[ $framework = 1 ]]; then
        flags+=(-DPROBE_FRAMEWORK)
        bash "$root/tools/aurora-bionic/framework/build.sh" "$runtime" "${targets[@]}"
    fi
    if [[ $art = 1 ]]; then
        flags+=(-DPROBE_ART)
        jni_flags=(-std=gnu11 -O2 -Wall -Wextra -Werror -fPIC -shared -Wl,-z,defs,-z,relro,-z,now)
        "$ndk/$cc" "${jni_flags[@]}" "$src/jni.c" -o "$runtime/$isa/libpdprobejni.so"
        if [[ ${#targets[@]} = 2 ]]; then
            "$ndk/aarch64-linux-android29-clang" "${jni_flags[@]}" "$src/jni.c" \
                -o "$runtime/arm64/libpdprobejni.so"
        fi
        "${JAVAC:-javac}" --release 8 -d "$staging" "$src/PortableMain.java"
        "${JAVA:-java}" -cp "${R8_JAR:?set R8_JAR}" com.android.tools.r8.D8 --min-api 29 \
            --release --output "$runtime/boot" "$staging/PortableMain.class"
    fi
fi
"$ndk/$cc" "${flags[@]}" "$guest" -ldl -o "$work/guest"
multilib=0
if [[ $arch = armv7hl && ${PROBE_MULTILIB:-0} = 1 ]]; then
    "$ndk/aarch64-linux-android29-clang" "${flags[@]}" "$guest" -ldl -o "$work/guest64"
    flags+=(-DPROBE_MULTILIB)
    multilib=1
fi
if [[ $window = 1 ]]; then
    "$chroot" sb2 -t "$target" -m sdk-build gcc "${flags[@]}" -DPROBE_WINDOW -fPIC \
        -c "$src/host.c" -o "$work/host.o"
    "$chroot" sb2 -t "$target" -m sdk-build bash -ec '
        g++ -std=c++17 -O2 -Wall -Wextra -Werror -Wno-error=deprecated-copy -fPIC -pie -Wl,--as-needed,-z,now,-z,relro \
            "$1/window.cpp" "$2/host.o" $(pkg-config --cflags --libs auroraapp Qt5Quick) -o "$2/host"
    ' -- "$src" "$work"
else
    "$chroot" sb2 -t "$target" -m sdk-build gcc "${flags[@]}" "$src/host.c" -o "$work/host"
fi
rpmbuild -bb "$src/probe.spec" --target "$arch-linux" \
    --define "_topdir $work/rpm" --define "probe_work $work" --define "probe_release $release" \
    --define "probe_framework $framework" --define "probe_art $art" --define "probe_portable $portable" --define "probe_isa $isa" \
    --define "probe_runtime $runtime" --define "probe_linker $linker" --define "probe_lib $lib" \
    --define "probe_multilib $multilib" --define "probe_desktop $src/probe.desktop" --define "probe_icons $root/rpm/aurora/icons"
rpm=$work/rpm/RPMS/$arch/io.github.denizomer10.PenguDroidBionicProbe-1.0-$release.$arch.rpm
"$chroot" rpmsign-external sign --force --key="$HOME/.aurora-cli/keys/regular_key.pem" \
    --cert="$HOME/.aurora-cli/keys/regular_cert.pem" "$rpm"
"$chroot" rpmsign-external verify "$rpm"
"$chroot" rpm-validator -p regular "$rpm"
sha256sum "$rpm"
