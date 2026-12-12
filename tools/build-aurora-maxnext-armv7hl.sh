#!/bin/sh
# Development MaxNext package for the ARMv7hl Aurora phones: a 32-bit userland
# on a 64-bit kernel, such as the MT6762 test device. The APK must carry
# `armeabi-v7a` libraries (the arm64 APK has none); the default is
# ~/max_app_armv7.apk.
#
# The package carries the same payload as the AArch64 development build: the
# observed MAX/ART library closure (de-bionic'd from the 32-bit view of the
# pinned multilib GSI), the Conscrypt BoringSSL pair built against the host
# glibc, the freshly built shims, the minimized `android17-armv7` runtime and
# the APK, ahead-of-time compiled for arm by tools/aot-compile-apk.sh (the
# GSI's dex2oat32 under qemu-arm, about two minutes single-threaded);
# PENGUDROID_AOT=0 skips that, PENGUDROID_AOT_ODEX=DIR installs an existing
# output instead.
#
# Usage: tools/build-aurora-maxnext-armv7hl.sh [--release N] [--apk FILE]
#                                             [--skip-build] [--stage-only] [--no-sign]
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

PKG=io.github.denizomer10.MaxNext
APK=${PENGUDROID_MAXNEXT_ARMV7_APK:-$HOME/max_app_armv7.apk}
SPEC="$ROOT/rpm/aurora/pengudroid.spec"
WORK="$ROOT/target/aurora/armv7hl/maxnext-armv7hl-rpm"
RELEASE=""
SKIP_BUILD=0
STAGE_ONLY=0
SIGN=1

while [ $# -gt 0 ]; do
    case "$1" in
        --release) shift; RELEASE=${1:?--release needs a number} ;;
        --apk) shift; APK=${1:?--apk needs a file} ;;
        --skip-build) SKIP_BUILD=1 ;;
        --stage-only) STAGE_ONLY=1 ;;
        --no-sign) SIGN=0 ;;
        *) echo "error: unknown option $1" >&2; exit 2 ;;
    esac
    shift
done
[ -f "$APK" ] || { echo "error: missing APK: $APK" >&2; exit 1; }

# The de-bionic transform is architecture-independent; the host build is used.
HOST_BIN=${PENGUDROID_HOST_BIN:-}
if [ -z "$HOST_BIN" ]; then
    for candidate in "$ROOT/target/release/pengudroid" "$ROOT/target/debug/pengudroid"; do
        [ -x "$candidate" ] && HOST_BIN=$candidate && break
    done
fi
[ -n "$HOST_BIN" ] && [ -x "$HOST_BIN" ] || {
    echo "error: need a host pengudroid binary (cargo build, or set PENGUDROID_HOST_BIN)" >&2
    exit 1
}

# 1. Cross-compile everything for armv7hl; this also stages the launcher,
#    desktop file and icons under target/aurora/armv7hl/package.
if [ "$SKIP_BUILD" -eq 0 ]; then
    tools/build-aurora-rpm.sh --arch armv7hl --no-rpm
fi

STAGE="$ROOT/target/aurora/armv7hl/package/pengudroid-aurora"
PAYLOAD="$STAGE/usr/share/$PKG"
LIB="$PAYLOAD/lib"
ARTIFACTS="$ROOT/target/armv7-unknown-linux-gnueabihf/release"
GSI="$ROOT/target/aurora/android17-arm64-full/android17-arm64/system"
RUNTIME="$ROOT/target/aurora/android17-armv7-minimal/android17-armv7"
HOST_BORINGSSL="$ROOT/target/aurora/boringssl-host-android17-build-armv7hl"

for file in pengudroid-gui libpengudroid_shim.so libpengudroid_gleshim.so \
            libpengudroid_hybris_pthread.so libpengudroid_hybris_pthread_bionic.so \
            libpengudroid_vkshim.so; do
    [ -f "$ARTIFACTS/$file" ] || { echo "error: missing $ARTIFACTS/$file" >&2; exit 1; }
done

# 2. Minimized read-only runtime (data-only: no executable .so of its own).
echo "=== armv7hl: minimized Android runtime ==="
tools/prepare-aurora-minimal-runtime.sh arm

