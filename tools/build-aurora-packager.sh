#!/bin/sh
# Build PenguDroid Packager for Aurora OS: a Silica (Qt/C++/QML) application
# that turns an APK into a signed RPM carrying the PenguDroid runtime.
#
# One RPM bundles:
#   - the cross-compiled Silica application (`/usr/bin/<package>`),
#   - `template/qt-host`, the Silica launcher for a generated application,
#   - `template/pengudroid`, the generic PenguDroid runtime and on-device
#     `de-bionic` tool (used as the launcher only in legacy standalone mode),
#   - `template.tar`, an uncompressed ustar with the prepared libraries,
#     minimized Android runtime and WebView libraries,
#   - a private dex2oat toolchain for optional per-app AOT,
#   - `template/webview/webview.apk`, the original signed provider, or a
#     separately signed resource/DEX APK with --split-webview,
#   - `bin/rpmsign-external` from the Platform SDK target and the public
#     regular developer test key for signing on the device.
#
# Usage:
#   tools/build-aurora-packager.sh [--arch aarch64|armv7hl] [--release N]
#                                  [--codec2-armv7-runtime DIR]
#                                  [--target NAME] [--skip-cargo] [--skip-qt]
#                                  [--aurora-webview]
#                                  [--skip-runtime] [--no-embed-key] [--no-sign]
#                                  [--compact-runtime | --lean-runtime] [--split-webview]
#                                  [--boot-image]
# --boot-image ships an optional ART image (activate with PENGUDROID_ART_BOOT_IMAGE=1).
# --lean-runtime uses Aurora fonts and CA roots; also omit image-only metadata and daemons.
# --split-webview requires apksigner and a dedicated Android signing identity:
# PENGUDROID_WEBVIEW_KEY (PKCS#8 DER) and PENGUDROID_WEBVIEW_CERT (PEM).
#
# PENGUDROID_AURORA_SDK=/path/to/AuroraPlatformSDK-X picks the SDK generation
# (defaults to the newest); the bundled rpmsign-external and the signing of the
# application RPM are taken from it.
#
# Requirements on the build host: Rust 1.93 with the target standard library,
# the cross gcc/ar, the Aurora Platform SDK (qmake runs inside its sb2 target),
# rpmbuild, chrpath, and the prepared Android 17 GSI trees (see docs/AURORA.md).
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

PKG=io.github.denizomer10.PenguDroidPackager
APP=PenguDroidPackager
TOOLCHAIN=${PENGUDROID_RUST_TOOLCHAIN:-1.93}
SPEC="$ROOT/rpm/aurora/packager.spec"
VERSION=$(awk '$1 == "Version:" { print $2; exit }' "$SPEC")
WORK_ROOT="$ROOT/target/aurora-packager"
CARGO_TARGET="$WORK_ROOT/cargo"
QT_BUILD=""    # decided once the Platform SDK is known
ARCH=aarch64
TARGET=""
RELEASE=1
SKIP_CARGO=0
SKIP_QT=0
SKIP_RUNTIME=0
BOOT_IMAGE=0
RUNTIME_PROFILE=default
SPLIT_WEBVIEW=0
AURORA_WEBVIEW=0
CODEC2_ARMV7_RUNTIME=${PENGUDROID_CODEC2_ARMV7_RUNTIME:-}
EMBED_KEY=1
SIGN=1
KEY=""
CERT=""

