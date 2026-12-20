// ARM64: run with the packaged pengudroid-bionic/libc.so in LD_PRELOAD
// and its directory (or the application's compat directory) in LD_LIBRARY_PATH.
#define _GNU_SOURCE
#include <assert.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

static void *forward(void *provider, const char *name) {
    void *guest = dlvsym(provider, name, "LIBC");
    void *host = dlvsym(RTLD_DEFAULT, name, "GLIBC_2.17");
    Dl_info info;
    assert(guest && host && guest != host);
    assert(dladdr(guest, &info) && info.dli_fname);
    const char *leaf = strrchr(info.dli_fname, '/');
    assert(leaf && !strcmp(leaf, "/libc.so"));
    return guest;
}

int main(int argc, char **argv) {
    assert(argc > 0);
    void *provider = dlopen("libpengudroid_shim.so", RTLD_NOW | RTLD_NOLOAD);
    assert(provider && dlopen("libc.so", RTLD_NOW) == provider);
    __typeof__(&read) guest_read = forward(provider, "read");
    __typeof__(&close) guest_close = forward(provider, "close");
    __typeof__(&lseek) guest_lseek = forward(provider, "lseek");
    __typeof__(&malloc) guest_malloc = forward(provider, "malloc");
    __typeof__(&free) guest_free = forward(provider, "free");
    __typeof__(&munmap) guest_munmap = forward(provider, "munmap");
    __typeof__(&mprotect) guest_mprotect = forward(provider, "mprotect");
    __typeof__(&strstr) guest_strstr = forward(provider, "strstr");

    int fd = open(argv[0], O_RDONLY);
    char *buf = guest_malloc(8);
    assert(fd >= 0 && buf);
    assert(guest_lseek(fd, 1, SEEK_SET) == 1 && guest_read(fd, buf, 3) == 3);
    buf[3] = 0;
    assert(guest_strstr(buf, "LF") == buf + 1);
    assert(guest_close(fd) == 0);
    assert(guest_read(-1, buf, 1) == -1 && errno == EBADF);
    free(buf);
    guest_free(malloc(32));

    size_t size = (size_t)sysconf(_SC_PAGESIZE);
    void *page = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(page != MAP_FAILED);
    assert(guest_mprotect(page, size, PROT_READ) == 0);
    assert(guest_munmap(page, size) == 0);
    return 0;
}
