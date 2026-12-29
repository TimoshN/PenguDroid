#!/usr/bin/env bash
# Compare trusted, local --original-libs and portable framework RPMs.
# No APK is extracted or launched. Output: group key hosted portable.
set -euo pipefail
ulimit -c 0
umask 077
current=0
if [[ ${1:-} = --current-platform ]]; then current=1; shift; fi
[[ $# == 2 ]] || { echo "usage: run.sh [--current-platform] HOSTED_RPM PORTABLE_RPM" >&2; exit 2; }
src=$(cd "$(dirname "$0")" && pwd)
hosted=$(realpath "${1:?usage: run.sh HOSTED_RPM PORTABLE_RPM}")
portable=$(realpath "${2:?usage: run.sh HOSTED_RPM PORTABLE_RPM}")
arch=$(rpm -qp --qf '%{ARCH}' "$hosted" 2>/dev/null)
[[ $arch = "$(rpm -qp --qf '%{ARCH}' "$portable" 2>/dev/null)" ]] || {
    echo 'RPM architectures must match' >&2
    exit 2
}
ndk=${ANDROID_NDK_HOME:?set ANDROID_NDK_HOME}/toolchains/llvm/prebuilt/linux-x86_64/bin
case $arch in
    armv7hl) cpu=arm; cross=arm-linux-gnueabihf; cc=$ndk/armv7a-linux-androideabi29-clang ;;
    aarch64) cpu=aarch64; cross=aarch64-linux-gnu; cc=$ndk/aarch64-linux-android29-clang ;;
    *) echo "unsupported RPM architecture: $arch" >&2; exit 2 ;;
esac
sdk=$(realpath "${AURORA_SYSROOT:-$HOME/AuroraPlatformSDK-5.1.3.85/targets/AuroraOS-5.1.3.85-base-$arch}")
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cd "$tmp"
mkdir hosted portable compat api
(cd hosted; rpm2cpio "$hosted" | cpio --quiet --no-absolute-filenames -id \
    './usr/share/*/lib/*' './usr/share/*/runtime/*/system/framework/framework.jar' \
    './usr/share/*/runtime/*/system/apex/com.android.art/javalib/core-oj.jar' \
    './usr/share/*/runtime/*/system/build.prop')
(cd portable; rpm2cpio "$portable" | cpio --quiet --no-absolute-filenames -id \
    './usr/share/*/lib/*' './usr/libexec/*/pd-linker' \
    './usr/share/*/boot/framework.jar' './usr/share/*/boot/core-oj.jar')
old=$(realpath hosted/usr/share/*/lib)
new=$(realpath portable/usr/share/*/lib)
tree=$(realpath hosted/usr/share/*/runtime/*)
boot=$(realpath portable/usr/share/*/boot)
cmp "$tree/system/framework/framework.jar" "$boot/framework.jar"
cmp "$tree/system/apex/com.android.art/javalib/core-oj.jar" "$boot/core-oj.jar"
linker=$(realpath portable/usr/libexec/*/pd-linker)
[[ -f $old/pengudroid-bionic/libc.so && -f $new/libpdplatform.so && -f $linker ]]
[[ ! -e $new/libsample.so && ! -L $new/libsample.so ]]
if [[ $current = 1 ]]; then
    # Change only the platform adapter in the disposable test copy.
    platform=$src/../../../tools/aurora-bionic/framework
    [[ -f $new/libpdplatform.so && ! -L $new/libpdplatform.so ]]
    bash "$platform/build-platform.sh" "${cc/29-clang/30-clang}" "$new" adapter.so
    mv adapter.so "$new/libpdplatform.so"
    echo "portable: using current platform adapter, not the one in the RPM" >&2
fi
for lib in libc.so libdl_android.so libaaudio.so libOpenSLES.so; do
    ln -s /platform/pengudroid-bionic/libc.so "compat/$lib"
done
"$cc" -shared -fPIC -nostdlib -fno-builtin -Wall -Werror -O2 \
    -Wl,-soname,libsample.so,-z,defs "$src/sample.c" -ldl -lc -o api/libsample.so
install -m444 api/libsample.so "$new/libsample.so"
cmp api/libsample.so "$new/libsample.so"
"$cc" -O2 -Wall -Werror "$src/run.c" -ldl -o portable-run
"$cross-gcc" -O2 -Wall -Werror "$src/run.c" -ldl -o hosted-run
cc -static -O2 -Wall -Werror -I"$src/../../../tools/aurora-bionic" "$src/start.c" -o start
box=(timeout 30 bwrap --die-with-parent --unshare-all --uid 0 --gid 0 --clearenv
     --proc /proc --dev /dev --tmpfs /scratch --tmpfs /tmp --chdir /tmp --ro-bind "/usr/bin/qemu-$cpu-static" /qemu)
"${box[@]}" --ro-bind "$sdk" /sdk --ro-bind "$old" /platform --ro-bind "$tmp/compat" /compat \
    --ro-bind "$tree" /tree --setenv PENGUDROID_ROOT /tree --setenv ANDROID_ROOT /tree/system \
    --ro-bind "$tmp/api" /prefix/code_cache/apk-libs-comparison --ro-bind "$tmp/hosted-run" /run-test \
    -- /qemu -L /sdk -E LD_LIBRARY_PATH=/platform:/compat -E LD_PRELOAD=/platform/pengudroid-bionic/libc.so \
    -E PENGUDROID_ORIGINAL_LIB_DIR=/prefix/code_cache/apk-libs-comparison -E PENGUDROID_PREFIX=/prefix \
    /run-test > hosted.txt
"${box[@]}" --ro-bind "$boot" /opt/app/data/boot --setenv ANDROID_ROOT /opt/app/data/boot \
    --ro-bind "$new" /opt/app/data/lib --ro-bind "$linker" /opt/app/libexec/pd-linker \
    --ro-bind "$tmp/portable-run" /opt/app/libexec/run --ro-bind "$tmp/start" /start -- /start > portable.txt
printf 'group key hosted portable\n'
paste hosted.txt portable.txt | awk -v current="$current" '
    NF != 6 || $1 != $4 || $2 != $5 { exit 1 }
    { print $1, $2, $3, $6 }
    current && $1 ~ /^(__)?open/ { paths++; if ($6 != 1) bad = 1 }
    END { if (!NR || (current && (paths != 9 || bad))) exit 1 }
'