while [ $# -gt 0 ]; do
    case "$1" in
        --arch) shift; ARCH=${1:?--arch needs aarch64 or armv7hl} ;;
        --target) shift; TARGET=${1:?--target needs an sb2 target name} ;;
        --release) shift; RELEASE=${1:?--release needs a number} ;;
        --key) shift; KEY=${1:?--key needs a pem file} ;;
        --cert) shift; CERT=${1:?--cert needs a pem file} ;;
        --skip-cargo) SKIP_CARGO=1 ;;
        --skip-qt) SKIP_QT=1 ;;
        --skip-runtime) SKIP_RUNTIME=1 ;;
        --boot-image) BOOT_IMAGE=1 ;;
        --compact-runtime) RUNTIME_PROFILE=compact ;;
        --lean-runtime) RUNTIME_PROFILE=lean ;;
        --split-webview) SPLIT_WEBVIEW=1 ;;
        --aurora-webview) AURORA_WEBVIEW=1 ;;
        --codec2-armv7-runtime) shift; CODEC2_ARMV7_RUNTIME=${1:?--codec2-armv7-runtime needs a directory} ;;
        --no-embed-key) EMBED_KEY=0 ;;
        --no-sign) SIGN=0 ;;
        *) echo "error: unknown option $1" >&2; exit 2 ;;
    esac
    shift
done

case "$ARCH" in
    aarch64)
        TRIPLE=aarch64-unknown-linux-gnu
        RPM_TARGET=aarch64-linux
        RPM_ARCH=aarch64
        DEFAULT_CC=aarch64-linux-gnu-gcc
        DEFAULT_AR=aarch64-linux-gnu-ar
        RUNTIME_PREP=arm64
        RUNTIME_NAME=android17-arm64
        MIN_RUNTIME="$ROOT/target/aurora/android17-arm64-minimal/android17-arm64"
        GSI_ROOT="$ROOT/target/aurora/android17-arm64-full/android17-arm64"
        GSI_LIBDIR=lib64
        ABI=arm64-v8a
        STAGE="$WORK_ROOT/package/pengudroid-packager"
        WORK="$WORK_ROOT/rpm"
        ;;
    armv7hl)
        TRIPLE=armv7-unknown-linux-gnueabihf
        RPM_TARGET=armv7hl-linux
        RPM_ARCH=armv7hl
        DEFAULT_CC=arm-linux-gnueabihf-gcc
        DEFAULT_AR=arm-linux-gnueabihf-ar
        RUNTIME_PREP=arm
        RUNTIME_NAME=android17-arm
        MIN_RUNTIME="$ROOT/target/aurora/android17-armv7-minimal/android17-armv7"
        # The pinned GSI is multilib; its 32-bit view is what ARMv7 uses.
        GSI_ROOT="$ROOT/target/aurora/android17-arm64-full/android17-arm64"
        GSI_LIBDIR=lib
        ABI=armeabi-v7a
        STAGE="$WORK_ROOT/$ARCH/package/pengudroid-packager"
        WORK="$WORK_ROOT/$ARCH/rpm"
        ;;
    *) echo "error: unsupported arch: $ARCH" >&2; exit 2 ;;
esac
GSI_ROOT=${PENGUDROID_GSI_ROOT:-$GSI_ROOT}
if [ "$ARCH" = armv7hl ]; then
    if [ -z "$CODEC2_ARMV7_RUNTIME" ] && [ -d "$ROOT/target/aurora/codec2-armv7-runtime" ]; then
        CODEC2_ARMV7_RUNTIME="$ROOT/target/aurora/codec2-armv7-runtime"
    fi
elif [ -n "$CODEC2_ARMV7_RUNTIME" ]; then
    echo 'error: Codec2 ARM32 runtime requires armv7hl' >&2; exit 2
fi
CC=${PENGUDROID_AURORA_CC:-$DEFAULT_CC}
AR=${PENGUDROID_AURORA_AR:-$DEFAULT_AR}
command -v "$CC" >/dev/null || { echo "error: missing $CC" >&2; exit 1; }
command -v "$AR" >/dev/null || { echo "error: missing $AR" >&2; exit 1; }

