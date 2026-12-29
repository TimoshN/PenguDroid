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
tests=$(cd "$(dirname "$0")" && pwd)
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
# Test the packaged Bionic provider with the host's default ABI (including
# 32-bit off_t on armhf) before compiling softfp guest objects.
mkdir pengudroid-bionic compat
cp "$shim" pengudroid-bionic/libc.so
aliases=(libc.so libdl.so libm.so libaaudio.so libOpenSLES.so)
for name in "${aliases[@]}"; do
    ln -s "$tmp/pengudroid-bionic/libc.so" "compat/$name"
done
"$cc" "$tests/guest_libc.c" -pthread -ldl -o guest-libc
timeout 15s "qemu-$1-static" -L "/usr/$prefix" \
    -E "LD_PRELOAD=$tmp/pengudroid-bionic/libc.so" \
    -E "LD_LIBRARY_PATH=$tmp/compat" ./guest-libc "${aliases[@]}"
echo "guest-libc: ok"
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

# Original APK mode works independently of the fallback, from a single
# private ABI directory. Exercise Android's entry point and the real ELF
# symbol versions rather than just verifying that the provider exports them.
originals="$tmp/code_cache/apk-libs-test"
mkdir -p "$originals"
cp simple.so peer.so packed.so "$originals/"
# dlopen must use one instance even when a constructor recursively reopens
# its own DSO. The guest has a SONAME different from its on-disk basename.
"$cc" "${guest[@]}" -nostdlib -shared -fPIC -Wl,-soname,libalias.so \
    -x c - -o "$originals/reopen.so" <<'C'
extern void *dlopen(const char *, int);
extern int dlclose(void *);
static int initialized;
__attribute__((constructor)) static void init(void) {
    void *self = dlopen("libalias.so", 4); /* RTLD_NOLOAD */
    if (self && !dlclose(self)) ++initialized;
}
int probe(void) { return initialized; }
extern void *dlsym(void *, const char *);
int nested(void) {
    void *peer = dlopen("peer.so", 2);
    if (!peer) return -1;
    int (*next)(void) = dlsym(peer, "next");
    int value = next ? next() : -2;
    return dlclose(peer) ? -3 : value;
}
C
# Diamond: direct dependencies left and right both use the same leaf.
# Direct right wins over indirect leaf even though left is listed first.
so=("$cc" "${guest[@]}" -nostdlib -shared -fPIC -Wl,--no-as-needed)
"${so[@]}" -Wl,-soname,leaf.so -x c - -o "$originals/leaf.so" <<'C'
static int order;
__attribute__((constructor)) static void init(void) { order = 1; }
int pick(void) { return 7; }
int append(int n) { return order = order * 10 + n; }
C
for n in 2 3; do
    "${so[@]}" -Wl,-soname,dep$n.so -x c - -x none "$originals/leaf.so" -o "$originals/dep$n.so" <<C
extern int append(int);
__attribute__((constructor)) static void init(void) { append($n); }
#if $n == 3
int pick(void) { return 42; }
#endif
C
done
"${so[@]}" -x c - -x none "$originals/dep2.so" "$originals/dep3.so" -o "$originals/diamond.so" <<'C'
extern int append(int), pick(void);
static int order;
__attribute__((constructor)) static void init(void) { order = append(4); }
int probe(void) { return order == 1234 ? pick() : -order; }
C
# A private DSO provides two implementations with the same base name.
# The consumer imports both and also calls the guest's own dlvsym.
printf 'TEST_1 {}; TEST_2 {} TEST_1;\n' > private.versions
"${so[@]}" -Wl,-soname,versions.so,--version-script=private.versions \
    -x c - -o "$originals/versions.so" <<'C'
int old_value(void) { return 12; }
int current_value(void) { return 30; }
__asm__(".symver old_value,value@TEST_1");
__asm__(".symver current_value,value@@TEST_2");
C
"${so[@]}" -x c - -x none "$originals/versions.so" -o "$originals/consumer.so" <<'C'
extern int legacy(void), value(void);
__asm__(".symver legacy,value@TEST_1");
int combined(void) { return legacy() + value(); }
extern void *dlvsym(void *, const char *, const char *);
int by_version(void *handle) {
    int (*fn)(void) = dlvsym(handle, "value", "TEST_1");
    return fn ? fn() : -1;
}
extern void *dlsym(void *, const char *);
int default_lookup(void) {
    // Bionic's LP32 special handles differ from glibc's.
#ifdef __arm__
    void *global = (void *)-1;
#else
    void *global = (void *)0;
#endif
    void *(*lookup)(void *, const char *, const char *) = dlsym(global, "dlvsym");
    return dlsym(global, "__pengudroid_original_libs_v1") != 0 &&
           dlvsym(global, "memset", "LIBC") != 0 && lookup == dlvsym;
}
C
# A missing version in a private provider must not resolve to an unrelated
# export with the same base name in the host process.
printf 'TEST_MISSING { global: getpid; };\n' > missing.versions
"${so[@]}" -Wl,-soname,versions.so,--version-script=missing.versions \
    -x c - -o missing-link-only.so <<'C'
