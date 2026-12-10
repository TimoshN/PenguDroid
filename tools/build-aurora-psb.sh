#!/bin/sh
# Build self-contained PSB Mobile packages for Aurora OS against the minimized
# data-only Android 17 runtime (AArch64 and ARMv7hl).
#
# Each package carries:
#   - the user-supplied APK (byte-identical to the input file),
#   - de-bionic'd executable copies of the APK's own native libraries,
#   - the prepared Android library set (de-bionic'd GSI libraries plus the
#     freshly built PenguDroid shims), because a data-only runtime has no
#     executable .so files of its own,
#   - the minimized read-only runtime tree, which the launcher uses in place
#     (no first-launch extraction into Documents).
#
# Usage:
#   tools/build-aurora-psb.sh [--arch aarch64|armv7hl|all] [--apk FILE]
#                             [--release N] [--skip-build] [--pack-only] [--no-sign]
#
# Defaults: --arch all, --apk target/aurora/psbmobile-nodgis.apk when present
# (the documented working no-DGis diagnostic copy) else ~/psbmobile.apk,
# --release 2.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

PKG=io.github.denizomer10.PsbMobile
APK_NAME=psbmobile.apk
ANDROID_PKG=logo.com.mbanking
TOOLCHAIN=${PENGUDROID_RUST_TOOLCHAIN:-1.93}
SPEC="$ROOT/rpm/aurora/psbmobile.spec"
RELEASE=2
ARCHES=all
SKIP_BUILD=0
PACK_ONLY=0
SIGN=1
APK=""

while [ $# -gt 0 ]; do
    case "$1" in
        --arch) shift; ARCHES=${1:?--arch needs aarch64, armv7hl or all} ;;
        --apk) shift; APK=${1:?--apk needs a file} ;;
        --release) shift; RELEASE=${1:?--release needs a number} ;;
        --skip-build) SKIP_BUILD=1 ;;
        --pack-only) PACK_ONLY=1 ;;
        --no-sign) SIGN=0 ;;
        *) echo "error: unknown option $1" >&2; exit 2 ;;
    esac
    shift
done

case "$ARCHES" in
    all) ARCH_LIST="aarch64 armv7hl" ;;
    aarch64|armv7hl) ARCH_LIST=$ARCHES ;;
    *) echo "error: unsupported arch set: $ARCHES" >&2; exit 2 ;;
esac

if [ -z "$APK" ]; then
    if [ -f "$ROOT/target/aurora/psbmobile-nodgis.apk" ]; then
        APK="$ROOT/target/aurora/psbmobile-nodgis.apk"
    elif [ -f "$HOME/psbmobile.apk" ]; then
        APK="$HOME/psbmobile.apk"
    else
        echo "error: no PSB APK found; pass --apk" >&2
        exit 1
    fi
fi
[ -f "$APK" ] || { echo "error: missing APK: $APK" >&2; exit 1; }

# The de-bionic transform is architecture-independent, so the host build is
# used to prepare both AArch64 and ARM32 libraries.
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

# Android/Bionic sonames the shim provides itself; the guest copies must never
# shadow them in the prepared library directory.
SHIM_SONAMES="libc.so libm.so libdl.so liblog.so libdl_android.so"

