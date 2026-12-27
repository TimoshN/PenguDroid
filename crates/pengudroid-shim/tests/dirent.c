// Build for the target glibc (without _FILE_OFFSET_BITS=64), run with
// LD_PRELOAD=.../libpengudroid_shim.so ./dirent DIR EXISTING_ENTRY_NAME
// The host and Android views must both find the same file after reopening DIR.
#define _GNU_SOURCE
#include <assert.h>
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>

// Bionic dirent and dirent64 both have this layout, even on ARMv7.
_Static_assert(offsetof(struct dirent64, d_name) == 19, "Android d_name");
_Static_assert(offsetof(struct dirent64, d_type) == 18, "Android d_type");

int main(int argc, char **argv) {
    assert(argc == 3);
    // Like a de-bionic'd DSO, resolve the unversioned guest symbol. The
    // direct call below is a normal GLIBC_* import and must not be interposed.
    struct dirent64 *(*next)(DIR *) = dlsym(RTLD_DEFAULT, "readdir");
    int (*next_r)(DIR *, struct dirent64 *, struct dirent64 **) = dlsym(RTLD_DEFAULT, "readdir_r");
    assert(next && next_r);
#ifdef __arm__
    assert(next == dlvsym(RTLD_DEFAULT, "readdir", "LIBC"));
    assert(next_r == dlvsym(RTLD_DEFAULT, "readdir_r", "LIBC"));
    assert(readdir == dlvsym(RTLD_DEFAULT, "readdir", "GLIBC_2.4"));
#endif
    DIR *dir = opendir(argv[1]);
    assert(dir);
    int host = 0, guest = 0, guest_r = 0;
    struct dirent *entry;
    errno = 0;
    while ((entry = readdir(dir))) {
        if (!strcmp(entry->d_name, argv[2])) ++host;
    }
    // ext4 can supply offsets that aren't representable by glibc's narrow
    // API. This is allowed for the host, never for the Android reader.
    int overflow = sizeof(entry->d_off) == 4 && errno == EOVERFLOW;
    assert(!errno || overflow);
    assert(!closedir(dir));
    dir = opendir(argv[1]);
    assert(dir);
    for (;;) {
        errno = 0;
        struct dirent64 *e = next(dir);
        if (!e) {
            assert(!errno);
            break;
        }
        if (e->d_reclen >= offsetof(struct dirent64, d_name) + strlen(argv[2]) + 1 &&
            !strcmp(e->d_name, argv[2])) ++guest;
    }
    rewinddir(dir);
    for (;;) {
        struct dirent64 buf = {0}, *e;
        assert(!next_r(dir, &buf, &e));
        if (!e) break;
        assert(e == &buf);
        if (!strcmp(e->d_name, argv[2])) ++guest_r;
    }
    assert(!closedir(dir));
    printf("d_name offsets host=%zu guest=%zu; matches host=%d guest=%d guest_r=%d\n",
           offsetof(struct dirent, d_name), offsetof(struct dirent64, d_name), host, guest, guest_r);
    return (host == 1 || overflow) && guest == 1 && guest_r == 1 ? 0 : 1;
}
