#!/bin/sh
# Build the PenguDroid Aurora package with the Qt/Silica presentation host
# (the aurora-qt branch).
#
# MaxNext (io.github.denizomer10.MaxNext) is the user-facing package: the
# Silica host replaced the daemon's own Wayland window, so the package keeps
# its name, icon and data directory (~/.local/share/io.github.denizomer10/
# MaxNext) and installs over the older daemon-only builds. It carries the
# same payload as before (the original APK, the observed MAX/ART library
# closure, the minimized data-only runtime).
#
# --package io.github.denizomer10.PenguDroidQtHost builds the same thing as
# the development package, which can be installed side by side with MaxNext.
#
# Usage:
#   tools/build-aurora-qt-host.sh [--arch aarch64|armv7hl] [--release N]
#                                 [--package io.github.denizomer10.MaxNext]
#                                 [--skip-build] [--skip-qt] [--pack-only]
#                                 [--streamcamera-pool-guard] [--codec2-armv7-probe DIR]
#                                 [--codec2-armv7-runtime DIR]
#                                 [--graphic-buffer-probe FILE] [--zero-copy-probe FILE]
#                                 [--armv7-jump-probe FILE] [--armv7-boot-image-from SYSROOT]
#                                 [--camera2-discovery|--camera2-preview|--camera2-photo|--camera2-video] [--no-sign]
#
# Set PENGUDROID_AOT=1 to compile the MaxNext APK for AArch64 and enable
# automatic JIT warm-up in the dedicated Qt build. ARMv7 defaults to AOT.
#
# The Rust cross-build and base staging reuse tools/build-aurora-rpm.sh
# (--no-rpm) under the package name; this script then adds the MaxNext
# payload, the Silica binary as /usr/bin/<package> plus the multi-call
# binary under /usr/share/<package>/runtime-bin, the desktop entry and icon
# for the package, and packs the RPM from rpm/aurora/qthost.spec.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
cd "$ROOT"

PACKAGE=io.github.denizomer10.MaxNext
TOOLCHAIN=${PENGUDROID_RUST_TOOLCHAIN:-1.93}
SPEC="$ROOT/rpm/aurora/qthost.spec"
case "$PACKAGE" in
    io.github.denizomer10.MaxNext)
        DESKTOP="$ROOT/rpm/aurora/qthost-maxnext.desktop"
        ICON_SOURCE="$ROOT/rpm/aurora/maxnext.png"
        RELEASE_SUFFIX=".aurora"
        ;;
    io.github.denizomer10.PenguDroidQtHost)
        DESKTOP="$ROOT/rpm/aurora/qthost.desktop"
        ICON_SOURCE="$ROOT/logo.png"
        RELEASE_SUFFIX=".qt"
        ;;
    *) echo "error: unknown package $PACKAGE" >&2; exit 2 ;;
esac
ARCH=aarch64
RELEASE=1
VERSION=0.3.0
SKIP_BUILD=0
SKIP_QT=0
PACK_ONLY=0
ANDROID_WEBVIEW=0
STREAMCAMERA_POOL_GUARD=0
CODEC2_ARMV7_PROBE=
CODEC2_ARMV7_RUNTIME=${PENGUDROID_CODEC2_ARMV7_RUNTIME:-}
GRAPHIC_BUFFER_PROBE=
ZERO_COPY_PROBE=
ARMV7_JUMP_PROBE=
ARMV7_BOOT_IMAGE_FROM=
CAMERA2_MODE=
SIGN=1

