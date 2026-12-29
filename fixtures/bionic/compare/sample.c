// The same Android-built DSO runs in both guests. No app or ART required.
#define _GNU_SOURCE
#include <android/api-level.h>
#include <dlfcn.h>
#include <link.h>
#include <fcntl.h>
#include <unistd.h>
#include <sys/system_properties.h>

static int initialized;

__attribute__((constructor)) static void init(void) { initialized = 1; }

static int contains_self(struct dl_phdr_info *i, size_t size, void *cookie)
{
    (void)size;
    uintptr_t pc = (uintptr_t)contains_self;
    for (unsigned j = 0; j < i->dlpi_phnum; j++) {
        const ElfW(Phdr) *ph = i->dlpi_phdr + j;
        uintptr_t va = i->dlpi_addr + ph->p_vaddr;
        if (ph->p_type == PT_LOAD && pc >= va && pc - va < ph->p_memsz) {
            ++*(int *)cookie;
            break;
        }
    }
    return 0;
}

// One exported symbol per ordinary public library of the pinned API-37 GSI.
// Deliberately exclude the arm64-only HWASan instrumentation runtime.
static const struct { const char *name, *symbol; } probes[] = {
    {"libandroid.so", "AAssetManager_fromJava"},
    {"libaaudio.so", "AAudio_createStreamBuilder"},
    {"libamidi.so", "AMidiDevice_fromJava"},
    {"libbinder_ndk.so", "AIBinder_ping"},
    {"libc.so", "pthread_gettid_np"},
    {"libcamera2ndk.so", "ACameraManager_create"},
    {"libdl.so", "android_dlopen_ext"},
    {"libEGL.so", "eglGetDisplay"},
    {"libGLESv1_CM.so", "glClear"},
    {"libGLESv2.so", "glClear"},
    {"libGLESv3.so", "glClear"},
    {"libicu.so", "u_getVersion"},
    {"libicui18n.so", "ucal_open_78"},
    {"libicuuc.so", "u_getVersion_78"},
    {"libjnigraphics.so", "AndroidBitmap_getInfo"},
    {"liblog.so", "__android_log_write"},
    {"libmediandk.so", "AMediaCodec_createDecoderByType"},
    {"libm.so", "sqrt"},
    {"libnativehelper.so", "JNI_GetCreatedJavaVMs"},
    {"libnativewindow.so", "ANativeWindow_acquire"},
    {"libneuralnetworks.so", "ANeuralNetworks_getDeviceCount"},
    {"libOpenMAXAL.so", "xaCreateEngine"},
    {"libOpenSLES.so", "slCreateEngine"},
    {"libRS.so", "rsAllocationCreateTyped"},
    {"libstdc++.so", "__cxa_guard_acquire"},
    {"libsync.so", "sync_wait"},
    {"libvulkan.so", "vkCreateInstance"},
    {"libwebviewchromium_plat_support.so", "JNI_OnLoad"},
    {"libz.so", "inflate"},
};

// Classify in-memory PT_DYNAMIC pointers on packaged platform providers.
// This is the same check as guest_providers.sh, but Android has no dlinfo.
// Only inspect the fixed platform list, and never write to a mapping.
static const char *providers[] = {
    "libc.so", "libdl.so", "liblog.so", "libm.so", "libandroid.so",
    "libandroid_runtime.so", "libart.so"
};
#define COUNT(a) (sizeof(a) / sizeof((a)[0]))

static int same_name(const char *a, const char *b)
{
    while (*a && *a == *b) { ++a; ++b; }
    return *a == *b;
}

static int file_address(const struct dl_phdr_info *i, uintptr_t va)
{
    for (unsigned j = 0; j < i->dlpi_phnum; ++j) {
        const ElfW(Phdr) *ph = i->dlpi_phdr + j;
        if (ph->p_type == PT_LOAD && va >= ph->p_vaddr && va - ph->p_vaddr < ph->p_filesz)
            return 1;
    }
    return 0;
}

static int relative_pointers(struct dl_phdr_info *i, size_t size, void *cookie)
{
    (void)size;
    const char *name = i->dlpi_name;
    if (!name) return 0;
    for (const char *p = name; *p; ++p)
        if (*p == '/') name = p + 1;
    int *state = cookie;
    for (unsigned n = 0; n < COUNT(providers); ++n) {
        if (!same_name(name, providers[n])) continue;
        if (state[n]) {
            state[n] = -2; // ambiguous: multiple providers with the same basename
            return 0;
        }
        state[n] = -1;
        for (unsigned j = 0; j < i->dlpi_phnum; ++j) {
            const ElfW(Phdr) *ph = i->dlpi_phdr + j;
            if (ph->p_type != PT_DYNAMIC) continue;
            const ElfW(Dyn) *dyn = (const void *)(i->dlpi_addr + ph->p_vaddr);
            unsigned seen = 0;
            for (size_t k = 0; k < ph->p_filesz / sizeof(*dyn); ++k) {
                intptr_t tag = dyn[k].d_tag;
                if (tag == DT_NULL) {
                    if (seen == 7) state[n] = 1;
                    return 0;
                }
                if (tag != DT_GNU_HASH && tag != DT_HASH && tag != DT_STRTAB && tag != DT_SYMTAB)
                    continue;
                if (!file_address(i, dyn[k].d_un.d_ptr)) return 0;
                seen |= tag == DT_STRTAB ? 1 : tag == DT_SYMTAB ? 2 : 4;
            }
        }
    }
    return 0;
}