# 3. Payload.
echo "=== armv7hl: assemble application payload ==="
rm -rf "$LIB" "$PAYLOAD/apps" "$PAYLOAD/runtime"
mkdir -p "$LIB/ru.oneme.app" "$PAYLOAD/apps" "$PAYLOAD/runtime"
# The launcher (runtime::RUNTIME_DIR) looks for `android17-arm` next to the
# package and only then falls back to the legacy tree under Documents, which
# is on a noexec mount: a public library preloaded from there aborts ART.
cp -a "$RUNTIME" "$PAYLOAD/runtime/android17-arm"
install -m0444 "$APK" "$PAYLOAD/apps/MaxNext.apk"

# The launcher links the odex/vdex beside the DEX files it unpacks and omits
# -Xint; the directory name carries the ISA (oat/arm on these phones).
OAT="$PAYLOAD/apps/oat/arm/MaxNext"
rm -rf "$PAYLOAD/apps/oat"
if [ "${PENGUDROID_AOT:-1}" != 0 ]; then
    if [ -n "${PENGUDROID_AOT_ODEX:-}" ]; then
        mkdir -p "$(dirname "$OAT")"
        cp -a "$PENGUDROID_AOT_ODEX" "$OAT"
    else
        tools/aot-compile-apk.sh --arch arm "$APK" "$OAT"
    fi
    chmod 0444 "$OAT"/*.odex "$OAT"/*.vdex
fi

# The APK's own native libraries, de-bionic'd; the optional WebView engine
# stays out like on AArch64.
python3 - "$APK" "$LIB/ru.oneme.app" <<'PY'
import os, sys, zipfile
apk, dest = sys.argv[1:3]
os.makedirs(dest, exist_ok=True)
with zipfile.ZipFile(apk) as zf:
    written = 0
    for name in zf.namelist():
        base = name.rsplit("/", 1)[-1]
        if not name.startswith("lib/armeabi-v7a/") or not name.endswith(".so"):
            continue
        if base == "libwebviewchromium.so":
            continue
        with open(os.path.join(dest, base), "wb") as out:
            out.write(zf.read(name))
        written += 1
print(f"apk libraries for armeabi-v7a: {written}")
PY
for file in "$LIB"/ru.oneme.app/*.so; do
    [ -f "$file" ] || continue
    "$HOST_BIN" de-bionic "$file" "$file.debionic" >/dev/null
    mv "$file.debionic" "$file"
done

# The observed MAX/ART closure of the AArch64 build, from the 32-bit view of
# the same GSI: system/lib first, the ART APEX, then the other APEXes.
missing=""
while IFS= read -r name; do
    case "$name" in
        ""|libpengudroid_*|libEGL.so|libcrypto.so|libssl.so) continue ;;
        # Android's own libaaudio needs AudioFlinger; the shim serves AAudio
        # and OpenSL ES from the host sink (see prepare_art_libs()). The
        # internal pieces stay: libandroid.so links them.
        libaaudio.so|libOpenSLES.so) continue ;;
        libclang_rt.ubsan_standalone-aarch64-android.so)
            name=libclang_rt.ubsan_standalone-arm-android.so ;;
    esac
    [ -e "$LIB/$name" ] && continue
    src=""
    for dir in "$GSI/lib" "$GSI/apex/com.android.art/lib" "$GSI"/apex/*/lib; do
        [ -f "$dir/$name" ] && { src="$dir/$name"; break; }
    done
    [ -n "$src" ] || { missing="$missing $name"; continue; }
    "$HOST_BIN" de-bionic "$src" "$LIB/$name" >/dev/null
done < "$ROOT/rpm/aurora/maxnext-arm64-minimal-libs.files"
# Public libraries (system/etc/public.libraries.txt) that ART preloads at VM
# start and aborts on when one is missing. The arm64 APK ships the WebView
# platform glue itself; the armeabi-v7a APK does not, so the GSI copy is
# staged for it.
for name in libwebviewchromium_plat_support.so; do
    [ -e "$LIB/$name" ] && continue
    if [ -f "$GSI/lib/$name" ]; then
        "$HOST_BIN" de-bionic "$GSI/lib/$name" "$LIB/$name" >/dev/null
    else
        missing="$missing $name"
    fi
done
[ -z "$missing" ] || echo "warning: not in the 32-bit GSI:$missing" >&2

# Conscrypt's BoringSSL pair against the host glibc (see
# tools/build-aurora-host-boringssl.sh).
if [ ! -f "$HOST_BORINGSSL/libcrypto.so" ] || [ ! -f "$HOST_BORINGSSL/libssl.so" ]; then
    tools/build-aurora-host-boringssl.sh --arch armv7hl
fi
for library in libcrypto.so libssl.so; do
    install -m0644 "$HOST_BORINGSSL/$library" "$LIB/$library"
