// Exercise the real guest libui.so GraphicBuffer lifetime against the hosted
// allocator/mapper under the guest shim preload (QEMU or a signed package).
//
// `~GraphicBuffer` of every buffer allocated by `initWithSize` (wrap byte 2)
// calls `GraphicBufferAllocator::free` on `Singleton<GraphicBufferAllocator>::
// sInstance`. API-37 ARM32 libui stores the constructor's *return value* as
// that singleton, so the hosted constructor must return `this`. This is the
// release-72 `CodecLooper` crash site.
//
// usage: check-graphic-buffer-singleton [LIBUI_DIRECTORY]
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// Offsets are read from the pinned libui's own code: `~GraphicBuffer` loads
// the handle from +0x44 and the wrap byte from +0x68.
#define GB_HANDLE 0x44
#define GB_WRAP 0x68
// Larger than any field this probe touches (ARM32 `operator delete` is called
// with 0x6f8); the guest never destroys the object itself here.
#define GB_STORAGE 4096

struct native_handle_view {
    int version;
    int num_fds;
    int num_ints;
    int data[8];
};

// 32-bit libc++ short string: {size << 1, characters}. std::string has a
// non-trivial copy constructor, so it is passed by invisible reference: the
// stack slot carries the address of a caller-made temporary, not the bytes.
struct pd_string {
    unsigned char raw[12];
};

typedef void *(*ctor_fn)(void *);
typedef void *(*dtor_fn)(void *);
typedef int (*init_with_size_fn)(void *, uint32_t, uint32_t, int, uint32_t, uint64_t, const struct pd_string *);
typedef int (*init_with_handle_fn)(void *, const void *, int, uint32_t, uint32_t, int, uint32_t, uint64_t, uint32_t);
typedef int (*free_handle_fn)(void *);
typedef bool (*has_instance_fn)(void);

static int failures;

static void expect(int condition, const char *what) {
    if (!condition) {
        fprintf(stderr, "FAIL: %s\n", what);
        failures++;
    } else {
        printf("ok: %s\n", what);
    }
    fflush(stdout);
}

static int fd_open(int fd) {
    errno = 0;
    return fcntl(fd, F_GETFD) >= 0;
}

static struct pd_string short_string(const char *text) {
    struct pd_string value;
    memset(&value, 0, sizeof(value));
    size_t length = strlen(text);
    if (length > 10) abort();
    value.raw[0] = (unsigned char)(length << 1);
    memcpy(value.raw + 1, text, length);
    return value;
}

static struct native_handle_view *handle_of(void *buffer) {
    return *(struct native_handle_view **)((char *)buffer + GB_HANDLE);
}

static unsigned char wrap_of(void *buffer) {
    return ((unsigned char *)buffer)[GB_WRAP];
}

