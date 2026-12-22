#!/usr/bin/env bash
# Usage: bash crates/pengudroid-shim/tests/memdl.sh arm|aarch64 /path/to/libpengudroid_shim.so
# Exercise the real preload interposer, not the rlib linked into unit tests.
set -euo pipefail
case ${1:-} in
    arm) prefix=arm-linux-gnueabihf; guest=(-mthumb -mfloat-abi=softfp);;
    aarch64) prefix=aarch64-linux-gnu; guest=();;
    *) echo 'expected arm or aarch64' >&2; exit 2;;
esac
shim=$(realpath "${2:?expected a target shim}")
out=${MEMDL_FIXTURE_DIR:-}
if [[ -n $out ]]; then
    mkdir -p "$out"
    out=$(realpath "$out")
fi
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cd "$tmp"
cc=$prefix-gcc
cxx=$prefix-g++
# getpid@LIBC makes host dlopen fail even on an executable /tmp. The stub
# only supplies link-time version metadata and is never loaded at runtime.
printf 'LIBC { global: getpid; };\n' > versions
"$cc" -nostdlib -shared -fPIC -Wl,-soname,libc.so.6,--version-script=versions \
    -x c - -o stub.so <<'C'
int getpid(void) { return -1; }
C
# The private dependency uses SysV hash, the root GNU hash. Exercise actual
# Thumb/softfp objects with pointer/integer arguments on the armhf host.
"$cc" "${guest[@]}" -nostdlib -shared -fPIC -Wl,-soname,peer.so,--hash-style=sysv \
    -x c - -o peer.so <<'C'
static int tag;
__thread int *marker = &tag;
__thread int counter = 41;
int next(void) { return marker == &tag ? ++counter : -1; }
C
"$cc" "${guest[@]}" -nostdlib -shared -fPIC -Wl,--hash-style=gnu \
    -x c - -x none ./peer.so ./stub.so -o simple.so <<'C'
extern int getpid(void), next(void);
static int value;
static int (*volatile call)(void) = next;
__attribute__((constructor)) static void init(void) { value = call(); }
int probe(void) { return value == 42 ? getpid() : -1; }
C

# Link the unwinder into the DSO. It must see PT_ARM_EXIDX on ARM and
# .eh_frame through dl_iterate_phdr on AArch64, even inside a constructor.
"$cxx" -nostdlib -shared -fPIC -Wl,--exclude-libs,ALL -x c++ - -x none \
    ./stub.so -lsupc++ -lgcc_eh -lgcc -o unwind.so <<'CPP'
extern "C" int getpid();
__attribute__((noinline)) static void raise_pid() { throw getpid(); }
static int caught() {
    try { raise_pid(); }
    catch (int pid) { return pid; }
    return -1;
}
static int value;
__attribute__((constructor)) static void init() { value = caught(); }
extern "C" int probe() { return value == getpid() ? caught() : -1; }
CPP

# Exercise Android APS2 plus RELR bitmaps longer than a single native word.
lld="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | awk '/^host:/ {print $2}')/bin/gcc-ld"
"$cc" -B"$lld" -fuse-ld=lld -nostdlib -shared -fPIC \
    -Wl,--pack-dyn-relocs=android+relr,--use-android-relr-tags \
    -x c - -x none ./stub.so -o packed.so <<'C'
extern int getpid(void);
static int tag;
static int (*volatile pid)(void) = getpid;
static int *volatile entries[68] = {[0 ... 67] = &tag};
int probe(void) {
    for (int i = 0; i < 68; ++i)
        if (entries[i] != &tag) return -1;
    return pid();
}
C

"$cc" -x c - -ldl -pthread -o check <<'C'
#define _GNU_SOURCE
#include <assert.h>
#include <dlfcn.h>
#include <pthread.h>
#include <string.h>
#include <unistd.h>
static void *worker(void *h) {
    int *counter = dlsym(h, "counter");
    int (*next)(void) = dlsym(h, "next");
    assert(counter && *counter == 41 && next && next() == 42);
    *counter = 99;
    return NULL;
}
int main(int argc, char **argv) {
    if (argc < 2) return 2;
    void *h = dlopen(argv[1], RTLD_NOW);
    if (argc == 3) return h != NULL;  // negative control, fallback disabled
    assert(h);
    int (*probe)(void) = dlsym(h, "probe");
    assert(probe && probe() == getpid());
    Dl_info info;
    assert(dladdr(probe, &info) && !strcmp(info.dli_fname, argv[1]));
    assert(info.dli_saddr == (void *)probe && !strcmp(info.dli_sname, "probe"));
    // ART probes multiple DSOs for each JNI native. Both the miss and a
    // dependency hit re-enter the public dlsym via the system loader.
    assert(!dlsym(h, "Java_example_missing"));
    const char *error = dlerror();
    assert(error && strstr(error, "Java_example_missing") && !dlerror());
    int (*pid)(void) = dlsym(h, "getpid");
    assert(pid && pid() == getpid());
    if (strstr(argv[1], "/simple.so")) {
        pthread_t thread;
        assert(!pthread_create(&thread, NULL, worker, h));
        assert(!pthread_join(thread, NULL));
        int *counter = dlsym(h, "counter");
        assert(counter && *counter == 42);
    }
    assert(!dlclose(h));
    assert(!dladdr(probe, &info));
}
C

if [[ -n $out ]]; then
    cp check simple.so peer.so unwind.so packed.so "$out/"
fi
for fixture in simple.so unwind.so packed.so; do
    run=(timeout 10s "qemu-$1-static" -L "/usr/$prefix"
         -E "LD_PRELOAD=$shim" -E "PENGUDROID_MEMDL_DIRS=$tmp")
    "${run[@]}" -E PENGUDROID_MEMDL=0 ./check "$tmp/$fixture" disabled
    "${run[@]}" -E PENGUDROID_MEMDL=1 -E "PENGUDROID_ART_LIBS=$tmp" ./check "$tmp/$fixture" disabled
    "${run[@]}" -E PENGUDROID_MEMDL=1 ./check "$tmp/$fixture"
    echo "$fixture: ok"
done
