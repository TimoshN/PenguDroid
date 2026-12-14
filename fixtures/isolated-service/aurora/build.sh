#!/bin/sh
# Build a signed, regular aarch64 diagnostic RPM; never change device policy.
set -eu
sources=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$sources/../../.." && pwd)
work="$root/target/aurora/isolated-service"
sdk=${PENGUDROID_AURORA_SDK:-$HOME/AuroraPlatformSDK-5.2.0.180}
target=${PENGUDROID_AURORA_TARGET:-AuroraOS-5.2.0.180-base-aarch64}
sysroot="$sdk/targets/$target"
chroot="$sdk/sdks/aurora_psdk/sdk-chroot"
controller=io.github.denizomer10.PenguDroidIsolationProbe
companion=io.github.denizomer10.PenguDroidIsolationCompanion
release=${1:-2}
headers="$sysroot/usr/include"
if [ ! -f "$headers/RuntimeManager/Task" ]; then
    # Some PSDK installations cache the devel RPM without unpacking it.
    devel=$(find "$sysroot/var/cache/zypp/packages" -name 'libruntime-manager-qt5-devel-*.aarch64.rpm' -print -quit)
    if [ -z "$devel" ]; then
        echo "Install libruntime-manager-qt5-devel in the PSDK target" >&2
        exit 1
    fi
    headers="$work/sdk-headers/usr/include"
    mkdir -p "$work/sdk-headers"
    (cd "$work/sdk-headers" && rpm2cpio "$devel" | cpio --quiet -idum './usr/include/RuntimeManager/*')
    test -f "$headers/RuntimeManager/Task"
fi
mkdir -p "$work/qt" "$work/rpm"
"$chroot" sb2 -t "$target" -m sdk-build bash -c 'cd "$1" && qmake "$2/probe.pro" "INCLUDEPATH+=$3" && make -j"$(nproc)"' -- "$work/qt" "$sources" "$headers"
art=${PENGUDROID_PROBE_DEX:-}
rpc_jni=${PENGUDROID_PROBE_RPC_JNI_INCLUDE:-}
widget_apk=${PENGUDROID_PROBE_WIDGET_APK:-}
widget_stage="$work/widget-payload"
if [ -n "$widget_apk" ]; then
    test -n "$rpc_jni" && test -f "$widget_apk" &&
        test "$(sha256sum "$widget_apk" | awk '{print $1}')" = aea96bd8cbd9149009215cace1f98665e52b7d46967ca2e1a29e57967a241520 || {
        echo 'Widget probe requires Binder mode and the pinned original Telegram 13.4.6 build 74219 APK' >&2
        exit 1
    }
    host_bin=${PENGUDROID_HOST_BIN:-$root/target/debug/pengudroid}
    test -x "$host_bin" || { echo 'Set PENGUDROID_HOST_BIN to a host build with de-bionic' >&2; exit 1; }
    rm -rf "$widget_stage"
    mkdir -p "$widget_stage/lib"
    install -m644 "$widget_apk" "$widget_stage/telegram.apk"
    original="$work/original-libtwidget.so.tmp"
    trap 'rm -f -- "$original"' EXIT
    unzip -p "$widget_apk" lib/arm64-v8a/libtwidget.so > "$original"
    "$host_bin" de-bionic "$original" "$widget_stage/lib/libtwidget.so"
    chmod 0644 "$widget_stage/lib/libtwidget.so"
fi
if [ -n "$rpc_jni" ]; then
    test -n "$art" && test -f "$rpc_jni/jni.h" || {
        echo 'Binder probe requires the DEX JAR and Android NDK jni.h' >&2
        exit 1
    }
fi
art_stage="$work/art-payload"
if [ -n "$art" ]; then
    template="$root/target/aurora-packager/package/pengudroid-packager/usr/share/io.github.denizomer10.PenguDroidPackager/template"
    runtime="$root/target/aurora/android17-arm64-minimal/android17-arm64"
    test -f "$template/pengudroid" && test -f "$template/lib/libart.so" && test -f "$runtime/pengudroid-runtime.json" || {
        echo 'Build the aarch64 Aurora Packager template first' >&2
        exit 1
    }
    rm -rf "$art_stage"
    mkdir -p "$art_stage/runtime"
    install -Dm644 "$template/pengudroid" "$art_stage/runtime-bin/pengudroid"
    install -m644 "$art" "$art_stage/art-isolation-probe.jar"
    cp -a "$template/lib" "$art_stage/lib"
    # The pristine minimized tree omits the optional WebView APK.
    cp -a "$runtime" "$art_stage/runtime/android17-arm64"
    if [ -n "$rpc_jni" ]; then
        install -Dm644 "$rpc_jni/jni.h" "$work/jni-headers/jni.h"
        "$chroot" sb2 -t "$target" -m sdk-build gcc -std=gnu11 -Wall -Wextra -Werror -fPIC -shared \
            -Wl,-z,defs -I"$work/jni-headers" -o "$art_stage/lib/libpengudroid_probe_rpc.so" \
            "$sources/binder-probe-jni.c" -ldl
    fi
    find "$art_stage" -type f -exec chmod 0644 {} +
fi
mkdir -p "$work/desktop"
for name in "$controller" "$companion"; do
    with_art=0
    with_widget=0
    if [ -n "$art" ] && { [ "$name" = "$companion" ] || [ -n "$rpc_jni" ]; }; then with_art=1; fi
    if [ "$name" = "$companion" ] && [ -n "$widget_apk" ]; then with_widget=1; fi
    desktop="$work/desktop/$name.desktop"
    if [ -n "$rpc_jni" ]; then
        awk -v name="$name" -v companion="$companion" '
            /^Permissions=Internet;$/ && name != companion {
                print "Permissions=Internet;" companion "@" companion
                next
            }
            /^Intents=/ && name == companion {
                print "ExecDBus=/usr/bin/" companion
                print "ExportDBusInterfaces=" companion
            }
            { print }
        ' "$sources/$name.desktop" > "$desktop"
    else
        cp "$sources/$name.desktop" "$desktop"
    fi
    rpmbuild -bb "$sources/probe.spec" --target aarch64-linux \
        --define "_topdir $work/rpm" --define "probe_release $release" --define "probe_name $name" \
        --define "probe_binary $work/qt/$controller" --define "probe_desktop $desktop" \
        --define "probe_with_art $with_art" --define "probe_art_stage $art_stage" \
        --define "probe_with_widget $with_widget" --define "probe_widget_stage $widget_stage" \
        --define "probe_icons $root/rpm/aurora/icons"
    rpm="$work/rpm/RPMS/aarch64/$name-1.0-$release.aarch64.rpm"
    "$chroot" rpmsign-external sign --force --key="$HOME/.aurora-cli/keys/regular_key.pem" \
        --cert="$HOME/.aurora-cli/keys/regular_cert.pem" "$rpm"
    "$chroot" rpmsign-external verify "$rpm"
    "$chroot" rpm-validator -p regular "/parentroot$rpm"
    printf '%s\n' "$rpm"
done