# --- Platform SDK ----------------------------------------------------------
# PENGUDROID_AURORA_SDK selects one Platform SDK installation (the device's
# OS generation matters: the signing tool of a newer SDK produces signatures
# that older devices cannot read). Without it the newest SDK wins.
SYSROOT=${PENGUDROID_AURORA_SYSROOT:-}
if [ -z "$SYSROOT" ]; then
    SDK_GLOB=${PENGUDROID_AURORA_SDK:-$HOME/AuroraPlatformSDK-*}
    for candidate in $SDK_GLOB/targets/*-"$ARCH"; do
        if [ -f "$candidate/usr/lib/pkgconfig/fontconfig.pc" ]; then
            SYSROOT=$candidate
        fi
    done
fi
# Several SDK versions may be installed; the loop keeps the last (highest) one.
[ -n "$SYSROOT" ] || { echo "error: no Aurora $ARCH target found below ~/AuroraPlatformSDK-*" >&2; exit 1; }
if [ -z "$TARGET" ]; then
    TARGET=$(basename "$SYSROOT")
fi
PSDK_ROOT=$(CDPATH= cd -- "$(dirname -- "$(dirname -- "$SYSROOT")")" && pwd)
SDK_CHROOT="$PSDK_ROOT/sdks/aurora_psdk/sdk-chroot"
[ -x "$SDK_CHROOT" ] || { echo "error: missing $SDK_CHROOT" >&2; exit 1; }
# One qmake build directory per SDK generation; the aarch64/5.2.0.180 one
# keeps its historical location.
if [ -z "$QT_BUILD" ]; then
    QT_BUILD="$WORK_ROOT/$ARCH/qt-$(basename "$PSDK_ROOT")"
    if [ "$ARCH" = aarch64 ] && [ "$(basename "$PSDK_ROOT")" = AuroraPlatformSDK-5.2.0.180 ]; then
        QT_BUILD="$WORK_ROOT/qt"
    fi
fi
QT_HOST_BUILD="$WORK_ROOT/$ARCH/qthost-$(basename "$PSDK_ROOT")"
echo "=== $ARCH: Platform SDK $PSDK_ROOT, target $TARGET ==="

# Host binary used for the architecture-independent de-bionic transform.
HOST_BIN=${PENGUDROID_HOST_BIN:-}
if [ -z "$HOST_BIN" ]; then
    for candidate in "$ROOT/target/debug/pengudroid" "$ROOT/target/release/pengudroid"; do
        [ -x "$candidate" ] && HOST_BIN=$candidate && break
    done
fi
[ -n "$HOST_BIN" ] && [ -x "$HOST_BIN" ] || {
    echo "error: need a host pengudroid binary (cargo build, or set PENGUDROID_HOST_BIN)" >&2
    exit 1
}

export CC AR
export PENGUDROID_AURORA_UNIFIED=1
# The template binary is installed under package names chosen on the device,
# so neither the package nor its library directory may be baked in; the runtime
# derives /usr/share/<package>/lib from the executable name instead.
unset PENGUDROID_AURORA_PACKAGE PENGUDROID_AURORA_LIBDIR PENGUDROID_AURORA_CLI
case "$ARCH" in
    aarch64) export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$CC" ;;
    armv7hl) export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER="$CC" ;;
esac
export PKG_CONFIG_ALLOW_CROSS=1

# rustc's anonymous export map and the shim's Android symbol-version map must
# be combined by LLD; older GNU ld rejects that combination.
RUST_SYSROOT=$(rustc "+$TOOLCHAIN" --print sysroot)
RUST_HOST=$(rustc "+$TOOLCHAIN" -vV | awk '/^host:/ {print $2}')
LLD_DIR="$RUST_SYSROOT/lib/rustlib/$RUST_HOST/bin/gcc-ld"
TARGET_RUSTFLAGS=""
if [ -f "$LLD_DIR/ld.lld" ]; then
    TARGET_RUSTFLAGS="-C link-arg=-B$LLD_DIR -C link-arg=-fuse-ld=lld"
fi
if [ -n "$SYSROOT" ]; then
    TARGET_RUSTFLAGS="$TARGET_RUSTFLAGS -C link-arg=--sysroot=$SYSROOT"
    export PKG_CONFIG_SYSROOT_DIR="$SYSROOT"
    export PKG_CONFIG_PATH="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig"
fi
case "$ARCH" in
    aarch64) export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS:-} $TARGET_RUSTFLAGS" ;;
    armv7hl) export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_RUSTFLAGS="${CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_RUSTFLAGS:-} $TARGET_RUSTFLAGS" ;;
esac

ARTIFACTS="$CARGO_TARGET/$TRIPLE/release"

echo "=== $ARCH: PenguDroid template (cargo $TOOLCHAIN, sysroot $SYSROOT) ==="
if [ "$SKIP_CARGO" -eq 0 ]; then
    CARGO_TARGET_DIR="$CARGO_TARGET" cargo "+$TOOLCHAIN" build --release --offline \
        --target "$TRIPLE" \
        -p pengudroid-cli -p pengudroid-gui -p pengudroid-shim -p pengudroid-gleshim \
        -p pengudroid-hybris-pthread -p pengudroid-vkshim
fi
missing=""
for file in pengudroid-gui libpengudroid_shim.so libpengudroid_gleshim.so \
            libpengudroid_hybris_pthread.so libpengudroid_hybris_pthread_bionic.so libpengudroid_vkshim.so; do
    [ -f "$ARTIFACTS/$file" ] || missing="$missing $file"
done
[ -z "$missing" ] || { echo "error: missing release artifacts:$missing" >&2; exit 1; }

echo "=== $ARCH: minimized Android runtime ==="
if [ "$SKIP_RUNTIME" -eq 0 ]; then
    tools/prepare-aurora-minimal-runtime.sh "$RUNTIME_PREP"
fi
test -f "$MIN_RUNTIME/system/framework/framework.jar" || {
    echo "error: missing minimized runtime $MIN_RUNTIME" >&2; exit 1; }

build_qt() {
    project=$1
    output=$2
    log=$3
    mkdir -p "$output"
    # Some SDKs install the Qt runtime in the build target but keep its
    # matching development headers only in the pristine .default target.
    # sb2 cannot see the sibling target, so stage only the public headers.
    runtime_args=
    if [ ! -e "$SYSROOT/usr/include/RuntimeManager/RuntimeDispatcher" ] &&
       [ -e "$SYSROOT/usr/lib/libruntime-manager-qt5.so.1" ]; then
        # The 5.1 ARMv7 SDK ships these architecture-independent headers
        # only in its matching emulator sysroot. Always link the target DSO.
        for headers in "$SYSROOT.default" "${SYSROOT%-$ARCH}-x86_64.default"; do
            [ -f "$headers/usr/include/RuntimeManager/RuntimeDispatcher" ] || continue
            mkdir -p "$output/runtime-include"
            cp -R "$headers/usr/include/RuntimeManager" "$output/runtime-include/"
            runtime_args=RUNTIME_MANAGER_HEADERS=runtime-include
            break
        done
    fi
    if [ "$output" = "$QT_HOST_BUILD-webview" ]; then
        # Some SDKs only ship these public C++ declarations in a sibling
        # target. Never copy or link the sibling's CEF or WebView binaries.
        headers=${PENGUDROID_WEBVIEW_HEADERS:-"$SYSROOT/usr/include/aurorawebview"}
        if [ ! -f "$headers/webenginecontext.h" ] && [ -z "${PENGUDROID_WEBVIEW_HEADERS:-}" ]; then
            for candidate in "$SYSROOT.default"/usr/include/aurorawebview "$PSDK_ROOT"/targets/*/usr/include/aurorawebview; do
                if [ -f "$candidate/webenginecontext.h" ]; then headers=$candidate; break; fi
            done
        fi
        if [ ! -f "$headers/webenginecontext.h" ]; then
            echo "error: set PENGUDROID_WEBVIEW_HEADERS to the Aurora WebView include directory" >&2
            exit 1
        fi
        mkdir -p "$output/webview-include"
        cp "$headers/webenginecontext.h" "$headers/ieglcontextdelegate.h" "$output/webview-include/"
        runtime_args="$runtime_args WEBVIEW_HEADERS=webview-include"
    fi
    REL_BUILD=$(realpath --relative-to="$HOME" "$output")
    REL_PRO=$(realpath --relative-to="$HOME" "$project")
    if ! "$SDK_CHROOT" bash -c "cd \"\$HOME/$REL_BUILD\" && sb2 -t $TARGET -m sdk-build bash -c 'qmake \"\$HOME/$REL_PRO\" $runtime_args && make -j\$(nproc)'" \
            >"$log" 2>&1; then
        echo "error: qmake/make failed; see $log" >&2
        grep -Ei 'error' -A 3 "$log" | head -40
        exit 1
    fi
}

