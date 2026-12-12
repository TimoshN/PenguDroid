// Load-only smoke test. Does not construct a store or start a decoder.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s /path/to/libcodec2_hidl@1.0.so\n", argv[0]);
        return 2;
    }
    void *handle = dlopen(argv[1], RTLD_NOW | RTLD_GLOBAL);
    if (!handle) {
        fprintf(stderr, "dlopen: %s\n", dlerror());
        return 1;
    }
    const char *names[] = {
        "_ZN7android8hardware5media2c24V1_05utils14ComponentStoreC1ERKNSt3__110shared_ptrI16C2ComponentStoreEE",
        "_ZN7android8hardware5media2c24V1_05utils14ComponentStore14listComponentsENSt3__18functionIFvNS3_6StatusERKNS0_8hidl_vecINS3_15IComponentStore15ComponentTraitsEEEEEE"
    };
    for (unsigned i = 0; i != sizeof(names) / sizeof(names[0]); ++i) {
        if (!dlsym(handle, names[i])) {
            fprintf(stderr, "dlsym: %s\n", dlerror());
            return 1;
        }
    }
    puts("Codec2 HIDL adapter loaded with RTLD_NOW; platform C++ exports found");
    // Leave the handle alive until process exit, as the real singleton does.
    return 0;
}