typedef void (*emit_fn)(const char *, const char *, int);

static int read_jar(int fd)
{
    if (fd < 0) return 0;
    char magic[2];
    int ok = read(fd, magic, 2) == 2 && magic[0] == 'P' && magic[1] == 'K';
    close(fd);
    return ok;
}

// Use a real directory fd different from the working directory. File
// creation and a second lookup must not silently use AT_FDCWD instead.
static int check_dirfd(void)
{
    int dir = open("/scratch", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (dir < 0) return 0;
    int file = openat(dir, "test", O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
    int ok = file >= 0;
    if (file >= 0) close(file);
    file = open("/scratch/test", O_RDONLY | O_CLOEXEC);
    ok = ok && file >= 0;
    if (file >= 0) close(file);
    file = openat(dir, "test", O_RDONLY | O_CLOEXEC);
    ok = ok && file >= 0;
    if (file >= 0) close(file);
    close(dir);
    return ok;
}

int sample(emit_fn emit)
{
    emit("loader", "constructor", initialized);
    int seen = 0;
    dl_iterate_phdr(contains_self, &seen);
    emit("loader", "self_in_phdr", seen);
    Dl_info info;
    emit("loader", "dladdr_self", dladdr((void *)sample, &info) && info.dli_fname);
    emit("api", "device", android_get_device_api_level());
    emit("api", "target", android_get_application_target_sdk_version());

    // An absolute path has the same semantics in open and openat. Test
    // both against real, identical boot JARs, without any /system mount.
    const char *jars[] = {"/system/framework/framework.jar", "/apex/com.android.art/javalib/core-oj.jar"};
    int (*large)(int, const char *, int, ...) = dlsym(RTLD_DEFAULT, "openat64");
    int (*checked)(int, const char *, int) = dlsym(RTLD_DEFAULT, "__openat_2");
    const int flags = O_RDONLY | O_CLOEXEC;
    for (unsigned i = 0; i < COUNT(jars); ++i) {
        emit("open", jars[i], read_jar(open(jars[i], flags)));
        emit("openat", jars[i], read_jar(openat(AT_FDCWD, jars[i], flags)));
        emit("openat64", jars[i], large ? read_jar(large(-1, jars[i], flags)) : -1);
        emit("__openat_2", jars[i], checked ? read_jar(checked(-1, jars[i], flags)) : -1);
    }
    emit("openat", "relative_create", check_dirfd());

    // Presence only, not property values or any device identifiers.
    const char *keys[] = {
        "ro.build.version.sdk", "ro.build.version.release", "ro.product.cpu.abilist",
        "ro.product.cpu.abilist32", "ro.product.cpu.abilist64", "ro.product.cpu.abi",
        "ro.product.cpu.abi2", "ro.build.id", "ro.build.date.utc",
        "ro.build.version.min_supported_target_sdk", "ro.product.first_api_level",
        "ro.sf.lcd_density", "ro.dalvik.vm.native.bridge", "dalvik.vm.heapsize",
        "servicemanager.ready", "hwservicemanager.ready"
    };
    void *libc = dlopen("libc.so", RTLD_NOW);
    if (!libc) return 6;
    int (*get)(const char *, char *) = dlsym(libc, "__system_property_get");
    if (!get) return 7;
    for (unsigned i = 0; i < COUNT(keys); ++i) {
        char value[PROP_VALUE_MAX];
        emit("nonempty", keys[i], get(keys[i], value) > 0);
    }
    for (unsigned i = 0; i < COUNT(probes); ++i) {
        void *h = dlopen(probes[i].name, RTLD_NOW | RTLD_LOCAL);
        emit("ndk", probes[i].name, !h ? 0 : dlsym(h, probes[i].symbol) ? 1 : -1);
        // Keep platform providers loaded until the runner exits. No calls
        // into audio, graphics, hardware services or JNI entry points.
    }
    for (unsigned i = 0; i < COUNT(providers); ++i)
        emit("provider", providers[i], dlopen(providers[i], RTLD_NOW | RTLD_LOCAL) != NULL);
    int state[COUNT(providers)] = {0};
    dl_iterate_phdr(relative_pointers, state);
    for (unsigned i = 0; i < COUNT(providers); ++i)
        emit("relative", providers[i], state[i]);
    return 0;
}
