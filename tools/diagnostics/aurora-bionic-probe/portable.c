// Standalone ARM Android NDK PIE. No system APEX or device property service.
#define _GNU_SOURCE
#include <android/api-level.h>
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/system_properties.h>
#include <unistd.h>

static _Thread_local int tls;

static void *worker(void *unused)
{
    (void)unused;
    if (tls != 0 || android_get_device_api_level() != 37)
        return NULL;
    tls = 42;
    return (void *)1;
}

static int origin(void *symbol, const char *expected)
{
    Dl_info info;
    struct stat actual, wanted;
    if (!symbol || !dladdr(symbol, &info) || !info.dli_fname ||
        stat(info.dli_fname, &actual) || stat(expected, &wanted) ||
        actual.st_dev != wanted.st_dev || actual.st_ino != wanted.st_ino)
        return -1;
    printf("guest: mapped=%s\n", info.dli_fname);
    return 0;
}

int main(void)
{
    setbuf(stdout, NULL);
    printf("guest: portable bits=%zu\n", sizeof(void *) * 8);
    if (origin((void *)__system_property_get, "/proc/self/fd/198/libc.so"))
        return 2;
    const char *names[] = {"ro.build.version.sdk", "ro.product.cpu.abilist32",
                           "ro.product.cpu.abilist64", "ro.dalvik.vm.native.bridge"};
    for (unsigned i = 0; i < sizeof(names) / sizeof(*names); ++i) {
        char value[PROP_VALUE_MAX] = {0};
        if (__system_property_get(names[i], value) <= 0)
            return 3;
        printf("guest: %s=%s\n", names[i], value);
    }
    if (android_get_device_api_level() != 37)
        return 4;
    void *lib = dlopen("libm.so", RTLD_NOW | RTLD_LOCAL);
    if (!lib) {
        puts(dlerror());
        return 5;
    }
    double (*fn)(double, double) = dlsym(lib, "pow");
    if (origin((void *)fn, "/proc/self/fd/198/libm.so") || fn(2.0, 3.0) != 8.0)
        return 6;
    dlclose(lib);
    pthread_t thread;
    void *value = NULL;
    tls = 7;
    if (pthread_create(&thread, NULL, worker, NULL) ||
        pthread_join(thread, &value) || !value || tls != 7)
        return 7;
    unsigned char buf[513];
    arc4random_buf(buf, sizeof(buf));
    printf("guest: API 37 %zu-bit Bionic, properties, dlopen, FP and TLS OK\n", sizeof(void *) * 8);
    return 0;
}
