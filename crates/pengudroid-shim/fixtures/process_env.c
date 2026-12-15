#define _GNU_SOURCE
#include <assert.h>
#include <dlfcn.h>
#include <errno.h>
#include <link.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define KEYS 1600
#define READERS 4

static atomic_int finished;
static pthread_barrier_t start;

static void *read_env(void *unused) {
    (void)unused;
    pthread_barrier_wait(&start);
    while (!atomic_load_explicit(&finished, memory_order_relaxed)) {
        assert(!getenv("PD_ENV_TEST_MISSING"));
        assert(!secure_getenv("PD_ENV_TEST_MISSING"));
    }
    return NULL;
}

static void make_key(char *key, int i) {
    snprintf(key, 32, "PD_ENV_TEST_%04d", i);
}

int main(void) {
    // Verify that this probe actually calls the preload interposers.
    const char *names[] = {"getenv", "secure_getenv", "setenv", "putenv", "unsetenv", "clearenv"};
    for (size_t i = 0; i < sizeof(names) / sizeof(*names); ++i) {
        Dl_info info;
        assert(dladdr(dlsym(RTLD_DEFAULT, names[i]), &info));
        assert(strstr(info.dli_fname, "libpengudroid_shim.so"));
    }

    char entry[] = "PD_ENV_TEST_ENTRY=one";
    assert(!putenv(entry));
    assert(!setenv("PD_ENV_TEST_ENTRY", "other", 0));
    assert(!strcmp(getenv("PD_ENV_TEST_ENTRY"), "one"));
    // A second glibc (as used by Hybris) must not retain the guest's pointer
    // array or the mutable string passed to putenv.
    void *host = dlmopen(LM_ID_NEWLM, "libc.so.6", RTLD_NOW | RTLD_LOCAL);
    assert(host);
    char ***host_environ = dlsym(host, "__environ");
    char **(*copy_environ)(void) = dlsym(RTLD_DEFAULT, "__pengudroid_copy_environ");
    char *(*host_getenv)(const char *) = dlsym(host, "getenv");
    assert(host_environ && copy_environ && host_getenv);
    *host_environ = copy_environ();
    memcpy(strchr(entry, '=') + 1, "two", 3);
    assert(!strcmp(secure_getenv("PD_ENV_TEST_ENTRY"), "two"));
    assert(!strcmp(host_getenv("PD_ENV_TEST_ENTRY"), "one"));
    assert(!unsetenv("PD_ENV_TEST_ENTRY"));
    assert(!getenv("PD_ENV_TEST_ENTRY"));
    assert(setenv("", "invalid", 1) == -1 && errno == EINVAL);

    pthread_t threads[READERS];
    assert(!pthread_barrier_init(&start, NULL, READERS + 1));
    for (size_t i = 0; i < READERS; ++i)
        assert(!pthread_create(&threads[i], NULL, read_env, NULL));
    pthread_barrier_wait(&start);
    for (int pass = 0; pass < 3; ++pass) {
        assert(!clearenv());
        for (int i = 0; i < KEYS; ++i) {
            char key[32];
            make_key(key, i);
            assert(!setenv(key, "value", 1));
        }
        assert(!strcmp(getenv("PD_ENV_TEST_0000"), "value"));
    }
    atomic_store_explicit(&finished, 1, memory_order_relaxed);
    for (size_t i = 0; i < READERS; ++i)
        assert(!pthread_join(threads[i], NULL));
    assert(!pthread_barrier_destroy(&start));
    assert(!strcmp(host_getenv("PD_ENV_TEST_ENTRY"), "one"));
    assert(!host_getenv("PD_ENV_TEST_0000"));
    assert(!dlclose(host));
    puts("guest environment APIs passed concurrent reads and updates");
    return 0;
}