echo "=== $ARCH: Packager and Qt host (qmake in $TARGET) ==="
if [ "$SKIP_QT" -eq 0 ]; then
    build_qt "$ROOT/packager/$PKG.pro" "$QT_BUILD" "$WORK_ROOT/qt-build-$ARCH.log"
    build_qt "$ROOT/qt-host/pengudroid-qthost.pro" "$QT_HOST_BUILD" "$WORK_ROOT/qt-host-build-$ARCH.log"
    if [ "$AURORA_WEBVIEW" -eq 1 ]; then
        build_qt "$ROOT/qt-host/pengudroid-qthost.pro" "$QT_HOST_BUILD-webview" "$WORK_ROOT/qt-webview-build-$ARCH.log"
    fi
fi
APP_BIN="$QT_BUILD/bin/$PKG"
QT_HOST_BIN="$QT_HOST_BUILD/bin/pengudroid-qthost"
for bin in "$APP_BIN" "$QT_HOST_BIN"; do
    [ -x "$bin" ] || { echo "error: missing $bin" >&2; exit 1; }
done

echo "=== $ARCH: stage $STAGE ==="
PAYLOAD="$STAGE/usr/share/$PKG"
rm -rf "$STAGE"
mkdir -p "$STAGE/usr/bin" "$STAGE/usr/share/applications" \
    "$PAYLOAD/template/lib" "$PAYLOAD/template/runtime" "$PAYLOAD/bin" "$PAYLOAD/keys"