int getpid(void) { return 0; }
C
"${so[@]}" -x c - -x none ./missing-link-only.so -o "$originals/missing.so" <<'C'
extern int getpid(void);
int probe(void) { return getpid(); }
C
chmod 0400 "$originals/"*.so
sha256sum "$originals/"*.so > originals.sha256
"$cc" -x c - -ldl -pthread -o original-check <<'C'
#define _GNU_SOURCE
#include <assert.h>
#include <dlfcn.h>
#include <pthread.h>
#include <string.h>
#include <unistd.h>
static void *(*load)(const char *, int, void *);
static void *open_again(void *unused) {
    return load("reopen.so", RTLD_NOW, NULL);
}
int main(void) {
    assert(dlsym(RTLD_DEFAULT, "__pengudroid_original_libs_v1"));
    load = dlsym(RTLD_DEFAULT, "android_dlopen_ext");
    assert(load);
    assert(!load("simple.so", RTLD_NOW | RTLD_NOLOAD, NULL));
    assert(dlerror() && !dlerror());
    void *h = load("simple.so", RTLD_NOW, NULL);
    assert(h);
    int (*probe)(void) = dlsym(h, "probe");
    assert(probe && probe() == getpid());
    assert(load("simple.so", RTLD_NOW, NULL) == h);
    assert(dlopen("simple.so", RTLD_NOW | RTLD_NOLOAD) == h);
    assert(!dlclose(h) && !dlclose(h));
    assert(dlsym(h, "probe") == (void *)probe && probe() == getpid());
    void *peer = load("peer.so", RTLD_NOW | RTLD_NOLOAD, NULL);
    assert(peer && peer != h && dlsym(peer, "next") == dlsym(h, "next"));
    assert(!dlsym(peer, "probe") && dlerror());
    assert(!dlclose(h));
    int (*next)(void) = dlsym(peer, "next");
    assert(next && next() == 43 && !dlclose(peer));
    assert(!load("simple.so", RTLD_NOW | RTLD_NOLOAD, NULL) && dlerror());
    pthread_t threads[4];
    for (int i = 0; i < 4; ++i) assert(!pthread_create(&threads[i], NULL, open_again, NULL));
    for (int i = 0; i < 4; ++i) {
        void *again;
        assert(!pthread_join(threads[i], &again) && again);
        if (!i) h = again;
        assert(h == again);
    }
    probe = dlsym(h, "probe");
    assert(probe && probe() == 1);
    int (*nested)(void) = dlsym(h, "nested");
    assert(nested && nested() == 42);
    assert(dlopen("libalias.so", RTLD_NOW | RTLD_NOLOAD) == h);
    for (int i = 0; i < 5; ++i) assert(!dlclose(h));
    assert(!dlopen("libalias.so", RTLD_NOW | RTLD_NOLOAD) && dlerror());
    h = load("diamond.so", RTLD_NOW, NULL);
    assert(h);
    probe = dlsym(h, "probe");
    int (*pick)(void) = dlsym(h, "pick");
    assert(probe && probe() == 42 && pick && pick() == 42);
    assert(load("diamond.so", RTLD_NOW | RTLD_NODELETE, NULL) == h);
    assert(!dlclose(h) && !dlclose(h));
    assert(load("diamond.so", RTLD_NOLOAD | RTLD_NOW, NULL) == h);
    assert(probe() == 42 && !dlclose(h));
    h = load("consumer.so", RTLD_NOW, NULL);
    assert(h);
    void *(*versioned)(void *, const char *, const char *) =
        dlsym(RTLD_DEFAULT, "__loader_dlvsym");
    assert(versioned);
    int (*current)(void) = dlsym(h, "value");
    int (*old)(void) = versioned(h, "value", "TEST_1");
    assert(current && current() == 30 && old && old() == 12);
    assert(versioned(h, "value", "TEST_2") == (void *)current);
    assert(!versioned(h, "value", "TEST_3") && dlerror() && !dlerror());
    int (*combined)(void) = dlsym(h, "combined");
    int (*by_version)(void *) = dlsym(h, "by_version");
    assert(combined && combined() == 42 && by_version && by_version(h) == 12);
    int (*lookup)(void) = dlsym(h, "default_lookup");
    assert(lookup && lookup());
    assert(!dlsym(h, "getpid") && dlerror());
    assert(!dlclose(h));
    assert(!load("missing.so", RTLD_NOW, NULL));
    const char *error = dlerror();
    assert(error && strstr(error, "getpid@TEST_MISSING") && !dlerror());
    char buf[10];
    __typeof__(&memset) fill = dlvsym(RTLD_DEFAULT, "memset", "LIBC");
    __typeof__(&memcpy) copy = dlvsym(RTLD_DEFAULT, "memcpy", "LIBC");
    __typeof__(&memmove) move = dlvsym(RTLD_DEFAULT, "memmove", "LIBC");
    __typeof__(&memcmp) compare = dlvsym(RTLD_DEFAULT, "memcmp", "LIBC");
    assert(fill && copy && move && compare);
    assert(fill(buf, 'x', sizeof buf) == buf);
    assert(copy(buf, "abcd", 4) == buf);
    assert(move(buf + 2, buf, 4) == buf + 2);
    assert(!compare(buf, "ababcdxxxx", sizeof buf));
    assert(compare(buf, "abcdef", 6) < 0);
}
C
run=(timeout 15s "qemu-$1-static" -L "/usr/$prefix" -E "LD_PRELOAD=$shim"
     -E "PENGUDROID_PREFIX=$tmp" -E "PENGUDROID_ORIGINAL_LIB_DIR=$originals"
     -E "PENGUDROID_NATIVE_LIB_DIRS=$originals" -E PENGUDROID_MEMDL=0)
"${run[@]}" ./original-check
"${run[@]}" ./check "$originals/packed.so"
"${run[@]}" ./check "$tmp/simple.so" disabled
"${run[@]}" -E "PENGUDROID_ART_LIBS=$originals" ./check "$originals/simple.so" disabled
sha256sum -c originals.sha256
