// ARM native/QEMU probe: argv[1] is the host graphics shim, under guest preload.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdint.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    int fd = memfd_create("video-fstat-preload", 1);
    if (fd < 0 || ftruncate(fd, 320 * 135 * 4)) return 3;
    void *host = dlopen("libc.so.6", RTLD_NOW | RTLD_LOCAL);
    int (*native)(int, void *) = host ? dlsym(host, "fstat") : NULL;
    int (*guest)(int, void *) = dlsym(RTLD_DEFAULT, "fstat");
    if (!native || !guest) return 4;
    unsigned char a[192], b[192];
    memset(a, 0xCC, sizeof(a)); memset(b, 0xCC, sizeof(b));
    if (native(fd, a) || guest(fd, b)) return 5;
    if (sizeof(void *) == 4) {
        if (sizeof(struct stat) != 88 || memcmp(a + 88, b + 88, 16) == 0) return 6;
        puts("global Bionic fstat differs beyond native 88-byte buffer (guarded)");
    }
    void *graphics = dlopen(argv[1], RTLD_NOW | RTLD_GLOBAL);
    if (!graphics) { fprintf(stderr, "graphics dlopen: %s\n", dlerror()); return 7; }
    int (*check)(int, uint64_t) = dlsym(graphics, "__pengudroid_check_native_fd_stat");
    if (!check) return 8;
    if (check(fd, 320 * 135 * 4) || !check(fd, 1) || !check(-1, 0)) return 9;
    close(fd);
    puts("graphics native fstat regression passed under guest preload");
    return 0;
}
