// PD_DATA must be an absolute path in the signed installation tree.
#pragma once
#include "launch.h"
#include <limits.h>
#include <string.h>

#define PD_BOOT PD_DATA "/boot"
#define PD_BCP PD_BOOT "/core-oj.jar:" PD_BOOT "/core-libart.jar:" PD_BOOT "/okhttp.jar:" \
               PD_BOOT "/bouncycastle.jar:" PD_BOOT "/apache-xml.jar:" PD_BOOT "/conscrypt.jar:" \
               PD_BOOT "/core-icu4j.jar"

// No inherited CLASSPATH, LD_LIBRARY_PATH or device environment. Run in
// a private writable directory belonging to this application.
static int pd_run_core_dex(const char *lib, char *linker, char *vm, char *class_name)
{
    char cwd[PATH_MAX], data[PATH_MAX + 32], library[PATH_MAX + 32];
    if (pd_prepare_runtime(lib) || !getcwd(cwd, sizeof(cwd)))
        return -1;
    if (mkdir("dalvik-cache", 0700) && errno != EEXIST)
        return -1;
    snprintf(data, sizeof(data), "ANDROID_DATA=%s", cwd);
    if (snprintf(library, sizeof(library), "-Djava.library.path=%s", lib) >= (int)sizeof(library)) {
        errno = ENAMETOOLONG;
        return -1;
    }
    char *env[] = {data, "ANDROID_ROOT=" PD_BOOT, "ANDROID_ART_ROOT=" PD_DATA,
                   "ANDROID_RUNTIME_ROOT=" PD_DATA, "ANDROID_I18N_ROOT=" PD_BOOT,
                   "ANDROID_TZDATA_ROOT=" PD_BOOT, "BOOTCLASSPATH=" PD_BCP, NULL};
    char *args[] = {
#ifdef PD_TEST_QEMU
        "/qemu", "-strace",
#endif
        linker, vm, "-Xcheck:jni", "-Xint", "-Xmx128m", "-Ximage:" PD_BOOT "/boot.art", "-Xbootclasspath:" PD_BCP,
        library, "-cp", PD_BOOT "/classes.dex", class_name, NULL
    };
    return execve(args[0], args, env);
}