install -m 0755 "$APP_BIN" "$STAGE/usr/bin/$PKG"
install -m 0644 "$ROOT/rpm/aurora/packager.desktop" \
    "$STAGE/usr/share/applications/$PKG.desktop"
for dir in "$ROOT"/rpm/aurora/icons/*/apps; do
    size=${dir%/apps}
    size=${size##*/}
    mkdir -p "$STAGE/usr/share/icons/hicolor/$size/apps"
    install -m 0644 "$dir/$PKG.png" "$STAGE/usr/share/icons/hicolor/$size/apps/$PKG.png"
done
install -m 0644 "$ROOT/LICENSE" "$PAYLOAD/LICENSE"
install -m 0644 "$ROOT/LICENSE" "$PAYLOAD/template/LICENSE"
# In the Packager RPM both are data files. In generated RPMs the Qt host is
# the sole executable and calls PenguDroid through the dynamic loader.
install -m 0644 "$QT_HOST_BIN" "$PAYLOAD/template/qt-host"
# auroraapp.prf injects /usr/share/pengudroid-qthost/lib. That directory
# belongs to the build target, not to the app ID chosen by the worker.
if readelf -d "$PAYLOAD/template/qt-host" | grep -Eq '\((RPATH|RUNPATH)\)'; then
    chrpath -d "$PAYLOAD/template/qt-host"
fi
if readelf -d "$QT_HOST_BIN" | grep -Fq '[libruntime-manager-qt5.so.1]'; then
    printf '1\n' > "$PAYLOAD/template/qt-host.open-uri"
fi
if [ "$AURORA_WEBVIEW" -eq 1 ]; then
    browser="$PAYLOAD/template/qt-host-aurora"
    install -m 0644 "$QT_HOST_BUILD-webview/bin/pengudroid-qthost" "$browser"
    # auroraapp.prf injects a directory named after the build target, not
    # the generated app. Retain only the system CEF loader path.
    chrpath -r /usr/lib/cef "$browser"
    if readelf -d "$browser" | grep -Fq '[libruntime-manager-qt5.so.1]'; then
        printf '1\n' > "$browser.open-uri"
    fi
    if ! grep -aqF 'PENGUDROID_AURORA_WEBVIEW_FD' "$ARTIFACTS/pengudroid-gui"; then
        echo "error: runtime lacks the Aurora WebView bridge; rebuild without --skip-cargo" >&2
        exit 1
    fi
