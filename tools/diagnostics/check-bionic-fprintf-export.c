// SPDX-License-Identifier: Apache-2.0
// Build for an LP64 glibc target: cc -o check-fprintf check-bionic-fprintf-export.c -ldl
// Run with LD_PRELOAD=/path/to/libpengudroid_shim.so ./check-fprintf
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

typedef int (*fprintf_fn)(void *, const char *, ...);

int main(void)
{
    const unsigned char *sf = dlsym(RTLD_DEFAULT, "__sF");
    void *symbol = dlvsym(RTLD_DEFAULT, "fprintf", "LIBC");
    if (!sf || !symbol || symbol != dlsym(RTLD_DEFAULT, "fprintf")) {
        fputs("missing default fprintf@@LIBC export or Bionic __sF\n", stderr);
        return 1;
    }

    const char expected[] = "guest:42:1.25:bionic\n";
    char actual[sizeof(expected)];
    int channel[2];
    int saved = dup(STDERR_FILENO);
    if (saved < 0 || pipe(channel) < 0 || dup2(channel[1], STDERR_FILENO) < 0) {
        perror("redirect stderr");
        return 1;
    }
    close(channel[1]);

    // LP64 Bionic stderr points at the third 152-byte FILE in __sF.
    fprintf_fn guest_fprintf = (fprintf_fn)symbol;
    int n = guest_fprintf((void *)(sf + 2 * 152), "guest:%lld:%.2f:%s\n", 42LL, 1.25, "bionic");
    int flushed = fflush(stderr);
    if (dup2(saved, STDERR_FILENO) < 0) {
        return 1;
    }
    close(saved);
    ssize_t count = read(channel[0], actual, sizeof(actual));
    close(channel[0]);
    if (n != (int)sizeof(expected) - 1 || flushed != 0 || count != n || memcmp(actual, expected, n) != 0) {
        fputs("incorrect formatted output from Bionic stderr\n", stderr);
        return 1;
    }
    puts("PASS: fprintf@@LIBC translates Bionic stderr and preserves variadic arguments");
    return 0;
}