# Extract only the native libraries for one ABI and de-bionic them.
stage_app_libraries() {
    abi=$1
    dest=$2
    python3 - "$APK" "$abi" "$dest" <<'PY'
import os, sys, zipfile
apk, abi, dest = sys.argv[1:4]
os.makedirs(dest, exist_ok=True)
prefix = f"lib/{abi}/"
written = []
with zipfile.ZipFile(apk) as zf:
    for name in zf.namelist():
        if not name.startswith(prefix) or not name.endswith(".so"):
            continue
        data = zf.read(name)
        with open(os.path.join(dest, os.path.basename(name)), "wb") as out:
            out.write(data)
        written.append(os.path.basename(name))
print(f"apk libraries for {abi}: {len(written)}")
PY
    for file in "$dest"/*.so; do
        [ -f "$file" ] || continue
        "$HOST_BIN" de-bionic "$file" "$file.debionic" >/dev/null
        mv "$file.debionic" "$file"
    done
}

# Rebuild the prepared system library set the data-only runtime needs.
# Lib directories follow pengudroid-cli's Layout: system/<libdir>,
# the ART APEX, then every other APEX sorted by name. The first copy of a name
# wins, exactly like the runtime's own prepare_art_libs().
stage_system_libraries() {
    full=$1
    libdir=$2
    dest=$3
    dirs="$full/system/$libdir $full/system/apex/com.android.art/$libdir"
    for extra in "$full"/system/apex/*/"$libdir"; do
        [ -d "$extra" ] && dirs="$dirs $extra"
    done
    for dir in $dirs; do
        for src in "$dir"/*; do
            [ -f "$src" ] || continue
            name=${src##*/}
            case "$name" in
                *.so) ;;
                *) continue ;;
            esac
            skip=0
            for soname in $SHIM_SONAMES; do
                [ "$name" = "$soname" ] && skip=1
            done
            [ "$skip" -eq 1 ] && continue
            [ -e "$dest/$name" ] && continue
            "$HOST_BIN" de-bionic "$src" "$dest/$name" >/dev/null
        done
    done
    echo "prepared system libraries in $dest: $(find "$dest" -maxdepth 1 -type f | wc -l)"
}

