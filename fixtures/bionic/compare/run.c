// Build this minimal supervisor once for glibc and once for Android.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <unistd.h>

static void emit(const char *kind, const char *name, int val)
{
    printf("%s %s %d\n", kind, name, val);
}

int main(void)
{
    setbuf(stdout, NULL);
    void *dl = dlopen("libdl_android.so", RTLD_NOW);
    if (!dl) {
        fprintf(stderr, "libdl_android: %s\n", dlerror());
        return 2;
    }
#ifdef __ANDROID__
    const char *path = "/opt/app/data/lib/libsample.so";
    void (*set_target)(int) = dlsym(dl, "android_set_application_target_sdk_version");
    if (!set_target) return 3;
    set_target(34);
#else
    const char *path = "/prefix/code_cache/apk-libs-comparison/libsample.so";
    _Bool (*set_target)(unsigned) = dlsym(dl, "android_set_application_target_sdk_version");
    if (!set_target || !set_target(34)) return 3;
#endif
    void *h = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!h) {
        fprintf(stderr, "sample: %s\n", dlerror());
        return 4;
    }
    int (*run)(void (*)(const char *, const char *, int)) = dlsym(h, "sample");
    if (!run) return 5;
    _exit(run(emit));
}