int main(int argc, char **argv) {
    if (argc > 2) return 2;
    if (argc == 2) {
        char path[4096];
        snprintf(path, sizeof(path), "%s/libui.so", argv[1]);
        if (!dlopen(path, RTLD_NOW | RTLD_LOCAL)) {
            fprintf(stderr, "libui dlopen: %s\n", dlerror());
            return 3;
        }
    } else if (!dlopen("libui.so", RTLD_NOW | RTLD_LOCAL)) {
        fprintf(stderr, "libui dlopen: %s\n", dlerror());
        return 3;
    }
    void *libui = dlopen("libui.so", RTLD_NOW | RTLD_LOCAL);
    if (!libui) return 3;
#define SYM(type, variable, symbol) type variable = (type)dlsym(libui, #symbol);
    SYM(ctor_fn, graphic_buffer_ctor, _ZN7android13GraphicBufferC1Ev)
    SYM(dtor_fn, graphic_buffer_dtor, _ZN7android13GraphicBufferD2Ev)
    SYM(init_with_size_fn, init_with_size,
        _ZN7android13GraphicBuffer12initWithSizeEjjijyNSt3__112basic_stringIcNS1_11char_traitsIcEENS1_9allocatorIcEEEE)
    SYM(init_with_handle_fn, init_with_handle,
        _ZN7android13GraphicBuffer14initWithHandleEPK13native_handleNS0_16HandleWrapMethodEjjijyj)
    SYM(free_handle_fn, free_handle, _ZN7android13GraphicBuffer11free_handleEv)
    SYM(has_instance_fn, allocator_has_instance, _ZN7android9SingletonINS_22GraphicBufferAllocatorEE11hasInstanceEv)
    SYM(has_instance_fn, mapper_has_instance, _ZN7android9SingletonINS_19GraphicBufferMapperEE11hasInstanceEv)
#undef SYM
    if (!graphic_buffer_ctor || !graphic_buffer_dtor || !init_with_size || !init_with_handle ||
        !free_handle || !allocator_has_instance || !mapper_has_instance) {
        fprintf(stderr, "missing libui GraphicBuffer symbol\n");
        return 4;
    }
    void **allocator_instance = dlsym(libui, "_ZN7android9SingletonINS_22GraphicBufferAllocatorEE9sInstanceE");
    void **mapper_instance = dlsym(libui, "_ZN7android9SingletonINS_19GraphicBufferMapperEE9sInstanceE");
    if (!allocator_instance || !mapper_instance) return 4;

    void *owner = aligned_alloc(16, GB_STORAGE);
    void *donor = aligned_alloc(16, GB_STORAGE);
    void *importer = aligned_alloc(16, GB_STORAGE);
    void *consumer = aligned_alloc(16, GB_STORAGE);
    if (!owner || !donor || !importer || !consumer) return 5;
    memset(owner, 0, GB_STORAGE);
    memset(donor, 0, GB_STORAGE);
    memset(importer, 0, GB_STORAGE);
    memset(consumer, 0, GB_STORAGE);

    // Real constructors of this build return `this`; that is the contract the
    // hosted shim constructors are held to by the singleton.
    expect(graphic_buffer_ctor(owner) == owner, "GraphicBuffer() returns this (owner)");
    expect(graphic_buffer_ctor(donor) == donor, "GraphicBuffer() returns this (donor)");
    expect(graphic_buffer_ctor(importer) == importer, "GraphicBuffer() returns this (importer)");
    expect(graphic_buffer_ctor(consumer) == consumer, "GraphicBuffer() returns this (consumer)");
    expect(*allocator_instance == NULL, "allocator singleton not created yet");
    expect(mapper_has_instance() && !allocator_has_instance(), "only the mapper singleton exists after construction");
    expect(wrap_of(consumer) == 2 && handle_of(consumer) == NULL, "default construction: wrap byte 2, no handle");

    struct pd_string requestor = short_string("pd");
    int status = init_with_size(owner, 320, 135, 1, 1, 0, &requestor);
    expect(status == 0, "initWithSize through the hosted allocator");
    struct native_handle_view *owned = handle_of(owner);
    expect(owned && owned->version == 12 && owned->num_fds == 1, "owned handle produced by the shim");
    int owned_fd = owned ? owned->data[0] : -1;
    expect(owned_fd >= 0 && fd_open(owned_fd), "owned handle descriptor is open");
    expect(allocator_has_instance(), "allocation creates the allocator singleton");
    // Values only: with a constructor that returns nothing these are whatever
    // r0 held (0x80000000 on `.50` and under the release-72 shim).
    printf("singletons: mapper=%p allocator=%p\n", *mapper_instance, *allocator_instance);
    fflush(stdout);

    // Every buffer allocated by initWithSize keeps the default wrap byte 2:
    // its destruction releases the handle through GraphicBufferAllocator::free
    // on the stored singleton. This is the release-72 CodecLooper crash site.
    expect(wrap_of(owner) == 2, "initWithSize keeps wrap byte 2 (allocator-owned handle)");
    expect(graphic_buffer_dtor(owner) == owner, "~GraphicBuffer(owner) returns this");
    void *instance = *allocator_instance;
    printf("allocator singleton after=%p words=%zu,%zu\n", instance,
           instance ? ((uintptr_t *)instance)[0] : 0, instance ? ((uintptr_t *)instance)[1] : 0);
    fflush(stdout);
    expect(instance && ((uintptr_t *)instance)[0] == 0 && ((uintptr_t *)instance)[1] == 0,
           "allocator singleton is the hosted two-null-word object");
    expect(((uintptr_t *)*mapper_instance)[0] == 0 && ((uintptr_t *)*mapper_instance)[1] == 0,
           "mapper singleton is the hosted two-null-word object");
    expect(!fd_open(owned_fd), "allocated handle closed by ~GraphicBuffer");
    expect(handle_of(owner) == NULL, "owner handle cleared");
    expect(allocator_has_instance(), "allocator singleton hasInstance");

    // The same release through free_handle, on a second allocated buffer.
    expect(init_with_size(donor, 320, 135, 1, 1, 0, &requestor) == 0, "second initWithSize (donor)");
    int donor_fd = handle_of(donor)->data[0];
    expect(donor_fd >= 0 && fd_open(donor_fd), "donor handle descriptor is open");
    expect(free_handle(donor) == 0 && !fd_open(donor_fd), "free_handle closes an allocator-owned handle");
    expect(*allocator_instance == instance, "allocator singleton reused");

    // CLONE_HANDLE: libui imports a copy, closes and deletes the handle it was
    // given, and later releases the copy through the mapper instead.
    expect(init_with_size(importer, 320, 135, 1, 1, 0, &requestor) == 0, "third initWithSize (importer)");
    int stride = *(int *)((char *)importer + 16);
    struct native_handle_view *given = handle_of(importer);
    int given_fd = given->data[0];
    status = init_with_handle(consumer, given, 2, 320, 135, 1, 1, 0, (uint32_t)stride);
    expect(status == 0, "initWithHandle(CLONE_HANDLE) through the hosted mapper");
    struct native_handle_view *copy = handle_of(consumer);
    int copy_fd = copy ? copy->data[0] : -1;
    expect(copy && copy != given && copy_fd >= 0 && copy_fd != given_fd && fd_open(copy_fd),
           "consumer owns a separate open copy");
    expect(!fd_open(given_fd), "CLONE_HANDLE closed the given handle");
    expect(wrap_of(consumer) == 1, "imported copy is freed through the mapper (wrap byte 1)");
    expect(handle_of(importer) == given && wrap_of(importer) == 2, "importer still references the deleted handle");
    // The importer must not release the handle it handed over.
    *(void **)((char *)importer + GB_HANDLE) = NULL;
    expect(free_handle(consumer) == 0 && !fd_open(copy_fd), "free_handle closes the imported copy");
    expect(handle_of(consumer) == NULL, "consumer handle cleared");
    expect(graphic_buffer_dtor(consumer) == consumer, "~GraphicBuffer(consumer) returns this");
    expect(graphic_buffer_dtor(donor) == donor, "~GraphicBuffer(donor) returns this");
    expect(graphic_buffer_dtor(importer) == importer, "~GraphicBuffer(importer) returns this");

    printf("%s\n", failures ? "GraphicBuffer singleton check FAILED" : "GraphicBuffer singleton check passed");
    return failures ? 1 : 0;
}