while [ $# -gt 0 ]; do
    case "$1" in
        --arch) shift; ARCH=${1:?--arch needs aarch64 or armv7hl} ;;
        --release) shift; RELEASE=${1:?--release needs a number} ;;
        --package)
            shift
            PACKAGE=${1:?--package needs a package name}
            case "$PACKAGE" in
                io.github.denizomer10.MaxNext)
                    DESKTOP="$ROOT/rpm/aurora/qthost-maxnext.desktop"
                    ICON_SOURCE="$ROOT/rpm/aurora/maxnext.png"
                    RELEASE_SUFFIX=".aurora" ;;
                io.github.denizomer10.PenguDroidQtHost)
                    DESKTOP="$ROOT/rpm/aurora/qthost.desktop"
                    ICON_SOURCE="$ROOT/logo.png"
                    RELEASE_SUFFIX=".qt" ;;
                *) echo "error: unknown package $PACKAGE" >&2; exit 2 ;;
            esac ;;
        --skip-build) SKIP_BUILD=1 ;;
        --skip-qt) SKIP_QT=1 ;;
        --pack-only) PACK_ONLY=1 ;;
        --android-webview) ANDROID_WEBVIEW=1 ;;
        --streamcamera-pool-guard) STREAMCAMERA_POOL_GUARD=1 ;;
        --codec2-armv7-probe) shift; CODEC2_ARMV7_PROBE=${1:?--codec2-armv7-probe needs a directory} ;;
        --codec2-armv7-runtime) shift; CODEC2_ARMV7_RUNTIME=${1:?--codec2-armv7-runtime needs a directory} ;;
        --graphic-buffer-probe) shift; GRAPHIC_BUFFER_PROBE=${1:?--graphic-buffer-probe needs a file} ;;
        --zero-copy-probe) shift; ZERO_COPY_PROBE=${1:?--zero-copy-probe needs a file} ;;
        --armv7-jump-probe) shift; ARMV7_JUMP_PROBE=${1:?--armv7-jump-probe needs a file} ;;
        --armv7-boot-image-from) shift; ARMV7_BOOT_IMAGE_FROM=${1:?--armv7-boot-image-from needs a full Android 17 ARM32 sysroot} ;;
        --camera2-discovery|--camera2-preview|--camera2-photo|--camera2-video) CAMERA2_MODE=$1 ;;
        --no-sign) SIGN=0 ;;
        *) echo "error: unknown option" >&2; exit 2 ;;
    esac
    shift
done

TARGET=${CARGO_TARGET_DIR:-$ROOT/target}
AURORA="$TARGET/aurora"
case "$ARCH" in
    aarch64)
        WORK="$AURORA"
        RUNTIME_DIR=android17-arm64
        ;;
    armv7hl)
        [ "$PACKAGE" = io.github.denizomer10.MaxNext ] || {
            echo 'error: ARMv7hl payload is currently staged for MaxNext only' >&2; exit 2;
        }
        if [ -z "$CODEC2_ARMV7_RUNTIME" ] && [ -d "$AURORA/codec2-armv7-runtime" ] && [ "$PACK_ONLY" -eq 0 ]; then
            CODEC2_ARMV7_RUNTIME="$AURORA/codec2-armv7-runtime"
        fi
        [ "$STREAMCAMERA_POOL_GUARD" -eq 0 ] || {
            echo 'error: the StreamCamera diagnostic guard requires AArch64' >&2; exit 2;
        }
        WORK="$AURORA/armv7hl"
        RUNTIME_DIR=android17-arm
        ;;
    *) echo "error: unsupported architecture $ARCH" >&2; exit 2 ;;
esac
STAGE="$WORK/package/pengudroid-aurora"
ARTIFACTS="$TARGET/aarch64-unknown-linux-gnu/release"

if [ -n "$ARMV7_BOOT_IMAGE_FROM" ]; then
    [ "$ARCH" = armv7hl ] && [ "$PACK_ONLY" -eq 0 ] || {
        echo 'error: --armv7-boot-image-from requires ARMv7 payload assembly' >&2; exit 2;
    }
    [ -s "$ARMV7_BOOT_IMAGE_FROM/system/framework/arm/boot.art" ] || {
        echo 'error: missing ARM32 boot.art in the full sysroot' >&2; exit 2;
    }
fi