fi
install -m 0644 "$ARTIFACTS/pengudroid-gui" "$PAYLOAD/template/pengudroid"

# Prepared library set: the freshly built shims plus their stand-ins, then the
# de-bionic'd Android libraries of the pinned GSI (first name wins), skipping
# the Bionic sonames the shim provides itself.
for library in libpengudroid_shim.so libpengudroid_gleshim.so \
               libpengudroid_hybris_pthread.so libpengudroid_hybris_pthread_bionic.so libpengudroid_vkshim.so; do
    install -m 0644 "$ARTIFACTS/$library" "$PAYLOAD/template/lib/$library"
done
install -m 0644 "$PAYLOAD/template/lib/libpengudroid_gleshim.so" "$PAYLOAD/template/lib/libEGL.so"
install -m 0644 "$PAYLOAD/template/lib/libpengudroid_shim.so" "$PAYLOAD/template/lib/libaaudio.so"
install -m 0644 "$PAYLOAD/template/lib/libpengudroid_shim.so" "$PAYLOAD/template/lib/libOpenSLES.so"
# The Bionic provider is also the preload shim. Give it a real libc.so
# basename outside LD_LIBRARY_PATH, not a second copy with independent state.
SHIM_PATH="$PAYLOAD/template/lib/libpengudroid_shim.so"
if [ "$ARCH" = aarch64 ]; then
    mkdir -p "$PAYLOAD/template/lib/pengudroid-bionic"
    mv "$SHIM_PATH" "$PAYLOAD/template/lib/pengudroid-bionic/libc.so"
    SHIM_PATH="$PAYLOAD/template/lib/pengudroid-bionic/libc.so"
fi
SHIM_SONAMES="libc.so libm.so libdl.so liblog.so libdl_android.so"
dirs="$GSI_ROOT/system/$GSI_LIBDIR $GSI_ROOT/system/apex/com.android.art/$GSI_LIBDIR"
for extra in "$GSI_ROOT"/system/apex/*/"$GSI_LIBDIR"; do
    [ -d "$extra" ] && dirs="$dirs $extra"
done
for dir in $dirs; do
    for src in "$dir"/*; do
        [ -f "$src" ] || continue
        name=${src##*/}
        case "$name" in *.so) ;; *) continue ;; esac
        skip=0
        for soname in $SHIM_SONAMES; do
            [ "$name" = "$soname" ] && skip=1
        done
        [ "$skip" -eq 1 ] && continue
        [ -e "$PAYLOAD/template/lib/$name" ] && continue
        "$HOST_BIN" de-bionic "$src" "$PAYLOAD/template/lib/$name" >/dev/null
        chmod 0644 "$PAYLOAD/template/lib/$name"
    done
done
# Route guest dlsym(libGLESv2, "gl*") through the same shim as ELF imports.
python3 "$ROOT/tools/build-aurora-gles-forwarder.py" --cc "$CC" \
    "$PAYLOAD/template/lib/libGLESv2.so" "$PAYLOAD/template/lib/libEGL.so" \
    "$PAYLOAD/template/lib/libGLESv2.so"
if [ -n "$CODEC2_ARMV7_RUNTIME" ]; then
    python3 "$ROOT/tools/stage-aurora-codec2-armv7.py" --host-bin "$HOST_BIN" \
        "$CODEC2_ARMV7_RUNTIME" "$PAYLOAD/template/lib"
elif [ "$ARCH" = armv7hl ]; then
    echo 'warning: no ARM32 Codec2 runtime; building without media playback profile and recording' >&2
