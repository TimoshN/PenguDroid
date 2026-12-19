/* Regression: stop one thread inside dlopen while another uses guest pthreads. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <unistd.h>

#ifdef LOADER_FIXTURE
/* glibc holds the loader lock while invoking a DSO's constructor. */
extern void fixture_constructor_wait(void);
__attribute__((constructor)) static void fixture_constructor(void) {
    fixture_constructor_wait();
}
#else
static int ready[2], done[2];
static void *module;

/* Called under the loader lock. Time out rather than hanging on regression. */
void fixture_constructor_wait(void) {
    struct pollfd release = { .fd = done[0], .events = POLLIN };
    if (write(ready[1], "1", 1) != 1)
        _exit(1);
    if (poll(&release, 1, 5000) != 1) {
        static const char message[] = "guest pthread call stalled under the loader lock\n";
        (void)write(STDERR_FILENO, message, sizeof(message) - 1);
        _exit(124);
    }
}

static void *load_module(void *path) {
    module = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!module) {
        fprintf(stderr, "dlopen: %s\n", dlerror());
        _exit(1);
    }
    return NULL;
}

#define CHECK(expr, want) do { \
    int got = (expr); \
    if (got != (want)) { \
        fprintf(stderr, "%s => %d (expected %d)\n", #expr, got, (want)); \
        _exit(1); \
    } \
} while (0)

#define GUEST(symbol, ...) \
    int (*symbol)(__VA_ARGS__) = dlsym(RTLD_DEFAULT, "__pengudroid_bionic_" #symbol); \
    if (!symbol) { fprintf(stderr, "missing guest export: %s\n", #symbol); return 1; }

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s /path/to/loader-fixture.so (preload the shim)\n", argv[0]);
        return 2;
    }
    GUEST(pthread_mutex_lock, void *);
    GUEST(pthread_mutex_unlock, void *);
    GUEST(pthread_mutex_destroy, void *);
    GUEST(pthread_cond_timedwait, void *, void *, const struct timespec *);
    GUEST(pthread_cond_signal, void *);
    GUEST(pthread_cond_broadcast, void *);
    GUEST(pthread_cond_destroy, void *);
    CHECK(pipe(ready), 0);
    CHECK(pipe(done), 0);
    pthread_t loader;
    CHECK(pthread_create(&loader, NULL, load_module, argv[1]), 0);
    struct pollfd entered = { .fd = ready[0], .events = POLLIN };
    CHECK(poll(&entered, 1, 5000), 1);

    /* Cold Bionic static objects: even the initialization path must work. */
    _Alignas(8) uint32_t guest_mutex[10] = {0};
    _Alignas(8) uint32_t guest_cond[12] = {0};
    struct timespec expired = {0};
    CHECK(pthread_mutex_lock(guest_mutex), 0);
    CHECK(pthread_cond_timedwait(guest_cond, guest_mutex, &expired), ETIMEDOUT);
    CHECK(pthread_cond_signal(guest_cond), 0);
    CHECK(pthread_cond_broadcast(guest_cond), 0);
    CHECK(pthread_mutex_unlock(guest_mutex), 0);
    CHECK(pthread_cond_destroy(guest_cond), 0);
    CHECK(pthread_mutex_destroy(guest_mutex), 0);
    CHECK(write(done[1], "1", 1), 1);
    CHECK(pthread_join(loader, NULL), 0);
    CHECK(dlclose(module), 0);
    puts("guest pthread calls completed while glibc's loader lock was held");
    return 0;
}
#endif
