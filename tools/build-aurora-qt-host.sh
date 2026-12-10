#!/bin/sh
# Build the PenguDroid Aurora package with the Qt/Silica presentation host
# (the aurora-qt branch) as a STANDALONE package:
# io.github.denizomer10.PenguDroidQtHost.
#
# The package carries the same MaxNext payload as the development MaxNext
# RPM (original APK, the observed MAX/ART library closure, the minimized
# data-only runtime), so the two presentation paths - the daemon's own
# Wayland window (io.github.denizomer10.MaxNext) and the Silica host (this
# package) - can be installed side by side.
#
# Usage:
#   tools/build-aurora-qt-host.sh [--arch aarch64] [--release N]
#                                 [--skip-build] [--skip-qt] [--pack-only]
#                                 [--no-sign]
#
# The Rust cross-build and base staging reuse tools/build-aurora-rpm.sh
# (--no-rpm) under the new package name; this script then adds the MaxNext
# payload, the Silica binary as /usr/bin/<package> plus the multi-call
# binary under /usr/share/<package>/runtime-bin, the Qt-host desktop entry
# and packs the RPM from rpm/aurora/qthost.spec.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
cd "$ROOT"

PACKAGE=io.github.denizomer10.PenguDroidQtHost
SOURCE_PACKAGE=io.github.denizomer10.MaxNext
TOOLCHAIN=${PENGUDROID_RUST_TOOLCHAIN:-1.93}
SPEC="$ROOT/rpm/aurora/qthost.spec"
DESKTOP="$ROOT/rpm/aurora/qthost.desktop"
ICON_SOURCE="$ROOT/logo.png"
ARCH=aarch64
RELEASE=1
SKIP_BUILD=0
SKIP_QT=0
PACK_ONLY=0
SIGN=1

while [ $# -gt 0 ]; do
    case "$1" in
        --arch) shift; ARCH=${1:?--arch needs aarch64 or armv7hl} ;;
        --release) shift; RELEASE=${1:?--release needs a number} ;;
        --skip-build) SKIP_BUILD=1 ;;
        --skip-qt) SKIP_QT=1 ;;
        --pack-only) PACK_ONLY=1 ;;
        --no-sign) SIGN=0 ;;
        *) echo "error: unknown option" >&2; exit 2 ;;
    esac
    shift
done

[ "$ARCH" = aarch64 ] || {
    echo "error: aurora-qt currently supports aarch64 (the gralloc import path)" >&2
    exit 2
}

TARGET=${CARGO_TARGET_DIR:-$ROOT/target}
WORK="$TARGET/aurora"
STAGE="$WORK/package/pengudroid-aurora"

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
PAYLOAD="$TARGET/aurora/maxnext-rpm/stage/pengudroid-aurora/usr/share/$SOURCE_PACKAGE"
MIN_RUNTIME="$TARGET/aurora/android17-arm64-minimal/android17-arm64"
ARTIFACTS="$TARGET/aarch64-unknown-linux-gnu/release"
[ -f "$PAYLOAD/apps/MaxNext.apk" ] || {
    echo "error: missing MaxNext payload; build the MaxNext dev package first ($PAYLOAD)" >&2
    exit 1
}

if [ "$PACK_ONLY" -eq 0 ]; then
    echo "=== assemble the MaxNext payload under $PACKAGE ==="
    DEST="$STAGE/usr/share/$PACKAGE"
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
    # Host graphics and audio stand-ins, matching the MaxNext dev package.
    install -m 0644 "$DEST/lib/libpengudroid_gleshim.so" "$DEST/lib/libEGL.so"
    install -m 0644 "$DEST/lib/libpengudroid_shim.so" "$DEST/lib/libaaudio.so"
    install -m 0644 "$DEST/lib/libpengudroid_shim.so" "$DEST/lib/libOpenSLES.so"

    install -m 0444 "$PAYLOAD/apps/MaxNext.apk" "$DEST/apps/MaxNext.apk"
    rm -rf "$DEST/runtime/android17-arm64"
    cp -a "$MIN_RUNTIME" "$DEST/runtime/android17-arm64"

    test -f "$DEST/lib/libart.so"
    test -f "$DEST/apps/MaxNext.apk"
    test -f "$DEST/runtime/android17-arm64/system/framework/framework.jar"
    du -sh "$DEST/lib" "$DEST/runtime" "$DEST/apps"
fi

# --- Silica application (qmake inside the Platform SDK target) -----------
SYSROOT=""
for candidate in "$HOME"/AuroraPlatformSDK-*/targets/*-"$ARCH"; do
    if [ -f "$candidate/usr/lib/pkgconfig/fontconfig.pc" ]; then
        SYSROOT=$candidate
    fi
done
[ -n "$SYSROOT" ] || { echo "error: no Aurora $ARCH target found below ~/AuroraPlatformSDK-*" >&2; exit 1; }
SB2_TARGET=$(basename "$SYSROOT")
PSDK_ROOT=$(CDPATH= cd -- "$(dirname "$(dirname "$SYSROOT")")" && pwd)
SDK_CHROOT="$PSDK_ROOT/sdks/aurora_psdk/sdk-chroot"
[ -x "$SDK_CHROOT" ] || { echo "error: missing $SDK_CHROOT" >&2; exit 1; }

QT_BUILD="$TARGET/aurora-qt-host/qt"
if [ "$SKIP_QT" -eq 0 ] && [ "$PACK_ONLY" -eq 0 ]; then
    echo "=== Silica application (qmake in $SB2_TARGET) ==="
    mkdir -p "$QT_BUILD"
    REL_BUILD=$(realpath --relative-to="$HOME" "$QT_BUILD")
    REL_PRO=$(realpath --relative-to="$HOME" "$ROOT/qt-host/pengudroid-qthost.pro")
    QT_LOG="$TARGET/aurora-qt-host/qt-build.log"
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
install -m 0644 "$STAGE/usr/bin/$PACKAGE" "$RUNTIME_BIN/pengudroid"
rm -f "$STAGE/usr/bin/$PACKAGE"
install -m 0755 "$APP_BIN" "$STAGE/usr/bin/$PACKAGE"
install -m 0644 "$DESKTOP" "$STAGE/usr/share/applications/$PACKAGE.desktop"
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
rpmbuild -bb "$SPEC" --target aarch64-linux \
    --define "_topdir $WORK/rpm" \
    --define "_builddir $WORK/rpm/BUILD" \
    --define "qthost_release $RELEASE" >/dev/null
RPM="$WORK/rpm/RPMS/aarch64/$PACKAGE-0.1.0-$RELEASE.qt.aarch64.rpm"
[ -f "$RPM" ] || { echo "error: rpmbuild did not produce $RPM" >&2; exit 1; }

if [ "$SIGN" -eq 1 ]; then
    PSDK_CHROOT=$(echo "$HOME"/AuroraPlatformSDK-*/sdks/aurora_psdk/sdk-chroot | awk '{print $NF}')
    "$PSDK_CHROOT" rpmsign-external sign --force \
        --key="$HOME/.aurora-cli/keys/regular_key.pem" \
        --cert="$HOME/.aurora-cli/keys/regular_cert.pem" "$RPM"
fi
ls -lh "$RPM"
sha256sum "$RPM"
