#!/usr/bin/env bash
# Convert a standalone RPM produced by PenguDroid Packager to a Qt-host RPM.
# Usage: build-aurora-apk-qt-host.sh BASE_RPM NEW_RELEASE QT_HOST_BIN RUST_ARTIFACTS
# RUST_ARTIFACTS is the generic unified Aurora build (see build-aurora-packager.sh).
set -euo pipefail

if [[ $# != 4 ]]; then
    echo "usage: $0 BASE_RPM NEW_RELEASE QT_HOST_BIN RUST_ARTIFACTS" >&2
    exit 2
fi
ROOT=$(cd -- "$(dirname -- "$0")/.." && pwd)
BASE=$(realpath "$1")
RELEASE=$2
HOST_BIN=$(realpath "$3")
RUST=$(realpath "$4")
read -r PACKAGE VERSION ARCH < <(rpm -qp --qf '%{NAME} %{VERSION} %{ARCH}\n' "$BASE")
LICENSE=$(rpm -qp --qf '%{LICENSE}' "$BASE")
[[ $PACKAGE =~ ^[a-zA-Z][a-zA-Z0-9]*(\.[a-zA-Z][a-zA-Z0-9]*){2,}$ && ${#PACKAGE} -le 100 &&
   $VERSION =~ ^[0-9]+(\.[0-9]+){0,2}$ && $RELEASE =~ ^[1-9][0-9]*$ &&
   $LICENSE =~ ^[-a-zA-Z0-9.+:\(\)\ ]+$ ]] || {
    echo 'error: invalid Packager RPM identity or new release' >&2; exit 2;
}
case "$ARCH" in
    armv7hl) elf=ARM ;;
    aarch64) elf=AArch64 ;;
    *) echo "error: unsupported RPM architecture $ARCH" >&2; exit 2 ;;
esac
for bin in "$HOST_BIN" "$RUST/pengudroid-gui"; do
    machine=$(LC_ALL=C readelf -h "$bin" | awk '$1 == "Machine:" { print $2 }')
    [[ $machine == "$elf" ]] || { echo "error: wrong ABI for $bin ($machine)" >&2; exit 2; }
done

# The input is a locally built Packager RPM, not an arbitrary third-party RPM.
# Reject links, specials and paths outside this package before extracting.
rpm -qp --qf '[%{FILENAMES}\t%{FILEMODES:perms}\n]' "$BASE" | awk -F '\t' -v pkg="$PACKAGE" '
    $1 ~ /(^|\/)(\.|\.\.)(\/|$)/ || NF != 2 || $2 !~ /^[-d]/ { exit 1 }
    $1 == "/usr/bin/" pkg || $1 == "/usr/share/applications/" pkg ".desktop" { next }
    $1 == "/usr/share/" pkg || index($1, "/usr/share/" pkg "/") == 1 { next }
    index($1, "/usr/share/icons/hicolor/") == 1 { next }
    { exit 1 }
'
WORK=${PENGUDROID_QT_RPM_WORK:-$ROOT/target/aurora-apk-qt-host/$ARCH/$PACKAGE}
mkdir -p "$WORK"
WORK=$(realpath "$WORK")
TEMP=$(mktemp -d "$WORK/.build.XXXXXXXX")
trap 'rm -rf -- "$TEMP"' EXIT
STAGE="$TEMP/pengudroid-aurora"
mkdir -p "$STAGE" "$TEMP/rpm/SOURCES" "$TEMP/rpm/BUILD"
(cd "$STAGE" && rpm2cpio "$BASE" | cpio --quiet --no-absolute-filenames -idm)

DATA="$STAGE/usr/share/$PACKAGE"
DESKTOP="$STAGE/usr/share/applications/$PACKAGE.desktop"
shopt -s nullglob
APKS=("$DATA"/apps/*.apk)
if (( ${#APKS[@]} != 1 )) || [[ ! -s $DATA/lib/libart.so || ! -s $DESKTOP ]]; then
    echo 'error: expected one APK, a desktop entry and prepared ART libraries' >&2
    exit 2
fi
# Retain the package ID, icon, name and permissions. Aurora starts the Silica
# executable without an embedded command line; it discovers the single APK.
if [[ $(grep -c '^Exec=' "$DESKTOP") != 1 ]]; then
    echo 'error: expected exactly one desktop Exec entry' >&2; exit 2
fi
sed -i "s/^Exec=.*/Exec=$PACKAGE/" "$DESKTOP"
# Private copies are visible to Qt even when Sailjail hides the launcher paths.
install -m 0644 "$DESKTOP" "$DATA/qt-host.desktop"
install -m 0644 "$STAGE/usr/share/icons/hicolor/172x172/apps/$PACKAGE.png" "$DATA/qt-host.png"
install -m 0755 "$HOST_BIN" "$STAGE/usr/bin/$PACKAGE"
install -Dm0644 "$RUST/pengudroid-gui" "$DATA/runtime-bin/pengudroid"
for lib in libpengudroid_shim.so libpengudroid_hybris_pthread.so \
           libpengudroid_hybris_pthread_bionic.so libpengudroid_vkshim.so; do
    install -m 0644 "$RUST/$lib" "$DATA/lib/$lib"
done
# EGL and these host audio entry points must match the new broker and shim.
rm -f -- "$DATA/lib/libpengudroid_gleshim.so"
install -m 0644 "$RUST/libpengudroid_gleshim.so" "$DATA/lib/libEGL.so"
install -m 0644 "$RUST/libpengudroid_shim.so" "$DATA/lib/libaaudio.so"
install -m 0644 "$RUST/libpengudroid_shim.so" "$DATA/lib/libOpenSLES.so"

tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
    -C "$TEMP" -czf "$TEMP/rpm/SOURCES/pengudroid-aurora.tar.gz" pengudroid-aurora
rpmbuild -bb "$ROOT/rpm/aurora/qthost.spec" --target "$ARCH-linux" \
    --define "_topdir $TEMP/rpm" --define "_builddir $TEMP/rpm/BUILD" \
    --define "qthost_package $PACKAGE" --define "qthost_version $VERSION" \
    --define "qthost_release $RELEASE" --define 'qthost_release_suffix .qt' \
    --define "qthost_license $LICENSE"
NAME="$PACKAGE-$VERSION-$RELEASE.qt.$ARCH.rpm"
RPM="$TEMP/rpm/RPMS/$ARCH/$NAME"
SDK=${PENGUDROID_AURORA_SDK:-$HOME/AuroraPlatformSDK-5.2.0.180}
CHROOT="$SDK/sdks/aurora_psdk/sdk-chroot"
"$CHROOT" rpmsign-external sign --force \
    --key="$HOME/.aurora-cli/keys/regular_key.pem" \
    --cert="$HOME/.aurora-cli/keys/regular_cert.pem" "$RPM"
"$CHROOT" rpm-validator -p regular "$RPM"
mv -- "$RPM" "$WORK/$NAME"
sha256sum "$WORK/$NAME"