done

for library in libpengudroid_shim.so libpengudroid_gleshim.so \
               libpengudroid_hybris_pthread.so libpengudroid_hybris_pthread_bionic.so \
               libpengudroid_vkshim.so; do
    install -m0644 "$ARTIFACTS/$library" "$LIB/$library"
done
install -m0644 "$LIB/libpengudroid_gleshim.so" "$LIB/libEGL.so"
# libaaudio.so is a public library preloaded at VM start; it must load without
# Android's audio HAL services.
install -m0644 "$LIB/libpengudroid_shim.so" "$LIB/libaaudio.so"
install -m0644 "$LIB/libpengudroid_shim.so" "$LIB/libOpenSLES.so"

# 4. Verify.
test -f "$LIB/libart.so"
test -f "$LIB/libhwui.so"
test -f "$LIB/ru.oneme.app/libmax.so"
test -f "$PAYLOAD/apps/MaxNext.apk"
test -f "$PAYLOAD/runtime/android17-arm/system/framework/framework.jar"
test ! -e "$PAYLOAD/runtime/android17-arm/system/framework/arm/boot.art"
if [ "${PENGUDROID_AOT:-1}" != 0 ]; then
    dex_count=$(python3 - "$APK" <<'PY'
import re, sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as archive:
    print(sum(1 for name in archive.namelist() if re.fullmatch(r"classes\d*\.dex", name)))
PY
)
    test "$(find "$OAT" -name "*.odex" | wc -l)" -eq "$dex_count" || {
        echo "error: $OAT does not hold $dex_count odex files" >&2; exit 1; }
fi
for object in "$STAGE/usr/bin/$PKG" "$LIB/libart.so" "$LIB/libpengudroid_shim.so" \
              "$LIB/libcrypto.so" "$LIB/ru.oneme.app/libmax.so"; do
    file "$object" | grep -q "ELF 32-bit" || {
        echo "error: not a 32-bit ARM object: $object" >&2; exit 1; }
done
echo "prepared libraries: $(find "$LIB" -maxdepth 1 -type f | wc -l)"
sha256sum "$PAYLOAD/apps/MaxNext.apk"
du -sh "$LIB" "$PAYLOAD/runtime" "$PAYLOAD/apps"
[ "${PENGUDROID_AOT:-1}" = 0 ] || ls -la "$OAT"

# The Qt host reuses the same payload without packing the legacy launcher.
[ "$STAGE_ONLY" -eq 0 ] || exit 0

# 5. Pack and sign. APM requires a strictly newer Release.
echo "=== armv7hl: pack RPM ==="
[ -n "$RELEASE" ] || RELEASE=$(awk '/^Release:/ {print $2}' "$SPEC" | sed 's/.aurora$//')
mkdir -p "$WORK/rpm/SOURCES" "$WORK/rpm/BUILD"
rm -rf "$WORK/rpm/RPMS"
sed -e "s/^Release:        .*/Release:        ${RELEASE}.aurora/" \
    -e "s|^\* .* - 0\\.2\\.1-.*|* $(date '+%a %b %d %Y') PenguDroid contributors - 0.2.1-${RELEASE}.aurora|" \
    "$SPEC" > "$WORK/app.spec"
tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
    -C "$(dirname "$STAGE")" -czf "$WORK/rpm/SOURCES/pengudroid-aurora.tar.gz" \
    pengudroid-aurora
rpmbuild -bb "$WORK/app.spec" --target armv7hl-linux \
    --define "_topdir $WORK/rpm" --define "_builddir $WORK/rpm/BUILD" >/dev/null
RPM="$WORK/rpm/RPMS/armv7hl/$PKG-0.2.1-$RELEASE.aurora.armv7hl.rpm"
[ -f "$RPM" ] || { echo "error: rpmbuild did not produce $RPM" >&2; exit 1; }

if [ "$SIGN" -eq 1 ]; then
    PSDK_CHROOT=$(echo "$HOME"/AuroraPlatformSDK-*/sdks/aurora_psdk/sdk-chroot | awk '{print $NF}')
    "$PSDK_CHROOT" rpmsign-external sign --force \
        --key="$HOME/.aurora-cli/keys/regular_key.pem" \
        --cert="$HOME/.aurora-cli/keys/regular_cert.pem" "$RPM" >/dev/null
fi
ls -la "$RPM"
sha256sum "$RPM" | cut -c1-16
echo "$RPM"
