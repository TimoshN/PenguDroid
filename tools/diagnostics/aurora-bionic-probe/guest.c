// Android NDK PIE. No property writes, hook libraries, or Android services.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>
#include <sys/system_properties.h>

int main(int argc, char **argv)
{
    setbuf(stdout, NULL);
    Dl_info info;
    if (!dladdr((void *)__system_property_get, &info) || !info.dli_fname)
        return 2;
    printf("guest: bits=%zu property_reader=%s\n", 8 * sizeof(void *), info.dli_fname);
    const char *names[] = {"ro.build.version.sdk", "ro.product.cpu.abilist32",
                           "ro.product.cpu.abilist64", "ro.dalvik.vm.native.bridge"};
    for (unsigned i = 0; i < sizeof(names) / sizeof(*names); ++i) {
        char value[PROP_VALUE_MAX] = {0};
        int n = __system_property_get(names[i], value);
        printf("guest: %s=%s\n", names[i], n > 0 ? value : "(empty)");
    }
    // Check symbol availability only. Do not initialize a VM or mix runtimes.
    if (argc == 2 && !strcmp(argv[1], "--platform-art")) {
        void *art = dlopen("libart.so", RTLD_NOW | RTLD_LOCAL);
        if (!art) {
            printf("guest: libart.so lookup: %s\n", dlerror());
            // API 29 ART is part of the runtime APEX, not a public NDK
            // soname. The device linker still enforces its namespace rules.
#ifdef __LP64__
            const char *path = "/apex/com.android.runtime/lib64/libart.so";
#else
            const char *path = "/apex/com.android.runtime/lib/libart.so";
#endif
            art = dlopen(path, RTLD_NOW | RTLD_LOCAL);
        }
        if (!art) {
            printf("guest: runtime APEX ART unavailable: %s\n", dlerror());
        } else {
            void *create = dlsym(art, "JNI_CreateJavaVM");
            if (create && dladdr(create, &info) && info.dli_fname)
                printf("guest: JNI_CreateJavaVM in %s\n", info.dli_fname);
            else
                puts("guest: JNI_CreateJavaVM not found");
        }
    }
    return 0;
}
