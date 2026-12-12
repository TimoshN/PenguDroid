// Load-only smoke test. Does not construct a store or start a decoder.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>

int main(int argc, char **argv) {
    if (argc != 2 && argc != 4) {
        fprintf(stderr, "usage: %s /path/to/libcodec2_hidl@1.0.so [create-probe.so component-name]\n", argv[0]);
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
    if (argc == 4) {
        void *probe = dlopen(argv[2], RTLD_NOW | RTLD_GLOBAL);
        if (!probe) {
            fprintf(stderr, "probe dlopen: %s\n", dlerror());
            return 1;
        }
        int (*run)(const char *) = dlsym(probe, "pengudroid_check_codec2_create");
        if (!run) {
            fprintf(stderr, "probe dlsym: %s\n", dlerror());
            return 1;
        }
        int result = 0;
        if (getenv("PENGUDROID_CODEC2_PROBE_SERVICE")) {
            int (*check_service)(void) = dlsym(RTLD_DEFAULT, "__pengudroid_check_codec2_service");
            result = check_service ? check_service() : 44;
            fprintf(stdout, "real service probe result=%d\n", result);
        }
        if (result == 0) result = run(argv[3]);
        fprintf(stdout, "creation probe result=%d\n", result);
        fflush(NULL);
        // AOSP InputBufferManager owns a process-lifetime joinable thread;
        // running its static std::thread destructor would terminate at exit.
        // The probe explicitly releases component objects before returning.
        // Do not mistake singleton teardown for component start/release.
        _Exit(result);
    }
    return 0;
}
