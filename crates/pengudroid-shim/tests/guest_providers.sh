#!/usr/bin/env bash
# Usage: bash guest_providers.sh arm|aarch64 /path/to/libpengudroid_shim.so /path/to/aurora-sysroot
# Test the pre-ART glibc boundary with an independent, ordinary platform DSO.
set -euo pipefail
case ${1:-} in
    arm) arch=armv7hl; cc=arm-linux-gnueabihf-gcc ;;
    aarch64) arch=aarch64; cc=aarch64-linux-gnu-gcc ;;
    *) exit 2 ;;
esac
root=$(cd "$(dirname "$0")/../../.." && pwd)
shim=$(realpath "$2")
sysroot=$(realpath "$3")
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cd "$tmp"
mkdir pengudroid-bionic org.example.private
cp "$shim" pengudroid-bionic/libc.so
"$cc" -shared -fPIC -nostdlib -Wl,-z,relro,-soname,libandroid_runtime.so \
    -x c - -o libandroid_runtime.so <<'C'
int runtime_add(int a, int b) { return a + b; }
C
"$cc" -shared -fPIC -nostdlib -Wl,-z,relro,-soname,libandroid.so \
    -x c - -x none ./libandroid_runtime.so -o libandroid.so <<'C'
extern int runtime_add(int, int);
int platform_add(int a, int b) { return runtime_add(a, b); }
C
cp libandroid_runtime.so org.example.private/
sha256sum org.example.private/libandroid_runtime.so > private.sha256
python3 "$root/tools/aurora_guest_providers.py" "$tmp" "$arch"
sha256sum -c private.sha256
"$cc" -Wall -Werror -x c - -ldl -o check <<'C'
#define _GNU_SOURCE
#include <assert.h>
#include <dlfcn.h>
#include <link.h>
#include <stdio.h>
#include <string.h>

static void *load(const char *name) {
    void *h = dlopen(name, RTLD_NOW | RTLD_LOCAL);
    if (!h) fprintf(stderr, "%s\n", dlerror());
    assert(h);
    struct link_map *map;
    assert(dlinfo(h, RTLD_DI_LINKMAP, &map) == 0);
    const ElfW(Ehdr) *eh = (const void *)map->l_addr;
    const ElfW(Phdr) *ph = (const void *)(map->l_addr + eh->e_phoff);
    unsigned seen = 0;
    for (const ElfW(Dyn) *p = map->l_ld; p->d_tag; ++p) {
        if (p->d_tag != DT_GNU_HASH && p->d_tag != DT_HASH &&
            p->d_tag != DT_STRTAB && p->d_tag != DT_SYMTAB) continue;
        int valid = 0;
        for (int i = 0; i < eh->e_phnum; ++i) {
            if (ph[i].p_type == PT_LOAD && p->d_un.d_ptr >= ph[i].p_vaddr &&
                p->d_un.d_ptr - ph[i].p_vaddr < ph[i].p_filesz) valid = 1;
        }
        assert(valid);
        seen |= p->d_tag == DT_STRTAB ? 1 : p->d_tag == DT_SYMTAB ? 2 : 4;
    }
    assert(seen == 7);
    return h;
}
int main(void) {
    void *shim = load("libpengudroid_shim.so");
    void *log = load("liblog.so");
    void *dl = load("libdl.so");
    void *math = load("libm.so");
    int (*device)(void) = dlvsym(shim, "android_get_device_api_level", "LIBC_Q");
    int (*target)(void) = dlvsym(dl, "android_get_application_target_sdk_version", "LIBC_N");
    int (*compat_target)(void) = dlvsym(shim, "android_get_application_target_sdk_version", "LIBC_N");
    _Bool (*set_target)(unsigned) = dlvsym(shim, "android_set_application_target_sdk_version", "LIBDL_ANDROID");
    void *(*open_ext)(const char *, int, const void *) = dlvsym(dl, "android_dlopen_ext", "LIBC");
    assert(device && target && compat_target && set_target && open_ext);
    assert(device() == 37 && set_target(34) && target() == 34 && compat_target() == 34);
    assert(device() == 37 && set_target(0) && target() == device());
    assert(!dlvsym(dl, "android_get_application_target_sdk_version", "LIBC"));
    assert(!dlvsym(shim, "android_get_device_api_level", "LIBC_N"));
    assert(dlvsym(shim, "android_dlopen_ext", "LIBC"));
#ifdef __arm__
    assert(dlvsym(dl, "dl_unwind_find_exidx", "LIBC"));
    typedef double (__attribute__((pcs("aapcs"))) *guest_sqrt)(double);
#else
    typedef double (*guest_sqrt)(double);
#endif
    guest_sqrt root = dlvsym(math, "sqrt", "LIBC");
    assert(root && root(81.0) == 9.0);
    assert(!dlclose(math));
    void *platform = load("libandroid.so");
    void *again = open_ext("libandroid.so", RTLD_NOW, NULL);
    assert(again == platform && !dlclose(again));
    void *runtime = load("libandroid_runtime.so");
    assert(runtime != platform && !dlclose(runtime));
    assert(shim != log && shim != dl && dl != log);
    int (*print)(int, const char *, const char *, ...) = dlvsym(log, "__android_log_print", "LIBLOG");
    assert(print && print(4, "ProviderTest", "%d:%s:%d", 7, "arm", 42) == 8);
    void (*set)(int) = dlvsym(log, "__android_log_set_minimum_priority", "LIBLOG_R");
    int (*get)(void) = dlsym(shim, "__android_log_get_minimum_priority");
    assert(set && get);
    set(5);
    assert(get() == 5);
    void *(*lookup)(void *, const char *) = dlvsym(dl, "dlsym", "LIBC");
    assert(lookup);
    int (*add)(int, int) = lookup(platform, "platform_add");
    assert(add && add(19, 23) == 42);
    assert(!dlclose(platform) && !dlclose(log) && !dlclose(dl) && !dlclose(shim));
}
C
"qemu-$1-static" -L "$sysroot" -E "LD_PRELOAD=$tmp/pengudroid-bionic/libc.so" \
    -E "LD_LIBRARY_PATH=$tmp" ./check