if [ "$ANDROID_WEBVIEW" -eq 1 ]; then
    [ "$PACK_ONLY" -eq 0 ] || { echo 'error: --android-webview requires payload assembly (without --pack-only)' >&2; exit 2; }
    FULL_SYSTEM="$AURORA/android17-arm64-full/android17-arm64/system"
    WEBVIEW_APK=${PENGUDROID_WEBVIEW_APK:-$FULL_SYSTEM/product/app/webview/webview.apk}
    if [ "$ARCH" = armv7hl ]; then
        WEBVIEW_LIBS=${PENGUDROID_WEBVIEW_LIBS:-$AURORA/webview-provider-arm}
        if [ -z "${PENGUDROID_WEBVIEW_LIBS:-}" ]; then
            HOST_BIN=${PENGUDROID_HOST_BIN:-$TARGET/debug/pengudroid}
            SCRATCH=$(mktemp -d)
            trap 'rm -rf "$SCRATCH"' EXIT
            mkdir -p "$WEBVIEW_LIBS"
            for library in libwebviewchromium.so libcrashpad_handler_trampoline.so; do
                unzip -p "$WEBVIEW_APK" "lib/armeabi-v7a/$library" > "$SCRATCH/$library"
                "$HOST_BIN" de-bionic "$SCRATCH/$library" "$WEBVIEW_LIBS/$library" >/dev/null
            done
            for library in libwebviewchromium_plat_support.so libwebviewchromium_loader.so; do
                "$HOST_BIN" de-bionic "$FULL_SYSTEM/lib/$library" "$WEBVIEW_LIBS/$library" >/dev/null
            done
        fi
    else
        WEBVIEW_LIBS=${PENGUDROID_WEBVIEW_LIBS:-$AURORA/webview-provider-arm64}
    fi
    for input in "$WEBVIEW_APK" "$WEBVIEW_LIBS/libwebviewchromium.so" \
        "$WEBVIEW_LIBS/libwebviewchromium_plat_support.so" "$WEBVIEW_LIBS/libwebviewchromium_loader.so" \
        "$WEBVIEW_LIBS/libcrashpad_handler_trampoline.so"; do
        [ -s "$input" ] || { echo "error: missing Android WebView input: $input" >&2; exit 1; }
    done
fi

if [ "$PACK_ONLY" -eq 0 ]; then
    echo "=== base PenguDroid build and staging (tools/build-aurora-rpm.sh) ==="
    if [ "$SKIP_BUILD" -eq 1 ]; then
        PENGUDROID_AURORA_PACKAGE="$PACKAGE" \
            tools/build-aurora-rpm.sh --arch "$ARCH" --no-rpm --skip-build
    else
        PENGUDROID_AURORA_PACKAGE="$PACKAGE" \
            tools/build-aurora-rpm.sh --arch "$ARCH" --no-rpm
    fi
fi
test -x "$STAGE/usr/bin/$PACKAGE" || {
    echo "error: base staging missing $STAGE/usr/bin/$PACKAGE" >&2
    exit 1
}

# --- MaxNext payload (APK, library closure, runtime) ---------------------
DEST="$STAGE/usr/share/$PACKAGE"
if [ "$PACK_ONLY" -eq 0 ] && [ "$ARCH" = armv7hl ]; then
    tools/build-aurora-maxnext-armv7hl.sh --skip-build --stage-only
    mv -f "$DEST/lib/libpengudroid_gleshim.so" "$DEST/lib/libEGL.so"
    python3 tools/build-aurora-gles-forwarder.py --cc "${PENGUDROID_AURORA_CC:-arm-linux-gnueabihf-gcc}" \
        "$DEST/lib/libGLESv2.so" "$DEST/lib/libEGL.so" "$DEST/lib/libGLESv2.so"
elif [ "$PACK_ONLY" -eq 0 ]; then
    # Reuse the AArch64 development payload and overlay our fresh shims.
    PAYLOAD="$AURORA/maxnext-rpm/stage/pengudroid-aurora/usr/share/io.github.denizomer10.MaxNext"
    MIN_RUNTIME="$AURORA/android17-arm64-minimal/android17-arm64"
    [ -f "$PAYLOAD/apps/MaxNext.apk" ] || {
        echo "error: missing MaxNext payload; build the MaxNext dev package first ($PAYLOAD)" >&2
        exit 1
    }
    echo "=== assemble the MaxNext payload under $PACKAGE ==="
    mkdir -p "$DEST/apps" "$DEST/runtime"

    # Library closure from the working MaxNext package (de-bionic'd ART and
    # MAX libraries, host BoringSSL pair), with this branch's fresh shims
    # overlaid so the daemon-side Qt-host code travels with the package.
    rm -rf "$DEST/lib"
    cp -a "$PAYLOAD/lib" "$DEST/lib"
    for library in libpengudroid_shim.so libpengudroid_gleshim.so \
                   libpengudroid_hybris_pthread.so libpengudroid_hybris_pthread_bionic.so libpengudroid_vkshim.so; do
        install -m 0644 "$ARTIFACTS/$library" "$DEST/lib/$library"
    done
    # Keep one EGL implementation on disk. The Qt launcher preloads libEGL.so
    # itself; a second copy creates a second Host/Hybris namespace on dlopen.
    mv -f "$DEST/lib/libpengudroid_gleshim.so" "$DEST/lib/libEGL.so"
    # Host audio stand-ins, matching the MaxNext dev package.
    install -m 0644 "$DEST/lib/libpengudroid_shim.so" "$DEST/lib/libaaudio.so"
    install -m 0644 "$DEST/lib/libpengudroid_shim.so" "$DEST/lib/libOpenSLES.so"

    install -m 0444 "$PAYLOAD/apps/MaxNext.apk" "$DEST/apps/MaxNext.apk"
    rm -rf "$DEST/runtime/android17-arm64"
    cp -a "$MIN_RUNTIME" "$DEST/runtime/android17-arm64"
    if [ "${PENGUDROID_AOT:-0}" = 1 ]; then
        OAT="$DEST/apps/oat/arm64/MaxNext"
        PENGUDROID_AOT_RUNTIME="$DEST/runtime/android17-arm64" \
            tools/aot-compile-apk.sh --arch arm64 "$DEST/apps/MaxNext.apk" "$OAT"
        test -s "$OAT/000-classes.odex"
        rm -f "$OAT/dex2oat.log"
    fi
