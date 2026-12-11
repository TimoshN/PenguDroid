/* No-GDB diagnostic for the specific Dialog-S StreamCamera plugin.
 * Compile with its sibling .S; load only in a private test daemon.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <link.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define ITEM_ACQUIRE "_ZN6Aurora12StreamCamera22DroidGraphicBufferPool4Item7acquireEi"

static _Atomic(uintptr_t) verified_base;
static _Atomic(void *) original;

static void log_message(const char *message)
{
    ssize_t ignored = write(STDERR_FILENO, message, strlen(message));
    (void)ignored;
}

static int find_build_id(struct dl_phdr_info *info, size_t size, void *data)
{
    (void)size;
    if (info->dlpi_addr != *(uintptr_t *)data)
        return 0;
    static const unsigned char expected[] = {
        0x95, 0x1b, 0xc3, 0x0b, 0xed, 0xb9, 0x9c, 0xf3, 0x36, 0x1f,
        0x94, 0x74, 0x3f, 0x16, 0x46, 0x0f, 0x11, 0xe3, 0x5d, 0x7c,
    };
    for (unsigned i = 0; i < info->dlpi_phnum; ++i) {
        const ElfW(Phdr) *ph = &info->dlpi_phdr[i];
        if (ph->p_type != PT_NOTE)
            continue;
        const unsigned char *p = (void *)(info->dlpi_addr + ph->p_vaddr);
        size_t left = ph->p_memsz;
        while (left >= sizeof(ElfW(Nhdr))) {
            ElfW(Nhdr) nh;
            memcpy(&nh, p, sizeof(nh));
            p += sizeof(nh);
            left -= sizeof(nh);
            size_t name = ((size_t)nh.n_namesz + 3) & ~(size_t)3;
            size_t desc = ((size_t)nh.n_descsz + 3) & ~(size_t)3;
            if (name > left || desc > left - name)
                break;
            if (nh.n_type == NT_GNU_BUILD_ID && nh.n_namesz == 4 &&
                nh.n_descsz == sizeof(expected) && !memcmp(p, "GNU", 4) &&
                !memcmp(p + name, expected, sizeof(expected)))
                return 1;
            p += name + desc;
            left -= name + desc;
        }
    }
    return 0;
}

static void *resolve_original(const void *caller)
{
    Dl_info info;
    void *fn = NULL;
    if (dladdr(caller, &info)) {
        void *handle = dlopen(info.dli_fname, RTLD_NOLOAD | RTLD_LAZY);
        if (handle) {
            fn = dlsym(handle, ITEM_ACQUIRE);
            dlclose(handle);
        }
    }
    if (!fn)
        fn = dlsym(RTLD_NEXT, ITEM_ACQUIRE);
    if (!fn) {
        log_message("POOL_GUARD could not resolve original\n");
        _exit(125);
    }
    if (dladdr(fn, &info)) {
        uintptr_t base = (uintptr_t)info.dli_fbase;
        if ((uintptr_t)fn - base == 0x33754 && dl_iterate_phdr(find_build_id, &base) == 1) {
            atomic_store(&verified_base, base);
            log_message("POOL_GUARD verified Dialog-S plugin\n");
        }
    }
    atomic_store(&original, fn);
    return fn;
}

__attribute__((visibility("hidden")))
void *pool_guard_target(const void *item, const void *input, const void *caller)
{
    void *fn = atomic_load(&original);
    if (!fn)
        fn = resolve_original(caller);
    uintptr_t base = atomic_load(&verified_base);
    /* 0x33940 is the return PC from Pool::acquire's call to Item::acquire.
     * Compare identities BEFORE creating a wrapper that would own a release.
     * An empty result takes the existing decoder bind-and-retry branch. */
    if (base && (uintptr_t)caller == base + 0x33940) {
        const void *bound;
        memcpy(&bound, (const char *)item + 32, sizeof(bound));
        if (bound != input) {
            log_message("POOL_GUARD rejected wrong pool item\n");
            return NULL;
        }
    }
    return fn;
}
