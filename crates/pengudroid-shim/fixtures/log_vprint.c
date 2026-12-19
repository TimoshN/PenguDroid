/* Run with the shim preloaded. Exercise the platform's real C va_list ABI. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>

static int (*log_vprint)(int, const char *, const char *, va_list);

static void check(const char *fmt, ...) {
    char expected[128];
    va_list ap;
    va_start(ap, fmt);
    int first = log_vprint(6, "VPrintFixture", fmt, ap);
    int second = log_vprint(6, "VPrintFixture", fmt, ap);
    int length = vsnprintf(expected, sizeof expected, fmt, ap);
    va_end(ap);
    if (length < 0 || first != length || second != length) {
        fprintf(stderr, "vprint result: %d / %d, expected %d\n", first, second, length);
        exit(1);
    }
}

int main(void) {
    log_vprint = dlsym(RTLD_DEFAULT, "__android_log_vprint");
    if (!log_vprint) {
        fputs("missing __android_log_vprint export\n", stderr);
        return 2;
    }
    check("integer=%d string=%s double=%.2f tail=%lld", -37, "hello", 1.25, 9876543210LL);
    return 0;
}
