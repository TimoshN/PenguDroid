#!/bin/sh
# Materialise the Android 17 data-only runtime used by the Aurora RPMs
# (AArch64 and ARMv7). Extraction is a build-host operation only: the resulting
# files are installed directly by RPM and are never unpacked by the application
# launcher.
#
# Usage: tools/prepare-aurora-minimal-runtime.sh [arm64|arm]
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ARCH=${1:-arm64}

case "$ARCH" in
    arm64)
        # Pristine GSI extraction kept on the build host.
        ARCHIVE="$ROOT/target/aurora/android17-arm64.tar.gz"
        FULLDIR="$ROOT/target/aurora/android17-arm64-full"
        FULLTREE=android17-arm64
        OUT="$ROOT/target/aurora/android17-arm64-minimal/android17-arm64"
        MANIFEST="$ROOT/rpm/aurora/android17-arm64-minimal.files"
        BOOTIMG=system/framework/arm64/boot.art
        ;;
    arm)
        # Aggressive-pass ARM32 tree, packaged next to its source directory.
        ARCHIVE="$ROOT/android_runtime/android17-armv7.tar.gz"
        FULLDIR="$ROOT/target/aurora/android17-arm-full"
        FULLTREE=armv7
        OUT="$ROOT/target/aurora/android17-armv7-minimal/android17-armv7"
        MANIFEST="$ROOT/rpm/aurora/android17-armv7-minimal.files"
        BOOTIMG=system/framework/arm/boot.art
        ;;
    *) echo "error: unsupported runtime arch: $ARCH (use arm64 or arm)" >&2; exit 1 ;;
esac
FULL="$FULLDIR/$FULLTREE"

[ -f "$ARCHIVE" ] || { echo "error: missing $ARCHIVE" >&2; exit 1; }
[ -f "$MANIFEST" ] || { echo "error: missing $MANIFEST" >&2; exit 1; }

if [ ! -f "$FULL/system/framework/framework.jar" ]; then
    rm -rf "$FULLDIR"
    mkdir -p "$FULLDIR"
    tar -xzf "$ARCHIVE" -C "$FULLDIR"
fi

rm -rf "$(dirname "$OUT")"
mkdir -p "$OUT"
(
    cd "$FULL"
    while IFS= read -r path; do
        [ -n "$path" ] || continue
        [ -f "$path" ] || { echo "error: runtime file is missing: $path" >&2; exit 1; }
        cp -a --parents -- "$path" "$OUT/"
    done < "$MANIFEST"
    # Keep Android's mount-point links (apex -> system/apex, etc), but copy no
    # unlisted regular files. Broken optional links are harmless to the guest.
    find . -type l -exec cp -a --parents -- '{}' "$OUT/" ';'
)
# Preserve required data behind links as ordinary files (data the allow-list
# keeps, such as icu and tzdata payloads behind /apex links). Links to omitted
# native binaries remain absent.
find "$OUT" -type l | while IFS= read -r link; do
    if [ -f "$link" ]; then
        cp -L "$link" "$link.pengudroid-copy"
        mv "$link.pengudroid-copy" "$link"
    fi
done
# APM rejects Android's remaining symlink forest. PenguDroid maps /apex,
# /product and /system_ext directly into system/, so no links are required.
find "$OUT" -type l -delete
find "$OUT" -type f -exec chmod 0644 '{}' '+'
find "$OUT" -depth -type d -empty -delete

# A data-only runtime takes executable ART libraries from PENGUDROID_ART_LIBS.
python3 - "$OUT/pengudroid-runtime.json" <<'PY'
import json
import sys
path = sys.argv[1]
with open(path, encoding="utf-8") as stream:
    manifest = json.load(stream)
manifest["data_only"] = True
with open(path, "w", encoding="utf-8") as stream:
    json.dump(manifest, stream, indent=2, sort_keys=True)
    stream.write("\n")
PY

# ART rejects writable DEX inputs. RPM installs these files read-only as well.
find "$OUT" -type f \( -name '*.apk' -o -name '*.jar' -o -name '*.art' \
    -o -name '*.oat' -o -name '*.odex' -o -name '*.vdex' \) -exec chmod a-w '{}' '+'
# Boot images (framework/<arch>, framework/oat, framework/boot*.vdex) are
# deliberately excluded: the translation bridge cannot resume after the uffd
# GC's SIGBUS, so imageless -Xint is the only supported mode and the AOT
# payload is dead weight. The hashes remain in pengudroid-runtime.json for
# restoring image mode later.
for required in \
    system/build.prop \
    system/framework/framework.jar \
    system/apex/com.android.art/javalib/core-oj.jar \
    system/apex/com.android.art/javalib/core-libart.jar \
    system/apex/com.android.i18n/javalib/core-icu4j.jar; do
    [ -f "$OUT/$required" ] || { echo "error: incomplete minimal runtime: $required" >&2; exit 1; }
done
# services.jar is system_server's code; no service process is ever started, so
# it must not slip back into the payload.
for excluded in system/framework/services.jar "$BOOTIMG"; do
    [ ! -e "$OUT/$excluded" ] || { echo "error: excluded file present: $excluded" >&2; exit 1; }
done

du -sh "$OUT"
