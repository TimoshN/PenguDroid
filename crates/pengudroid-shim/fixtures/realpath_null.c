/* realpath(path, NULL) must allocate the way glibc's realpath@@GLIBC_2.3 does,
   even when dlsym(RTLD_NEXT, "realpath") reaches the compat
   realpath@GLIBC_2.2.5, which only accepts a caller's buffer.

   argv[1] = an existing directory, argv[2] = the same directory spelled with
   a redundant component. The shim is preloaded; PENGUDROID_ROOT names a tree
   whose `system/build.prop` exists. */
#define _GNU_SOURCE
#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int fails;

static void expect(const char *what, const char *got, const char *want) {
    int ok = got != NULL && strcmp(got, want) == 0;
    printf("%-22s %s (got %s, errno %d)\n", what, ok ? "ok" : "MISMATCH",
           got ? got : "(null)", errno);
    if (!ok) fails++;
}

int main(int argc, char **argv) {
    char buffer[PATH_MAX], inside[PATH_MAX];
    char *allocated, *virtual;
    if (argc != 3) return 2;

    errno = 0;
    allocated = realpath(argv[2], NULL);
    expect("allocating form", allocated, argv[1]);
    free(allocated);
    errno = 0;
    expect("caller buffer form", realpath(argv[2], buffer), argv[1]);

    /* A path inside the runtime root: whichever form the result takes, the
       allocating and the buffered call must agree on it. */
    snprintf(inside, sizeof inside, "%s/system/build.prop", argv[1]);
    errno = 0;
    virtual = realpath(inside, NULL);
    errno = 0;
    if (realpath(inside, buffer) == NULL) {
        printf("inside root, buffered: failed with errno %d\n", errno);
        fails++;
    }
    expect("inside root, allocating", virtual, buffer);
    printf("inside root resolves to %s\n", buffer);
    free(virtual);

    puts(fails ? "realpath forms disagree" : "realpath NULL and buffer forms agree");
    return fails ? 1 : 0;
}
