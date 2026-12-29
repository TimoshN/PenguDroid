#pragma once
#include "../art.h"

// app_process owns AndroidRuntime, including its JavaVM, JNI registrations,
// Java thread factory and argv storage. Only the test host is a boot JAR.
static int pd_run_framework(const char *lib, char *linker, char *process, int window)
{
    char cwd[PATH_MAX], data[PATH_MAX + 32], library[PATH_MAX + 32];
    if (pd_prepare_runtime(lib) || !getcwd(cwd, sizeof(cwd)))
        return -1;
    if (mkdir("dalvik-cache", 0700) && errno != EEXIST) return -1;
    snprintf(data, sizeof(data), "ANDROID_DATA=%s", cwd);
    if (snprintf(library, sizeof(library), "-Djava.library.path=%s", lib) >= (int)sizeof(library)) {
        errno = ENAMETOOLONG;
        return -1;
    }
    char locations[8192] = "-Xbootclasspath-locations:";
    const size_t prefix = strlen(locations);
    FILE *f = fopen(PD_BOOT "/boot.locations", "re");
    if (!f) return -1;
    size_t n = fread(locations + prefix, 1, sizeof(locations) - prefix, f);
    int ok = feof(f) && !ferror(f);
    fclose(f);
    const char host[] = ":" PD_BOOT "/framework-host.jar";
    if (!ok || !n || prefix + n + sizeof(host) > sizeof(locations)) {
        errno = EINVAL;
        return -1;
    }
    memcpy(locations + prefix + n, host, sizeof(host));
    char bcp[16384] = "-Xbootclasspath:";
    size_t used = strlen(bcp);
    const char *entry = locations + prefix;
    while (*entry) {
        size_t len = strcspn(entry, ":");
        const char *base = entry + len;
        while (base != entry && base[-1] != '/') --base;
        int written = snprintf(bcp + used, sizeof(bcp) - used, "%s%s/%.*s",
                               entry == locations + prefix ? "" : ":", PD_BOOT,
                               (int)(entry + len - base), base);
        if (written < 0 || (size_t)written >= sizeof(bcp) - used) {
            errno = E2BIG;
            return -1;
        }
        used += written;
        entry += len;
        if (*entry) ++entry;
    }
    char boot_env[sizeof(bcp) + 32];
    snprintf(boot_env, sizeof(boot_env), "BOOTCLASSPATH=%s", bcp + strlen("-Xbootclasspath:"));
    char *env[] = {data, "ANDROID_ROOT=" PD_BOOT, "ANDROID_ART_ROOT=" PD_DATA,
                   "ANDROID_RUNTIME_ROOT=" PD_DATA, "ANDROID_I18N_ROOT=" PD_BOOT,
                   "ANDROID_TZDATA_ROOT=" PD_BOOT, boot_env,
#ifndef PD_TEST_QEMU
                   "LD_PRELOAD=libpdplatform.so",
#endif
                   window ? "PD_PROBE_WINDOW=1" : NULL, NULL};
    char *args[] = {
#ifdef PD_TEST_QEMU
        "/qemu", "-E", "LD_PRELOAD=libpdplatform.so",
#endif
        linker, process, "-Xcheck:jni", "-Xint", "-Xusejit:false", "-Xms48m", "-Xmx192m",
        "-Ximage:" PD_BOOT "/boot.art", bcp, locations, library, PD_DATA,
        "FrameworkMain", NULL
    };
    return execve(args[0], args, env);
}
