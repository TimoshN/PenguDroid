#!/bin/sh
# Build the Aurora/glibc side only. For a phone set CXX to its SDK compiler.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
source_dir=$root/native/camera-provider/streamcamera
output=${1:-$root/target/camera-hal/pengudroid-streamcamera-host}
mkdir -p "$(dirname -- "$output")"
"${CXX:-c++}" -std=c++17 -O2 -Wall -Wextra -Werror -pthread \
    "$source_dir/bridge.cpp" "$source_dir/streamcamera_backend.cpp" "$source_dir/host_main.cpp" \
    -ldl -o "$output"
printf '%s\n' "$output"