fi
# Keep Conscrypt's private BoringSSL dependencies distinct from APK OpenSSL.
python3 "$ROOT/tools/aurora_platform_sonames.py" "$PAYLOAD/template/lib"
echo "prepared libraries: $(find "$PAYLOAD/template/lib" -maxdepth 1 -type f | wc -l)"

rm -rf "$PAYLOAD/template/runtime/$RUNTIME_NAME"
cp -a "$MIN_RUNTIME" "$PAYLOAD/template/runtime/$RUNTIME_NAME"
chmod -R u+rwX,go+rX "$PAYLOAD/template/runtime"
if [ "$BOOT_IMAGE" -eq 1 ]; then
    runtime="$PAYLOAD/template/runtime/$RUNTIME_NAME"
    PENGUDROID_HOST_BIN="$HOST_BIN" PENGUDROID_AOT_RUNTIME="$runtime" \
        PENGUDROID_AOT_TOOLCHAIN="$GSI_ROOT/system" PENGUDROID_AURORA_SDK="$PSDK_ROOT" \
        "$ROOT/tools/aot-compile-boot.sh" --arch "$RUNTIME_PREP" \
        "$runtime/system/framework/pengudroid-boot/$RUNTIME_PREP"
fi

# Both profiles ship a verifiable provider. In split mode the two Chromium
# libraries go into the template archive, not into the resource APK.
WEBVIEW_APK="$GSI_ROOT/system/product/app/webview/webview.apk"
WEBVIEW_DIR="$PAYLOAD/template/webview/lib"
WEBVIEW_TARGET_DIR="$PAYLOAD/template/runtime/$RUNTIME_NAME/system/product/app/webview"
mkdir -p "$WEBVIEW_TARGET_DIR" "$WEBVIEW_DIR"
rm -f "$WEBVIEW_TARGET_DIR/webview.apk"
if [ "$SPLIT_WEBVIEW" -eq 1 ]; then
    python3 "$ROOT/tools/split-aurora-webview.py" "$WEBVIEW_APK" "$PAYLOAD/template/webview" \
        --abi "$ABI" --host-bin "$HOST_BIN" \
        --key "${PENGUDROID_WEBVIEW_KEY:?set the Android provider signing key}" \
        --cert "${PENGUDROID_WEBVIEW_CERT:?set the Android provider certificate}"
else
    install -m 0444 "$WEBVIEW_APK" "$PAYLOAD/template/webview/webview.apk"
    for library in libwebviewchromium.so libcrashpad_handler_trampoline.so; do
        unzip -Z1 "$WEBVIEW_APK" "lib/$ABI/$library" | grep -Fxq "lib/$ABI/$library" || {
            echo "error: WebView APK lacks lib/$ABI/$library" >&2; exit 1; }
    done
fi
for library in libwebviewchromium_plat_support.so libwebviewchromium_loader.so; do
    "$HOST_BIN" de-bionic "$GSI_ROOT/system/$GSI_LIBDIR/$library" "$WEBVIEW_DIR/$library" >/dev/null
    chmod 0644 "$WEBVIEW_DIR/$library"
done

# The compiler uses its own Bionic libraries, not the guest shims.
python3 "$ROOT/tools/stage-aurora-dex2oat.py" "$GSI_ROOT/system" "$RUNTIME_PREP" \
    "$PAYLOAD/template/runtime/$RUNTIME_NAME" "$HOST_BIN" "$PAYLOAD/aot"
printf '%s\n' "$RUNTIME_PROFILE" > "$PAYLOAD/template/profile"
awk -f "$ROOT/qt-host/workspace-version.awk" "$ROOT/Cargo.toml" > "$PAYLOAD/template/version"

# Signing tool from the Platform SDK target and the public regular test key.
install -m 0644 "$SYSROOT/usr/bin/rpmsign-external" "$PAYLOAD/bin/rpmsign-external"
[ -n "$KEY" ] || KEY="$HOME/.aurora-cli/keys/regular_key.pem"
[ -n "$CERT" ] || CERT="$HOME/.aurora-cli/keys/regular_cert.pem"
if [ "$EMBED_KEY" -eq 1 ]; then
    if [ -f "$KEY" ] && [ -f "$CERT" ]; then
        install -m 0644 "$KEY" "$PAYLOAD/keys/regular_key.pem"
        install -m 0644 "$CERT" "$PAYLOAD/keys/regular_cert.pem"
    else
        echo "warning: regular key/cert not found ($KEY); packages will stay unsigned" >&2
    fi
