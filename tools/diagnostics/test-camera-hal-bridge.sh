#!/bin/sh
# Test the production broker and client using a fixture with StreamCamera's C ABI.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
source_dir=$root/native/camera-provider/streamcamera
output=$(mktemp -d)
trap 'rm -rf -- "$output"' EXIT
cxx=${CXX:-c++}
"$cxx" -std=c++17 -O2 -Wall -Wextra -Werror -fPIC -shared -pthread \
    "$source_dir/test_driver.cpp" -o "$output/libstreamcamera-compat.so.0"
"$cxx" -std=c++17 -O2 -Wall -Wextra -Werror -pthread \
    "$source_dir/test_bridge.cpp" "$source_dir/bridge.cpp" "$source_dir/streamcamera_backend.cpp" \
    -ldl -o "$output/test-bridge"
LD_LIBRARY_PATH="$output" "$output/test-bridge"
sh "$root/tools/diagnostics/build-camera-hal-bridge.sh" "$output/pengudroid-streamcamera-host"
LD_LIBRARY_PATH="$output" "$output/pengudroid-streamcamera-host" --probe rear
LD_LIBRARY_PATH="$output" "$output/pengudroid-streamcamera-host" --probe front

# Exercise the inherited fd across exec as used by a trusted HAL launcher.
LD_LIBRARY_PATH="$output" python3 - "$output/pengudroid-streamcamera-host" <<'PY'
import socket
import struct
import subprocess
import sys

header = struct.Struct("<4sII")
guest, host = socket.socketpair()
with guest, host:
    fd = host.fileno()
    process = subprocess.Popen([sys.argv[1], "--serve-fd", str(fd)], pass_fds=(fd,))
    host.close()
    guest.settimeout(3)
    with guest.makefile("rb") as wire:
        def request(code, payload=b""):
            guest.sendall(header.pack(b"PDC1", code, len(payload)) + payload)
            magic, reply, size = header.unpack(wire.read(header.size))
            assert magic == b"PDC1" and size < 2 * 1024 * 1024
            data = wire.read(size)
            assert len(data) == size
            return reply, data

        try:
            code, modes = request(1)
            assert code == 5 and len(modes) == 40
            rear = modes[:20]
            width, height, *_ = struct.unpack("<5I", rear)
            assert request(2, rear) == (6, b"")
            code, frame = request(3)
            assert code == 7 and len(frame) == 8 + width * height * 3 // 2
            assert frame[8:12] == bytes([16, 17, 18, 19])
            assert request(4) == (6, b"")
        finally:
            guest.shutdown(socket.SHUT_RDWR)
            try:
                assert process.wait(timeout=3) == 0
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise
print("StreamCamera bridge: inherited fd across exec passed")
PY