for ARCH in $ARCH_LIST; do
    case "$ARCH" in
        aarch64)
            TRIPLE=aarch64-unknown-linux-gnu
            RPM_TARGET=aarch64-linux
            RPM_ARCH=aarch64
            RUNTIME_NAME=android17-arm64
            RUNTIME_PREP=arm64
            MIN_RUNTIME="$ROOT/target/aurora/android17-arm64-minimal/android17-arm64"
            GSI_ROOT="$ROOT/target/aurora/android17-arm64-full/android17-arm64"
            GSI_LIBDIR=lib64
            ABI=arm64-v8a
            STAGE_DIR="$ROOT/target/aurora/package/pengudroid-aurora"
            WORK="$ROOT/target/aurora/psb-rpm"
            ;;
        armv7hl)
            TRIPLE=armv7-unknown-linux-gnueabihf
            RPM_TARGET=armv7hl-linux
            RPM_ARCH=armv7hl
            RUNTIME_NAME=android17-arm
            RUNTIME_PREP=arm
            MIN_RUNTIME="$ROOT/target/aurora/android17-armv7-minimal/android17-armv7"
            # The pinned GSI is multilib; its 32-bit view lives in the same
            # extracted tree and is what an ARMv7 runtime uses.
            GSI_ROOT="$ROOT/target/aurora/android17-arm64-full/android17-arm64"
            GSI_LIBDIR=lib
            ABI=armeabi-v7a
            STAGE_DIR="$ROOT/target/aurora/armv7hl/package/pengudroid-aurora"
            WORK="$ROOT/target/aurora/armv7hl/psb-rpm"
            ;;
    esac

    echo "=== $ARCH: minimised Android runtime ==="
    if [ "$PACK_ONLY" -eq 0 ]; then
        tools/prepare-aurora-minimal-runtime.sh "$RUNTIME_PREP"

        echo "=== $ARCH: build PenguDroid ($TRIPLE) ==="
        if [ "$SKIP_BUILD" -eq 1 ]; then
            PENGUDROID_AURORA_PACKAGE="$PKG" tools/build-aurora-rpm.sh \
                --arch "$ARCH" --no-rpm --skip-build
        else
            PENGUDROID_AURORA_PACKAGE="$PKG" tools/build-aurora-rpm.sh \
                --arch "$ARCH" --no-rpm
        fi
    fi

    STAGE="$STAGE_DIR"
    PAYLOAD="$STAGE/usr/share/$PKG"
    ARTIFACTS="$ROOT/target/$TRIPLE/release"
    LIB="$PAYLOAD/lib"

    echo "=== $ARCH: assemble application payload ==="
    if [ "$PACK_ONLY" -eq 0 ]; then
        mkdir -p "$PAYLOAD/apps" "$PAYLOAD/runtime" "$LIB"
        install -m0444 "$APK" "$PAYLOAD/apps/$APK_NAME"
        rm -rf "$PAYLOAD/runtime/$RUNTIME_NAME"
        cp -a "$MIN_RUNTIME" "$PAYLOAD/runtime/$RUNTIME_NAME"

        # Package-owned executable libraries. Documents/the runtime tree are not
        # executable under Sailjail, so both the app's own libraries and the
        # prepared Android set live here and are selected by
        # PENGUDROID_ART_LIBS / PENGUDROID_NATIVE_LIB_DIR.
        rm -rf "$LIB/$ANDROID_PKG"
        mkdir -p "$LIB/$ANDROID_PKG"
        stage_app_libraries "$ABI" "$LIB/$ANDROID_PKG"
        stage_system_libraries "$GSI_ROOT" "$GSI_LIBDIR" "$LIB"

        for library in libpengudroid_shim.so libpengudroid_gleshim.so \
                       libpengudroid_hybris_pthread.so libpengudroid_hybris_pthread_bionic.so libpengudroid_vkshim.so; do
            install -m0644 "$ARTIFACTS/$library" "$LIB/$library"
        done
        # Host graphics and audio stand-ins, matching prepare_art_libs().
        install -m0644 "$LIB/libpengudroid_gleshim.so" "$LIB/libEGL.so"
        install -m0644 "$LIB/libpengudroid_shim.so" "$LIB/libaaudio.so"
        install -m0644 "$LIB/libpengudroid_shim.so" "$LIB/libOpenSLES.so"
    fi

    echo "=== $ARCH: verify payload ==="
    test -f "$LIB/libart.so"
    test -f "$LIB/$ANDROID_PKG/libsupport.so"
    test -f "$PAYLOAD/apps/$APK_NAME"
    test -f "$PAYLOAD/runtime/$RUNTIME_NAME/system/framework/framework.jar"
    test ! -e "$PAYLOAD/runtime/$RUNTIME_NAME/system/framework/services.jar"
    test ! -e "$PAYLOAD/runtime/$RUNTIME_NAME/system/framework/arm64/boot.art"
    test ! -e "$PAYLOAD/runtime/$RUNTIME_NAME/system/framework/arm/boot.art"
    sha256sum "$APK" "$PAYLOAD/apps/$APK_NAME"
    du -sh "$LIB" "$PAYLOAD/runtime" "$PAYLOAD/apps"

    echo "=== $ARCH: pack RPM ==="
    rm -rf "$WORK/rpm/RPMS"
    mkdir -p "$WORK/rpm/SOURCES" "$WORK/rpm/BUILD"
    tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
        -C "$(dirname "$STAGE")" -czf "$WORK/rpm/SOURCES/pengudroid-aurora.tar.gz" \
        pengudroid-aurora
    rpmbuild -bb "$SPEC" --target "$RPM_TARGET" \
        --define "_topdir $WORK/rpm" \
        --define "_builddir $WORK/rpm/BUILD" \
        --define "psb_release $RELEASE" >/dev/null
    RPM="$WORK/rpm/RPMS/$RPM_ARCH/$PKG-0.2.1-$RELEASE.aurora.$RPM_ARCH.rpm"
    [ -f "$RPM" ] || { echo "error: rpmbuild did not produce $RPM" >&2; exit 1; }

    if [ "$SIGN" -eq 1 ]; then
        PSDK_CHROOT=$(echo "$HOME"/AuroraPlatformSDK-*/sdks/aurora_psdk/sdk-chroot | awk '{print $NF}')
        "$PSDK_CHROOT" rpmsign-external sign --force \
            --key="$HOME/.aurora-cli/keys/regular_key.pem" \
            --cert="$HOME/.aurora-cli/keys/regular_cert.pem" "$RPM"
    fi
    ls -lh "$RPM"
    sha256sum "$RPM"
done
