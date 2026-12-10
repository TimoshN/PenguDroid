#!/bin/sh
# Build the PenguDroid Aurora package with the Qt/Silica presentation host
# (the aurora-qt branch): the multi-call PenguDroid binary plus a Silica
# application that owns the visible window and displays guest frames as
# EGL-image textures through the daemon's Qt-host link.
#
# Usage:
#   tools/build-aurora-qt-host.sh [--arch aarch64] [--release N]
#                                 [--skip-build] [--skip-qt] [--pack-only]
#                                 [--no-sign]
#
# The Rust cross-build and base staging reuse tools/build-aurora-rpm.sh
# (--no-rpm); this script adds the Silica binary as
# /usr/bin/<package>.qthost, swaps the desktop entry for the Qt-host one and
# packs the RPM from rpm/aurora/qthost.spec.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
cd "$ROOT"

PACKAGE=io.github.denizomer10.MaxNext
TOOLCHAIN=${PENGUDROID_RUST_TOOLCHAIN:-1.93}
SPEC="$ROOT/rpm/aurora/qthost.spec"
DESKTOP="$ROOT/rpm/aurora/qthost.desktop"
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

echo "=== stage the Qt host binary and desktop entry ==="
install -m 0755 "$APP_BIN" "$STAGE/usr/bin/$PACKAGE.qthost"
install -m 0644 "$DESKTOP" "$STAGE/usr/share/applications/$PACKAGE.desktop"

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
RPM="$WORK/rpm/RPMS/aarch64/$PACKAGE-0.2.1-$RELEASE.qt.aarch64.rpm"
[ -f "$RPM" ] || { echo "error: rpmbuild did not produce $RPM" >&2; exit 1; }

if [ "$SIGN" -eq 1 ]; then
    PSDK_CHROOT=$(echo "$HOME"/AuroraPlatformSDK-*/sdks/aurora_psdk/sdk-chroot | awk '{print $NF}')
    "$PSDK_CHROOT" rpmsign-external sign --force \
        --key="$HOME/.aurora-cli/keys/regular_key.pem" \
        --cert="$HOME/.aurora-cli/keys/regular_cert.pem" "$RPM"
fi
ls -lh "$RPM"
sha256sum "$RPM"