fi

echo "=== $ARCH: verify payload ==="
test -f "$PAYLOAD/template/pengudroid"
test -f "$PAYLOAD/template/lib/libart.so"
test -f "$SHIM_PATH"
test -f "$PAYLOAD/template/runtime/$RUNTIME_NAME/system/framework/framework.jar"
test -f "$PAYLOAD/bin/rpmsign-external"
readelf -d "$STAGE/usr/bin/$PKG" | grep -q 'libauroraapp.so.2'
# No nested compression: the outer RPM compresses it, and on device the
# worker seeks to each member and streams it into the output CPIO.
EXCLUSIONS="$WORK/runtime-exclusions.txt"
mkdir -p "$WORK"
: > "$EXCLUSIONS"
if [ "$RUNTIME_PROFILE" = lean ]; then
    # Reject old --skip-cargo artifacts rather than silently losing text or TLS.
    for binary in "$PAYLOAD/template/pengudroid" "$SHIM_PATH"; do
        LC_ALL=C grep -aFq PENGUDROID_SYSTEM_ASSETS "$binary" || {
            echo "error: $binary lacks Aurora system asset support; rebuild without --skip-cargo" >&2
            exit 1
        }
    done
    python3 "$ROOT/tools/aurora_lean_metadata.py" "$PAYLOAD/template/runtime/$RUNTIME_NAME"
fi
if [ "$RUNTIME_PROFILE" != default ]; then
    python3 "$ROOT/tools/aurora-runtime-exclusions.py" "$PAYLOAD/template" \
        --host-bin "$HOST_BIN" --runtime "$RUNTIME_NAME" --profile "$RUNTIME_PROFILE" > "$EXCLUSIONS"
fi
tar --format=ustar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
    --hard-dereference --anchored --no-wildcards --exclude=webview/webview.apk \
    --exclude-from="$EXCLUSIONS" -C "$PAYLOAD/template" \
    -cf "$PAYLOAD/template.tar" lib runtime webview
chmod 0644 "$PAYLOAD/template.tar"
rm -rf "$PAYLOAD/template/lib" "$PAYLOAD/template/runtime" "$WEBVIEW_DIR"
du -sh "$PAYLOAD/template.tar" "$PAYLOAD/template" "$STAGE/usr/bin/$PKG"

echo "=== $ARCH: pack RPM ==="
# Keep previous releases available for rollback until the new RPM is verified.
mkdir -p "$WORK/rpm/SOURCES" "$WORK/rpm/BUILD"
tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
    -C "$(dirname "$STAGE")" -czf "$WORK/rpm/SOURCES/pengudroid-packager.tar.gz" \
    pengudroid-packager
rpmbuild -bb "$SPEC" --target "$RPM_TARGET" \
    --define "_topdir $WORK/rpm" \
    --define "_builddir $WORK/rpm/BUILD" \
    --define "packager_release $RELEASE" >/dev/null
RPM="$WORK/rpm/RPMS/$RPM_ARCH/$PKG-$VERSION-$RELEASE.$RPM_ARCH.rpm"
[ -f "$RPM" ] || { echo "error: rpmbuild did not produce $RPM" >&2; exit 1; }

if [ "$SIGN" -eq 1 ]; then
    "$SDK_CHROOT" rpmsign-external sign --force \
        --key="$HOME/.aurora-cli/keys/regular_key.pem" \
        --cert="$HOME/.aurora-cli/keys/regular_cert.pem" "$RPM"
fi
ls -lh "$RPM"
sha256sum "$RPM"
echo "$RPM" > "$WORK_ROOT/last-rpm-$ARCH"
