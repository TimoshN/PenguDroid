#!/usr/bin/env bash
# Convert a standalone RPM produced by PenguDroid Packager to a Qt-host RPM.
# Usage: build-aurora-apk-qt-host.sh [--original-libs] BASE_RPM NEW_RELEASE QT_HOST_BIN RUST_ARTIFACTS
# --original-libs uses a Qt RPM's intact APK, without shipping prepared app DSOs.
# PENGUDROID_QT_GUEST_PROVIDERS=1 adds glibc 2.38 read-only platform tables
# and requires the target cross GCC. Only valid with --original-libs.
# RUST_ARTIFACTS is the generic unified Aurora build (see build-aurora-packager.sh).
# --aot-only BASE_RPM NEW_RELEASE recompiles just the APK of an existing Qt RPM.
set -euo pipefail

AOT_ONLY=0
ORIGINAL_LIBS=0
case ${1:-} in
    --aot-only) AOT_ONLY=1; shift ;;
    --original-libs) ORIGINAL_LIBS=1; shift ;;
esac
if [[ ${PENGUDROID_QT_GUEST_PROVIDERS:-0} == 1 ]] && (( ! ORIGINAL_LIBS )); then
    echo 'error: PENGUDROID_QT_GUEST_PROVIDERS requires --original-libs' >&2
    exit 2
