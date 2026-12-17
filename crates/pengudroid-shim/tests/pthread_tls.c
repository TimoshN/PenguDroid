// Build twice: an unversioned guest DSO and a glibc host executable.
// Run the latter with the real shim preloaded. See docs/AURORA.md.
#define _GNU_SOURCE
#include <assert.h>
#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

struct api {
    int (*create)(pthread_key_t *, void (*)(void *));
    int (*drop)(pthread_key_t);
    void *(*get)(pthread_key_t);
    int (*set)(pthread_key_t, const void *);
};

#ifdef GUEST
// -nostdlib leaves these imports unversioned, like de-bionic'd Android DSOs.
const struct api guest = {
    pthread_key_create, pthread_key_delete, pthread_getspecific, pthread_setspecific
};
#else
static const struct api *android;
static pthread_key_t guest_key, host_key;
static int guest_data, host_data, calls;

static void cleanup(void *value) {
    assert(value == &guest_data);
    assert(android->get(guest_key) == NULL);
    if (++calls == 1)
        assert(android->set(guest_key, value) == 0);
}

static void *worker(void *unused) {
    assert(android->get(guest_key) == NULL);
    assert(pthread_getspecific(host_key) == NULL);
    assert(pthread_setspecific(host_key, &host_data) == 0);
    assert(android->set(guest_key, &guest_data) == 0);
    assert(android->get(guest_key) == &guest_data);
    assert(pthread_getspecific(host_key) == &host_data);
    return unused;
}

// Optional: run with the prepared Android runtime on LD_LIBRARY_PATH.
// Check the actual guest objects, not just the presence of the four exports.
static void *check_state(const char *soname, const char *self, const char *check) {
    void *lib = dlopen(soname, RTLD_NOW | RTLD_GLOBAL);
    if (!lib) { fprintf(stderr, "%s\n", dlerror()); abort(); }
    void *(*create)(void) = dlsym(lib, self);
    void *(*current)(void) = dlsym(lib, check);
    assert(create && current);
    void *state = create();
    assert(state && current() == state);
    for (unsigned i = 0; i < 256; i++) {
        unsigned key = 0x80000000u | i;
        if (android->get(key) == state) {
            assert(pthread_getspecific(i) != state);
            printf("%s: guest key %#x\n", soname, key);
            return state;
        }
    }
    abort();
}

int main(int argc, char **argv) {
    assert(argc == 3);
    int isolated = atoi(argv[2]);
    int (*probe)(void) = dlsym(RTLD_DEFAULT, "__pengudroid_guest_tls_isolated");
    assert(probe && probe() == isolated);
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (!library) { fprintf(stderr, "%s\n", dlerror()); return 1; }
    android = dlsym(library, "guest");
    assert(android);
    assert(android->create == dlvsym(RTLD_DEFAULT, "pthread_key_create", "LIBC"));
    assert(android->get == dlvsym(RTLD_DEFAULT, "pthread_getspecific", "LIBC"));
    assert(android->set == dlvsym(RTLD_DEFAULT, "pthread_setspecific", "LIBC"));
    assert(android->drop == dlvsym(RTLD_DEFAULT, "pthread_key_delete", "LIBC"));
    assert(pthread_key_create(&host_key, NULL) == 0);
    assert(pthread_setspecific(host_key, &host_data) == 0);
    assert(android->create(&guest_key, cleanup) == 0);
    assert((host_key >> 31) == 0 && (guest_key >> 31) == (unsigned)isolated);
    assert(android->set(guest_key, &guest_data) == 0);
    if (isolated) {
        assert(android->get(host_key) == NULL);
        assert(android->set(host_key, &guest_data) == EINVAL);
        assert(android->drop(host_key) == EINVAL);
        assert(pthread_getspecific(guest_key) == NULL);
    }
    pthread_t thread;
    assert(pthread_create(&thread, NULL, worker, NULL) == 0);
    assert(pthread_join(thread, NULL) == 0);
    assert(calls == 2);
    assert(pthread_getspecific(host_key) == &host_data);
    assert(android->get(guest_key) == &guest_data);
    assert(android->drop(guest_key) == 0);
    assert(android->create(&guest_key, NULL) == 0);
    assert(android->get(guest_key) == NULL);
    assert(android->drop(guest_key) == 0);
    assert(pthread_key_delete(host_key) == 0);
    if (isolated && getenv("TEST_ANDROID_BINDER")) {
        void *hidl = check_state("libhidlbase.so",
            "_ZN7android8hardware14IPCThreadState4selfEv",
            "_ZN7android8hardware14IPCThreadState10selfOrNullEv");
        void *binder = check_state("libbinder.so", "_ZN7android14IPCThreadState4selfEv",
            "_ZN7android14IPCThreadState10selfOrNullEv");
        assert(binder != hidl);
    }
    printf("guest TLS isolated=%d: OK\n", isolated);
}
#endif