fi

if [ "$PACK_ONLY" -eq 0 ]; then
    if [ -n "$ARMV7_BOOT_IMAGE_FROM" ]; then
        system="$DEST/runtime/$RUNTIME_DIR/system"
        source="$ARMV7_BOOT_IMAGE_FROM/system"
        for jar in framework/framework.jar apex/com.android.art/javalib/core-oj.jar \
            apex/com.android.art/javalib/core-libart.jar; do
            cmp -s "$system/$jar" "$source/$jar" || {
                echo "error: experimental boot image and packaged runtime differ: $jar" >&2; exit 1;
            }
        done
        images="$system/framework/pengudroid-boot/arm"
        mkdir -p "$images"
        for art in "$source/framework/arm/"boot*.art; do
            base=${art%.art}
            # Some ART extensions deliberately carry an empty vdex.
            for ext in art oat vdex; do
                install -m 0444 "$base.$ext" "$images/"
            done
        done
        echo "=== staged experimental ARM32 boot image (off unless PENGUDROID_ART_BOOT_IMAGE=1) ==="
    fi
    if [ "$ANDROID_WEBVIEW" -eq 1 ]; then
        # Keep the original signed APK intact. Sailjail cannot map executables
        # from the guest's data directory, so ship prepared native code in /opt/app.
        install -D -m 0444 "$WEBVIEW_APK" \
            "$DEST/runtime/$RUNTIME_DIR/system/product/app/webview/webview.apk"
        mkdir -p "$DEST/lib/ru.oneme.app"
        for library in libwebviewchromium.so libwebviewchromium_plat_support.so \
                       libwebviewchromium_loader.so libcrashpad_handler_trampoline.so; do
            install -m 0644 "$WEBVIEW_LIBS/$library" "$DEST/lib/ru.oneme.app/$library"
        done
    fi

    test -f "$DEST/lib/libart.so"
    test -f "$DEST/apps/MaxNext.apk"
    test -f "$DEST/runtime/$RUNTIME_DIR/system/framework/framework.jar"
    du -sh "$DEST/lib" "$DEST/runtime" "$DEST/apps"
fi

