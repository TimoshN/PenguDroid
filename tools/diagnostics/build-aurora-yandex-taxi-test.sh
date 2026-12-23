#!/usr/bin/env bash
# Repack a locally built Yandex Go 5.98.6 Aurora RPM for a compatibility test.
# Usage: bash $0 BASE_RPM NEW_RELEASE OUTPUT_DIR
# The optional legacy fourth-argument form builds the packaged-library control.
set -euo pipefail

if [[ ( $# != 3 && $# != 4 ) || ! $2 =~ ^([2-9]|[1-9][0-9]+)$ ]]; then
    echo "usage: $0 BASE_RPM NEW_RELEASE [ORIGINAL_SO] OUTPUT_DIR (release >= 2)" >&2
    exit 2
fi
ROOT=$(cd -- "$(dirname -- "$0")/../.." && pwd)
BASE=$(realpath "$1")
RELEASE=$2
MODE=memdl
SHIM_ARGS=()
if [[ $# == 4 ]]; then
    MODE=compat
    SHIM_ARGS+=(--no-default-features)
    ORIGINAL=$(realpath "$3")
fi
mkdir -p "${!#}"
OUT=$(realpath "${!#}")
PACKAGE=io.github.denizomer10.ru_yandex_taxi
VERSION=5.98.6
ARCH=aarch64
SDK=${PENGUDROID_AURORA_SDK:-$HOME/AuroraPlatformSDK-5.2.0.180}
SYSROOT="$SDK/targets/AuroraOS-$(basename "$SDK" | cut -d- -f2-)-base-aarch64"
SYSROOT=${PENGUDROID_AURORA_SYSROOT:-$SYSROOT}
CHROOT="$SDK/sdks/aurora_psdk/sdk-chroot"
TOOLCHAIN=${PENGUDROID_RUST_TOOLCHAIN:-1.93}
HOST_BIN=${PENGUDROID_HOST_BIN:-$ROOT/target/debug/pengudroid}

[[ -d $SYSROOT && -x $CHROOT ]]
[[ $MODE == memdl || -x $HOST_BIN ]]
[[ $(rpm -qp --qf '%{NAME} %{VERSION} %{RELEASE} %{ARCH}' "$BASE") == "$PACKAGE $VERSION 1 $ARCH" ]]
"$CHROOT" rpm-validator -p regular "$BASE"
rpm -qp --qf '[%{FILENAMES}\t%{FILEMODES:perms}\n]' "$BASE" | awk -F '\t' -v pkg="$PACKAGE" '
    $1 ~ /(^|\/)(\.|\.\.)(\/|$)/ || NF != 2 || $2 !~ /^[-d]/ { exit 1 }
    $1 == "/usr/bin/" pkg || $1 == "/usr/share/applications/" pkg ".desktop" { next }
    $1 == "/usr/share/" pkg || index($1, "/usr/share/" pkg "/") == 1 { next }
    $1 ~ ("^/usr/share/icons/hicolor/[0-9]+x[0-9]+/apps/") && substr($1, length($1) - length(pkg) - 3) == pkg ".png" { next }
    { exit 1 }
'
check_sha() { printf '%s  %s\n' "$1" "$2" | sha256sum --check; }
if [[ $MODE == compat ]]; then
    check_sha ab6c989f710ebc572094598eab3a7ef0fd518cd5228cedcb6e64236f46994550 "$ORIGINAL"
fi

CARGO_DIR=${PENGUDROID_TAXI_CARGO_DIR:-$OUT/cargo}
mkdir -p "$CARGO_DIR"
CARGO_DIR=$(realpath "$CARGO_DIR")
LLD="$(rustc "+$TOOLCHAIN" --print sysroot)/lib/rustlib/$(rustc "+$TOOLCHAIN" -vV | awk '/^host:/ {print $2}')/bin/gcc-ld"
(
    cd "$ROOT"
    export CC=aarch64-linux-gnu-gcc AR=aarch64-linux-gnu-ar CARGO_TARGET_DIR="$CARGO_DIR"
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$CC"
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-B$LLD -C link-arg=-fuse-ld=lld -C link-arg=--sysroot=$SYSROOT"
    cargo "+$TOOLCHAIN" build --release --offline --locked --target aarch64-unknown-linux-gnu \
        -p pengudroid-shim "${SHIM_ARGS[@]}" --features aurora-yandex-taxi-test
)
SHIM="$CARGO_DIR/aarch64-unknown-linux-gnu/release/libpengudroid_shim.so"
TEMP=$(mktemp -d "$OUT/.build.XXXXXXXX")
trap 'rm -rf -- "$TEMP"' EXIT
STAGE="$TEMP/pengudroid-aurora"
mkdir -p "$STAGE" "$TEMP/rpm/SOURCES" "$TEMP/rpm/BUILD"
(cd "$STAGE" && rpm2cpio "$BASE" | cpio --quiet --no-absolute-filenames -idm)
DATA="$STAGE/usr/share/$PACKAGE"
check_sha 7ee7decdf8dd6390e83088d19a9a537a9feeeb8974d32204d0ba2e6d05bc3692 "$DATA/apps/ru_yandex_taxi.apk"
# Newer templates install the shim as the Bionic libc provider.
PROVIDER="$DATA/lib/libpengudroid_shim.so"
[[ -f $PROVIDER ]] || PROVIDER="$DATA/lib/pengudroid-bionic/libc.so"
cp -- "$PROVIDER" "$TEMP/base-shim.so"
# The Packager also installs identical aliases of the shim as framework DSOs.
for lib in "$DATA"/lib/*.so "$DATA/lib/pengudroid-bionic/libc.so"; do
    if cmp -s -- "$lib" "$TEMP/base-shim.so"; then
        install -m 0644 "$SHIM" "$lib"
    fi
done
COMPAT="$DATA/lib/ru.yandex.taxi/libpengudroid_yandex_taxi_compat.so"
if [[ $MODE == compat ]]; then
    "$HOST_BIN" --cli de-bionic "$ORIGINAL" "$TEMP/compat.so"
    check_sha d4dbc69938433a11a7b8cedd9f2e4f08289e0cad8bd61db7c69e8797925a10c6 "$TEMP/compat.so"
    install -m 0644 "$TEMP/compat.so" "$COMPAT"
else
    [[ ! -e $COMPAT ]]
fi

tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
    -C "$TEMP" -czf "$TEMP/rpm/SOURCES/pengudroid-aurora.tar.gz" pengudroid-aurora
rpmbuild -bb "$ROOT/rpm/aurora/qthost.spec" --target "$ARCH-linux" \
    --define "_topdir $TEMP/rpm" --define "_builddir $TEMP/rpm/BUILD" \
    --define "qthost_package $PACKAGE" --define "qthost_version $VERSION" \
    --define "qthost_release $RELEASE" --define "qthost_release_suffix .$MODE" \
    --define 'qthost_license Proprietary'
NAME="$PACKAGE-$VERSION-$RELEASE.$MODE.$ARCH.rpm"
RPM="$TEMP/rpm/RPMS/$ARCH/$NAME"
"$CHROOT" rpmsign-external sign --force \
    --key="$HOME/.aurora-cli/keys/regular_key.pem" --cert="$HOME/.aurora-cli/keys/regular_cert.pem" "$RPM"
"$CHROOT" rpm-validator -p regular "$RPM"
mv -- "$RPM" "$OUT/$NAME"
sha256sum "$OUT/$NAME"