fi
if (( (AOT_ONLY && $# != 2) || (!AOT_ONLY && $# != 4) )); then
    echo "usage: $0 [--original-libs] BASE_RPM NEW_RELEASE QT_HOST_BIN RUST_ARTIFACTS" >&2
    echo "       $0 --aot-only BASE_RPM NEW_RELEASE" >&2
    exit 2
fi
ROOT=$(cd -- "$(dirname -- "$0")/.." && pwd)
BASE=$(realpath "$1")
RELEASE=$2
read -r PACKAGE VERSION ARCH < <(rpm -qp --qf '%{NAME} %{VERSION} %{ARCH}\n' "$BASE")
LICENSE=$(rpm -qp --qf '%{LICENSE}' "$BASE")
[[ $PACKAGE =~ ^[a-zA-Z][a-zA-Z0-9_]*(\.[a-zA-Z][a-zA-Z0-9_]*){2,}$ && ${#PACKAGE} -le 100 &&
   $VERSION =~ ^[0-9]+(\.[0-9]+){0,2}$ && $RELEASE =~ ^[1-9][0-9]*$ &&
   $LICENSE =~ ^[-a-zA-Z0-9.+:\(\)\ ]+$ ]] || {
    echo 'error: invalid Packager RPM identity or new release' >&2; exit 2;
}
case "$ARCH" in
    armv7hl) elf=ARM; isa=arm ;;
    aarch64) elf=AArch64; isa=arm64 ;;
    *) echo "error: unsupported RPM architecture $ARCH" >&2; exit 2 ;;
esac
check_abi() {
    local machine
    machine=$(LC_ALL=C readelf -h "$1" | awk '$1 == "Machine:" { print $2 }')
    [[ $machine == "$elf" ]] || { echo "error: wrong ABI for $1 ($machine)" >&2; exit 2; }
}
if (( ! AOT_ONLY )); then
    HOST_BIN=$(realpath "$3")
    RUST=$(realpath "$4")
    check_abi "$HOST_BIN"
    check_abi "$RUST/pengudroid-gui"
fi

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
if [[ -d ${APKS[0]%.apk}.splits ]]; then
    echo 'error: this conversion/AOT helper requires a single APK without splits' >&2
    exit 2
fi
if (( AOT_ONLY )); then
    # Keep Qt's existing launch flags and compile against this RPM's boot class
    # path. The launcher discovers apps/oat/<isa>/<APK stem> and enables JIT.
    check_abi "$STAGE/usr/bin/$PACKAGE"
    check_abi "$DATA/runtime-bin/pengudroid"
    apk=${APKS[0]}
    stem=$(basename -- "$apk" .apk)
    [[ -n $stem && $stem != . && $stem != .. ]] || exit 2
    oat="$DATA/apps/oat/$isa/$stem"
    PENGUDROID_AOT_RUNTIME="$DATA/runtime/android17-$isa" \
        "$ROOT/tools/aot-compile-apk.sh" --arch "$isa" "$apk" "$TEMP/compiled"
    rm -rf -- "$oat"
    mkdir -p "$oat"
    install -m 0444 "$TEMP/compiled/"*.{odex,vdex} "$oat/"
    if [[ -f $DATA/pengudroid-app.json ]]; then
        python3 - "$DATA/pengudroid-app.json" "$oat" <<'PY'
import json
from pathlib import Path
import sys

metadata, oat = map(Path, sys.argv[1:])
info = json.loads(metadata.read_text())
info['aotPairs'] = sum(path.with_suffix('.vdex').is_file() for path in oat.glob('*.odex'))
metadata.write_text(json.dumps(info, ensure_ascii=False, separators=(',', ':')))
PY
    fi
else
    # Retain the package ID, icon, name and permissions. Aurora starts the Silica
    # executable without an embedded command line; it discovers the single APK.
    if [[ $(grep -c '^Exec=' "$DESKTOP") != 1 ]]; then
        echo 'error: expected exactly one desktop Exec entry' >&2; exit 2
    fi
    if (( ORIGINAL_LIBS )); then
        check_abi "$RUST/libpengudroid_shim.so"
        readelf -W --dyn-syms "$RUST/libpengudroid_shim.so" | grep -w '__pengudroid_original_libs_v1' >/dev/null
        # Keep the existing Qt host's permission/feature switches. Remove
        # only disposable, already-adapted copies in this private RPM stage.
        python3 - "$DATA" "$DESKTOP" "$PACKAGE" "$VERSION-$RELEASE.qt" <<'PY'
import json, re, sys
from pathlib import Path

data, desktop = map(Path, sys.argv[1:3])
meta = data / 'pengudroid-app.json'
info = json.loads(meta.read_text())
package = info['apkPackage']
if not re.fullmatch(r'[A-Za-z0-9_]+(?:\.[A-Za-z0-9_]+)+', package):
    raise SystemExit('invalid Android package in Qt metadata')
private = data / 'lib' / package
if private.is_dir():
    for entry in private.iterdir():
        if entry.is_file() and entry.suffix == '.so':
            entry.unlink()
    private.rmdir()
info['rpmVersion'] = sys.argv[4]
meta.write_text(json.dumps(info, ensure_ascii=False))
lines = desktop.read_text().splitlines()
for i, line in enumerate(lines):
    if line.startswith('Exec='):
        if line[5:].split()[0] not in (sys.argv[3], '/usr/bin/' + sys.argv[3]):
            raise SystemExit('expected a Qt host desktop entry')
        lines[i] += ' --original-libs'
desktop.write_text('\n'.join(lines) + '\n')
PY
    else
        sed -i "s/^Exec=.*/Exec=$PACKAGE/" "$DESKTOP"
    fi
    # Private copies are visible to Qt even when Sailjail hides the launcher paths.
    install -m 0644 "$DESKTOP" "$DATA/qt-host.desktop"
    install -m 0644 "$STAGE/usr/share/icons/hicolor/172x172/apps/$PACKAGE.png" "$DATA/qt-host.png"
    install -m 0755 "$HOST_BIN" "$STAGE/usr/bin/$PACKAGE"
    if (( ORIGINAL_LIBS )); then
        rm -f -- "$DATA/runtime-bin/pengudroid"
        if [[ -d $DATA/runtime-bin ]]; then
            rmdir --ignore-fail-on-non-empty "$DATA/runtime-bin"
        fi
        install -Dm0755 "$RUST/pengudroid-gui" "$STAGE/usr/libexec/$PACKAGE/pengudroid"
    else
        install -Dm0644 "$RUST/pengudroid-gui" "$DATA/runtime-bin/pengudroid"
    fi
    for lib in libpengudroid_hybris_pthread.so \
               libpengudroid_hybris_pthread_bionic.so libpengudroid_vkshim.so; do
        install -m 0644 "$RUST/$lib" "$DATA/lib/$lib"
    done
    provider="$DATA/lib/libpengudroid_shim.so"
    if (( ORIGINAL_LIBS )); then
        # The guest libc provider is also the preload shim. Keep its SONAME,
        # but keep libc.so out of the host library search directory.
        rm -f -- "$provider"
        mkdir -p "$DATA/lib/pengudroid-bionic"
        provider="$DATA/lib/pengudroid-bionic/libc.so"
    elif [[ -f $DATA/lib/pengudroid-bionic/libc.so ]]; then
        provider="$DATA/lib/pengudroid-bionic/libc.so"
    fi
    install -m 0644 "$RUST/libpengudroid_shim.so" "$provider"
    # EGL and these host audio entry points must match the new broker and shim.
    rm -f -- "$DATA/lib/libpengudroid_gleshim.so"
    install -m 0644 "$RUST/libpengudroid_gleshim.so" "$DATA/lib/libEGL.so"
    if (( ORIGINAL_LIBS )); then
        # APM rejects hard links. ensure_compat_dir already resolves both
        # aliases to the single, signed preload provider on every ART launch.
        rm -f -- "$DATA/lib/libaaudio.so" "$DATA/lib/libOpenSLES.so"
        if [[ ${PENGUDROID_QT_GUEST_PROVIDERS:-0} == 1 ]]; then
            python3 "$ROOT/tools/aurora_guest_providers.py" "$DATA/lib" "$ARCH"
        fi
    else
        install -m 0644 "$RUST/libpengudroid_shim.so" "$DATA/lib/libaaudio.so"
        install -m 0644 "$RUST/libpengudroid_shim.so" "$DATA/lib/libOpenSLES.so"
    fi
fi

tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
    -C "$TEMP" -czf "$TEMP/rpm/SOURCES/pengudroid-aurora.tar.gz" pengudroid-aurora
rpmbuild -bb "$ROOT/rpm/aurora/qthost.spec" --target "$ARCH-linux" \
    --define "_topdir $TEMP/rpm" --define "_builddir $TEMP/rpm/BUILD" \
    --define "qthost_package $PACKAGE" --define "qthost_version $VERSION" \
    --define "qthost_release $RELEASE" --define 'qthost_release_suffix .qt' \
    --define "qthost_license $LICENSE" --define "qthost_libexec $ORIGINAL_LIBS"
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
