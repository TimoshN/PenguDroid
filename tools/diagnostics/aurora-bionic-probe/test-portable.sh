#!/usr/bin/env bash
# Test the files actually packed in a portable RPM without any host Android tree.
set -euo pipefail
ulimit -c 0
src=$(cd "$(dirname "$0")" && pwd)
rpm=$(realpath "${1:?usage: test-portable.sh RPM [original.apk]}")
apk=
if [[ $# = 2 ]]; then apk=$(realpath -e "$2"); fi
id=io.github.denizomer10.PenguDroidBionicProbe
[[ $(rpm -qp --qf '%{NAME}' "$rpm" 2>/dev/null) = "$id" ]]
arch=$(rpm -qp --qf '%{ARCH}' "$rpm" 2>/dev/null)
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cd "$tmp"
rpm2cpio "$rpm" | cpio --quiet -id --no-absolute-filenames
if [[ -f usr/libexec/$id/pd-process ]]; then
    cmp "${apk:-$src/../../../fixtures/simple-activity/SimpleActivity.apk}" "usr/share/$id/boot/app/base.apk"
fi
cc -static -O2 -Wall -Werror -I"$src/../../aurora-bionic" -x c -o run - <<'C'
#define _GNU_SOURCE
#define PD_TEST_QEMU
#define PD_DATA "/opt/app/data"
#include "framework/framework.h"
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>

// Run the display protocol without Qt. A stop request queued immediately
// after a frame request must still allow the pending reply to complete.
static int window(void) {
    const size_t size = 480 * 720 * sizeof(unsigned);
    int pair[2];
    int memory = memfd_create("frame", MFD_CLOEXEC);
    if (memory < 0 || ftruncate(memory, size) ||
        socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0, pair)) return 1;
    pid_t pid = fork();
    if (pid < 0) return 2;
    if (!pid) {
        close(pair[0]);
        if (dup2(memory, 196) < 0 || dup2(pair[1], 197) < 0) _exit(125);
        pd_run_framework(PD_DATA "/lib", "/opt/app/libexec/ld", "/opt/app/libexec/pd-process", 1);
        _exit(127);
    }
    close(pair[1]);
    const unsigned *pixels = mmap(NULL, size, PROT_READ, MAP_SHARED, memory, 0);
    if (pixels == MAP_FAILED) return 3;
    for (int i = 0; i < 3; ++i) {
        char c;
        struct timespec now;
        if (clock_gettime(CLOCK_MONOTONIC, &now)) return 9;
        unsigned point[] = {i == 0 ? 0u : (i == 1 ? 2u : 1u), 80u + i, 120,
            (unsigned)now.tv_sec * 1000u + now.tv_nsec / 1000000u};
        if (send(pair[0], point, sizeof(point), MSG_NOSIGNAL) != sizeof(point)) return 10;
        if (send(pair[0], "N", 1, MSG_NOSIGNAL) != 1) return 4;
        if (i == 2 && send(pair[0], "Q", 1, MSG_NOSIGNAL) != 1) return 5;
        if (recv(pair[0], &c, 1, 0) != 1 || c != 'F') return 6;
        if (pixels[430 * 480 + 110] != 0xff184070u) return 7;
    }
    int status;
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status)) return 8;
    puts("window: three frames and clean shutdown OK");
    return 0;
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "apk")) {
        pd_run_framework(PD_DATA "/lib", "/opt/app/libexec/ld", "/opt/app/libexec/pd-process", 0);
        perror("launch app_process");
        return 127;
    }
    if (argc == 2 && !strcmp(argv[1], "framework")) {
        return window();
    }
    if (argc == 2 && !strcmp(argv[1], "art")) {
        pd_run_core_dex(PD_DATA "/lib", "/opt/app/libexec/ld", "/opt/app/libexec/vm", "PortableMain");
        perror("launch ART");
        return 127;
    }
    if (pd_prepare_runtime("/opt/app/data/lib")) {
        perror("private runtime");
        return 126;
    }
    execl("/qemu", "qemu", "-strace", "/opt/app/libexec/ld", "/opt/app/libexec/guest", NULL);
    return 127;
}
C
check() {
    local cpu=$1 bits=$2 suffix=$3 dir=$4
    local lib="$tmp/usr/share/$id/lib$dir" bin="$tmp/usr/libexec/$id"
    # uid 0 inside a disposable user namespace maps only to the caller.
    local cmd=(timeout 20 bwrap --die-with-parent --unshare-all --uid 0 --gid 0
        --clearenv --proc /proc --dev /dev --ro-bind "/usr/bin/qemu-$cpu-static" /qemu
        --ro-bind "$tmp/run" /run-test --ro-bind "$lib" /opt/app/data/lib
        --ro-bind "$bin/pd-linker$suffix" /opt/app/libexec/ld
        --ro-bind "$bin/pd-guest$suffix" /opt/app/libexec/guest)
    "${cmd[@]}" -- /run-test 2>trace | tee out
    grep -q "guest: API 37 $bits-bit Bionic, properties, dlopen, FP and TLS OK" out
    grep -q 'openat(.*"/proc/self/fd/198/p"' trace
    grep -q 'openat(.*"/proc/self/fd/198/ld"' trace
    if grep -E '"/(system/|apex/|dev/__properties__|dev/socket/property_service|linkerconfig/)| personality\(|madvise\([^,]+,[^,]+,(18|MADV_WIPEONFORK)[,)]' trace; then
        exit 1
    fi
    # A missing snapshot must not make the supervisor run the guest without it.
    mv "$lib/p" "$tmp/missing"
    local status=0
    "${cmd[@]}" -- /run-test >negative 2>&1 || status=$?
    [[ $status = 126 ]]
    mv "$tmp/missing" "$lib/p"
    if [[ -f $bin/pd-vm$suffix ]]; then
        "${cmd[@]}" --tmpfs /tmp --dir /private --chdir /private \
            --ro-bind "$tmp/usr/share/$id/boot" /opt/app/data/boot \
            --ro-bind "$bin/pd-vm$suffix" /opt/app/libexec/vm \
            -- /run-test art 2>trace-art | tee dex || { tail -12 trace-art; exit 1; }
        grep -q '^portable-dex: JNI_OnLoad, API 37 and worker TLS OK' dex
        grep -q '^portable-dex: mapped ART and Bionic from /opt/app/data/lib' dex
        grep -q '^portable-dex: ART .* OK' dex
    fi
    if [[ -f $bin/pd-process$suffix ]]; then
        local work="$tmp/frame-$bits"
        mkdir "$work"
        cmd[1]=240
        cmd+=(--tmpfs /tmp --chdir /private
              --ro-bind "$tmp/usr/share/$id/boot" /opt/app/data/boot
              --ro-bind "$bin/pd-process$suffix" /opt/app/libexec/pd-process)
        if [[ -n $apk ]]; then
            # Never grant arbitrary APK code write access to host paths.
            # Do not publish raw process output (exceptions may include secrets).
            local rc=0
            "${cmd[@]}" --tmpfs /private -- /run-test apk >app-log 2>&1 || rc=$?
            grep -E '^framework: (app_process |archive |bound |resumed |frame |failure depth=|JNI_OnLoad status=)' app-log || :
            if [[ $rc != 0 ]] || ! grep -q '^framework: frame .* OK$' app-log; then
                echo "APK did not complete successfully ($bits-bit; process status $rc)" >&2
                failed=1
            fi
            return
        fi
        "${cmd[@]}" --bind "$work" /private -- /run-test framework 2>framework-log | tee activity || {
            tail -12 framework-log; exit 1;
        }
        grep -q '^framework: bound org.pengudroid.simpleactivity$' activity
        grep -q '^framework: resumed org.pengudroid.simpleactivity.MainActivity$' activity
        grep -q '^framework: frame 480x720 OK$' activity
        grep -q '^framework: dispatched pointer events=3$' activity
        grep -q '^window: three frames and clean shutdown OK$' activity
        python3 - "$work/org.pengudroid.simpleactivity/frame.png" <<'PY'
from PIL import Image
import sys
with Image.open(sys.argv[1]) as image:
    assert image.size == (480, 720)
    colors = image.convert("RGB").getcolors(480 * 720)
    assert any(n > 10000 and c == (24, 64, 112) for n, c in colors)
    assert any(n > 50 and c == (255, 255, 255) for n, c in colors)
PY
    fi
}
failed=0
case "$arch" in
    armv7hl)
        check arm 32 '' ''
        if [[ -f usr/libexec/$id/pd-guest64 ]]; then check aarch64 64 64 /arm64; fi ;;
    aarch64) check aarch64 64 '' '' ;;
    *) exit 2 ;;
esac
exit "$failed"