# --- Silica application (qmake inside the Platform SDK target) -----------
SYSROOT=${PENGUDROID_QT_SYSROOT:-}
if [ -z "$SYSROOT" ]; then
    for candidate in "$HOME"/AuroraPlatformSDK-*/targets/*-"$ARCH"; do
        if [ -f "$candidate/usr/lib/pkgconfig/fontconfig.pc" ]; then
            SYSROOT=$candidate
        fi
    done
fi
[ -n "$SYSROOT" ] || { echo "error: no Aurora $ARCH target found below ~/AuroraPlatformSDK-*" >&2; exit 1; }
SB2_TARGET=$(basename "$SYSROOT")
PSDK_ROOT=$(CDPATH= cd -- "$(dirname "$(dirname "$SYSROOT")")" && pwd)
SDK_CHROOT="$PSDK_ROOT/sdks/aurora_psdk/sdk-chroot"
[ -x "$SDK_CHROOT" ] || { echo "error: missing $SDK_CHROOT" >&2; exit 1; }

QT_BUILD="$TARGET/aurora-qt-host/qt"
[ "$ARCH" != armv7hl ] || QT_BUILD="$TARGET/aurora-qt-host/armv7hl/qt"
if [ "$SKIP_QT" -eq 0 ] && [ "$PACK_ONLY" -eq 0 ]; then
    echo "=== Silica application (qmake in $SB2_TARGET) ==="
    mkdir -p "$QT_BUILD"
    REL_BUILD=$(realpath --relative-to="$HOME" "$QT_BUILD")
    REL_PRO=$(realpath --relative-to="$HOME" "$ROOT/qt-host/pengudroid-qthost.pro")
    QT_LOG="$(dirname "$QT_BUILD")/qt-build.log"
    if ! "$SDK_CHROOT" bash -c "cd \"\$HOME/$REL_BUILD\" && sb2 -t $SB2_TARGET -m sdk-build bash -c 'qmake \"\$HOME/$REL_PRO\" && make -j\$(nproc)'" \
            >"$QT_LOG" 2>&1; then
        echo "error: qmake/make failed; see $QT_LOG" >&2
        grep -E 'error:|Error' -A 3 "$QT_LOG" | head -40
        exit 1
    fi
fi
APP_BIN="$QT_BUILD/bin/pengudroid-qthost"
[ -x "$APP_BIN" ] || { echo "error: missing $APP_BIN" >&2; exit 1; }

echo "=== stage the Silica binary as /usr/bin/$PACKAGE ==="
# The package's main binary must be the Silica application (validator: the
# desktop Exec names it and the silica-qt5 booster needs its Q_DECL_EXPORT
# main). The multi-call PenguDroid binary moves under the share tree WITHOUT
# the executable bit (the regular profile only allows /usr/bin/<package> to
# be executable); it is run through the dynamic loader, exactly like the
# packager runs its template binary. Its library paths are baked at build
# time, so its location is free.
RUNTIME_BIN="$STAGE/usr/share/$PACKAGE/runtime-bin"
mkdir -p "$RUNTIME_BIN"
if [ "$PACK_ONLY" -eq 0 ]; then
    install -m 0644 "$STAGE/usr/bin/$PACKAGE" "$RUNTIME_BIN/pengudroid"
fi
# On a re-pack /usr/bin already contains the Silica frontend, not the CLI.
if [ ! -s "$RUNTIME_BIN/pengudroid" ] || cmp -s "$RUNTIME_BIN/pengudroid" "$APP_BIN"; then
    echo 'error: staging has no distinct PenguDroid runtime; rebuild without --pack-only' >&2
    exit 1
fi
# Inert unless explicitly preloaded into the separate developer-shell
# diagnostic daemon. Aurora won't map unsigned scratch shared objects.
GUARD="$RUNTIME_BIN/libstreamcamera-pool-guard.so"
rm -f "$GUARD"
if [ "$STREAMCAMERA_POOL_GUARD" -eq 1 ]; then
    "${PENGUDROID_AARCH64_CC:-aarch64-linux-gnu-gcc}" -O2 -Wall -Wextra -Werror \
        -shared -fPIC -Wl,-z,now,-z,relro -o "$GUARD" \
        tools/diagnostics/streamcamera-pool-guard.c tools/diagnostics/streamcamera-pool-guard.S -ldl
    chmod 0644 "$GUARD"
fi
ARM_PLAYER=
if [ "$ARCH" = armv7hl ] && [ -z "$CODEC2_ARMV7_RUNTIME" ] && [ -f "$DEST/lib/libcodec2_hidl@1.0.so" ]; then
    CODEC2_ARMV7_RUNTIME="$DEST/lib"
fi
if [ -n "$CODEC2_ARMV7_RUNTIME" ]; then
    [ "$ARCH" = armv7hl ] || { echo 'error: Codec2 ARM32 runtime requires armv7hl' >&2; exit 2; }
    HOST_BIN=${PENGUDROID_HOST_BIN:-$TARGET/debug/pengudroid}
    [ -x "$HOST_BIN" ] || HOST_BIN="$TARGET/release/pengudroid"
    set -- --allow-avc-only
    [ "$CAMERA2_MODE" != --camera2-video ] || set -- --require-video
    ARM_PLAYER=$(python3 tools/stage-aurora-codec2-armv7.py "$CODEC2_ARMV7_RUNTIME" "$DEST/lib" \
        --host-bin "$HOST_BIN" "$@")
elif [ "$ARCH" = armv7hl ] && [ "$CAMERA2_MODE" = --camera2-video ]; then
    echo 'error: --camera2-video requires an ARM32 Codec2 runtime with AVC and AAC encoders' >&2
    exit 2
fi
# The decoder check is inert and outside the app's library search path.
# Aurora refuses mmap(PROT_EXEC) for unsigned scratch ELF files, even in /tmp.
PROBE_DST="$RUNTIME_BIN/codec2-armv7-probe"
rm -rf "$PROBE_DST"
if [ -n "$CODEC2_ARMV7_PROBE" ]; then
    [ "$ARCH" = armv7hl ] || { echo 'error: Codec2 ARM32 probe requires armv7hl' >&2; exit 2; }
    mkdir -p "$PROBE_DST"
    for input in load create-probe.so libcodec2_hidl@1.0.so libcodec2_soft_avcdec.so \
                 libcodec2_soft_common.so fixture.packets fixture.json; do
        install -m 0644 "$CODEC2_ARMV7_PROBE/$input" "$PROBE_DST/$input"
    done
    python3 - "$PROBE_DST" <<'PY'
from pathlib import Path
import sys
root = Path(sys.argv[1])
for path in [root / 'load', *root.glob('*.so')]:
    header = path.read_bytes()[:20]
    if header[:6] != b'\x7fELF\x01\x01' or int.from_bytes(header[18:20], 'little') != 40:
        raise SystemExit(f'Not ELF32 ARM: {path}')
PY
    install -m 0644 tools/diagnostics/run-codec2-create-phone.sh "$PROBE_DST/run.sh"
fi
# Same rule for the GraphicBuffer lifetime check: a signed, inert ELF outside
# the app's library search path. Inclusion alone runs nothing.
BUFFER_PROBE_DST="$RUNTIME_BIN/graphic-buffer-probe"
rm -rf "$BUFFER_PROBE_DST"
if [ -n "$GRAPHIC_BUFFER_PROBE" ]; then
    [ "$ARCH" = armv7hl ] || { echo 'error: GraphicBuffer probe requires armv7hl' >&2; exit 2; }
    mkdir -p "$BUFFER_PROBE_DST"
    install -m 0644 "$GRAPHIC_BUFFER_PROBE" "$BUFFER_PROBE_DST/check-graphic-buffer-singleton"
    python3 - "$BUFFER_PROBE_DST/check-graphic-buffer-singleton" <<'PY'
from pathlib import Path
import sys
header = Path(sys.argv[1]).read_bytes()[:20]
if header[:6] != b'\x7fELF\x01\x01' or int.from_bytes(header[18:20], 'little') != 40:
    raise SystemExit('Not ELF32 ARM')
PY
    install -m 0644 tools/diagnostics/run-graphic-buffer-singleton-phone.sh "$BUFFER_PROBE_DST/run.sh"
fi
# Signed ARMv7 jump-stack regression, invoked only by the developer loader.
JUMP_PROBE_DST="$RUNTIME_BIN/check-armv7-jump-stack"
rm -f "$JUMP_PROBE_DST"
if [ -n "$ARMV7_JUMP_PROBE" ]; then
    [ "$ARCH" = armv7hl ] || { echo 'error: jump probe requires armv7hl' >&2; exit 2; }
    python3 - "$ARMV7_JUMP_PROBE" <<'PY'
from pathlib import Path
import sys
header = Path(sys.argv[1]).read_bytes()[:20]
if header[:6] != b'\x7fELF\x01\x01' or int.from_bytes(header[18:20], 'little') != 40:
    raise SystemExit('Not ELF32 ARM')
PY
    install -m 0644 "$ARMV7_JUMP_PROBE" "$JUMP_PROBE_DST"
fi
# Same rule for the zero-copy video check: a signed, inert ELF outside the
# app's library search path. Inclusion alone runs nothing.
ZERO_COPY_DST="$RUNTIME_BIN/zero-copy-video-probe"
rm -rf "$ZERO_COPY_DST"
if [ -n "$ZERO_COPY_PROBE" ]; then
    [ "$ARCH" = armv7hl ] || { echo 'error: zero-copy probe requires armv7hl' >&2; exit 2; }
    mkdir -p "$ZERO_COPY_DST"
    install -m 0644 "$ZERO_COPY_PROBE" "$ZERO_COPY_DST/check-zero-copy-video"
    python3 - "$ZERO_COPY_DST/check-zero-copy-video" <<'PY'
from pathlib import Path
import sys
header = Path(sys.argv[1]).read_bytes()[:20]
if header[:6] != b'\x7fELF\x01\x01' or int.from_bytes(header[18:20], 'little') != 40:
    raise SystemExit('Not ELF32 ARM')
PY
    install -m 0644 tools/diagnostics/run-zero-copy-video-phone.sh "$ZERO_COPY_DST/run.sh"
fi
rm -f "$STAGE/usr/bin/$PACKAGE"
install -m 0755 "$APP_BIN" "$STAGE/usr/bin/$PACKAGE"
DESKTOP_DEST="$STAGE/usr/share/applications/$PACKAGE.desktop"
install -m 0644 "$DESKTOP" "$DESKTOP_DEST"
if [ "$ARM_PLAYER" = playback ] || [ "$ARM_PLAYER" = recording ]; then
    sed -i '/^Exec=/s/$/ --media-codec2/' "$DESKTOP_DEST"
fi
if [ -n "$CAMERA2_MODE" ]; then
    # Sailjail only admits arguments present in the signed desktop Exec.
    # This applies to this test RPM only, not the normal desktop entry.
    sed -i "/^Exec=/s/$/ $CAMERA2_MODE/" "$DESKTOP_DEST"
    if ! grep -Eq '^Permissions=([^;]*;)*Camera(;|$)' "$DESKTOP_DEST"; then
        sed -i '/^Permissions=/s/$/;Camera/' "$DESKTOP_DEST"
    fi
    if [ "$CAMERA2_MODE" = --camera2-video ]; then
        if ! grep -Eq '^Exec=.* --microphone( |$)' "$DESKTOP_DEST"; then
            sed -i '/^Exec=/s/$/ --microphone/' "$DESKTOP_DEST"
        fi
        if ! grep -Eq '^Permissions=([^;]*;)*Microphone(;|$)' "$DESKTOP_DEST"; then
            sed -i '/^Permissions=/s/$/;Microphone/' "$DESKTOP_DEST"
        fi
    fi
fi
# Drop the obsolete RPM-version marker when repacking older staging trees.
rm -f -- "$DEST/pengudroid-version"
install -m 0644 "$ICON_SOURCE" "$STAGE/usr/share/icons/hicolor/256x256/apps/$PACKAGE.png"
# Aurora's launcher uses these sizes.
if command -v ffmpeg >/dev/null 2>&1; then
    for size in 86 108 128 172; do
        dir="$STAGE/usr/share/icons/hicolor/${size}x${size}/apps"
        mkdir -p "$dir"
        ffmpeg -loglevel error -y -i "$ICON_SOURCE" -vf "scale=$size:$size" \
            -frames:v 1 "$dir/$PACKAGE.png"
    done
fi

echo "=== pack RPM ==="
rm -rf "$WORK/rpm/RPMS"
mkdir -p "$WORK/rpm/SOURCES" "$WORK/rpm/BUILD"
tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
    -C "$WORK/package" -czf "$WORK/rpm/SOURCES/pengudroid-aurora.tar.gz" \
    pengudroid-aurora
rpmbuild -bb "$SPEC" --target "$ARCH-linux" \
    --define "_topdir $WORK/rpm" \
    --define "_builddir $WORK/rpm/BUILD" \
    --define "qthost_package $PACKAGE" \
    --define "qthost_version $VERSION" \
    --define "qthost_release $RELEASE" \
    --define "qthost_release_suffix $RELEASE_SUFFIX" >/dev/null
RPM="$WORK/rpm/RPMS/$ARCH/$PACKAGE-$VERSION-$RELEASE$RELEASE_SUFFIX.$ARCH.rpm"
[ -f "$RPM" ] || { echo "error: rpmbuild did not produce $RPM" >&2; exit 1; }

if [ "$SIGN" -eq 1 ]; then
    PSDK_CHROOT=$(echo "$HOME"/AuroraPlatformSDK-*/sdks/aurora_psdk/sdk-chroot | awk '{print $NF}')
    "$PSDK_CHROOT" rpmsign-external sign --force \
        --key="$HOME/.aurora-cli/keys/regular_key.pem" \
        --cert="$HOME/.aurora-cli/keys/regular_cert.pem" "$RPM"
fi
ls -lh "$RPM"
sha256sum "$RPM"
