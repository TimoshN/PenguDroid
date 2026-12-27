#!/usr/bin/env bash
# Run with the same Aurora CRT and explicit dynamic loader as the Qt host.
set -euo pipefail
sdk=${PENGUDROID_AURORA_SDK:?Set PENGUDROID_AURORA_SDK to an Aurora Platform SDK}
src=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
for arch in armv7hl aarch64; do
    case $arch in
        armv7hl)
            cpu=arm
            cc=arm-linux-gnueabihf-gcc
            loader=ld-linux-armhf.so.3
            extra=("$src/../armv7-start.S" -Wl,--wrap=__libc_start_main)
            ;;
        aarch64)
            cpu=aarch64
            cc=aarch64-linux-gnu-gcc
            loader=ld-linux-aarch64.so.1
            extra=()
            ;;
    esac
    targets=("$sdk"/targets/*-"$arch")
    root=${targets[-1]}
    qemu="$sdk/sdks/aurora_psdk/usr/bin/qemu-$cpu-static"
    "$cc" -B"$root/lib/" --sysroot="$root" -fPIE -pie -O2 "$src/initial_stack.c" \
        "${extra[@]}" -o "$tmp/probe"
    for args in '' 'one' 'one two' 'one two three'; do
        read -ra argv <<< "$args"
        "$qemu" -L "$root" "$root/lib/$loader" "$tmp/probe" "${argv[@]}"
    done
    echo "$arch: initial stack passed"
done
