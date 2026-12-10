/*
 * Bionic-side companion of libpengudroid_hybris_pthread.so.
 *
 * This file is deliberately freestanding: it has no DT_NEEDED entries and no
 * glibc/Rust runtime dependency. Hybris' internal Android linker can therefore
 * preload it next to Bionic libc. The host DSO publishes a validated table of
 * glibc function pointers and shared counters through a per-process state file.
 */
#include <stddef.h>
#include <stdint.h>

#define PD_HYBRIS_PTHREAD_MAGIC UINT64_C(0x5044485954525054)
#define PD_HYBRIS_PTHREAD_ABI 1u
#define PD_ENOSYS 38

typedef int (*key_create_fn)(uint32_t *, void (*)(void *));
typedef int (*key_delete_fn)(uint32_t);
typedef void *(*getspecific_fn)(uint32_t);
typedef int (*setspecific_fn)(uint32_t, void *);
typedef int (*once_fn)(int *, void (*)(void));
typedef void (*record_owner_fn)(uint32_t, void *);

struct pd_shared_state {
    uint64_t magic;
    uint32_t abi_version;
    uint32_t struct_size;
    uintptr_t self;
    key_create_fn key_create;
    key_delete_fn key_delete;
    getspecific_fn getspecific;
    setspecific_fn setspecific;
    once_fn once;
    record_owner_fn record_owner;
    size_t *key_creates;
    size_t *key_deletes;
    size_t *getspecific_calls;
    size_t *setspecific_calls;
    size_t *once_calls;
    size_t *last_key;
    size_t *preload_loads;
};

static struct pd_shared_state *cached_state;

/* Direct Linux syscalls: calling either libc is unsafe while Hybris' loader is
 * active. These are the generic Linux syscall numbers for the supported ABIs. */
static long syscall0(long number) {
#if defined(__aarch64__)
    register long x0 asm("x0");
    register long x8 asm("x8") = number;
    asm volatile("svc 0" : "=r"(x0) : "r"(x8) : "memory", "cc");
    return x0;
#elif defined(__arm__)
    register long r0 asm("r0");
    register long r7 asm("r7") = number;
    asm volatile("svc 0" : "=r"(r0) : "r"(r7) : "memory", "cc");
    return r0;
#elif defined(__x86_64__)
    long result;
    asm volatile("syscall" : "=a"(result) : "a"(number) : "rcx", "r11", "memory");
    return result;
#else
#error unsupported architecture
#endif
}

static long syscall3(long number, long first, long second, long third) {
#if defined(__aarch64__)
    register long x0 asm("x0") = first;
    register long x1 asm("x1") = second;
    register long x2 asm("x2") = third;
    register long x8 asm("x8") = number;
    asm volatile("svc 0" : "+r"(x0) : "r"(x1), "r"(x2), "r"(x8) : "memory", "cc");
    return x0;
#elif defined(__arm__)
    register long r0 asm("r0") = first;
    register long r1 asm("r1") = second;
    register long r2 asm("r2") = third;
    register long r7 asm("r7") = number;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r2), "r"(r7) : "memory", "cc");
    return r0;
#elif defined(__x86_64__)
    long result;
    asm volatile("syscall" : "=a"(result)
                 : "a"(number), "D"(first), "S"(second), "d"(third)
                 : "rcx", "r11", "memory");
    return result;
#else
#error unsupported architecture
#endif
}

#if defined(__aarch64__)
#define NR_OPENAT 56
#define NR_READ 63
#define NR_CLOSE 62
#define NR_GETPID 172
#elif defined(__arm__)
#define NR_OPENAT 322
#define NR_READ 3
#define NR_CLOSE 6
#define NR_GETPID 20
#elif defined(__x86_64__)
#define NR_OPENAT 257
#define NR_READ 0
#define NR_CLOSE 3
#define NR_GETPID 39
#endif

static uintptr_t parse_address(const char *text);

static uintptr_t read_shared_address(void) {
    static const char prefix[] = "/tmp/pengudroid-hybris-pthread-";
    static const char suffix[] = ".state";
    char path[sizeof(prefix) + 20 + sizeof(suffix)];
    size_t at = 0;
    for (size_t i = 0; i < sizeof(prefix) - 1; ++i) path[at++] = prefix[i];
    long pid = syscall0(NR_GETPID);
    if (pid <= 0) return 0;
    char digits[20];
    size_t count = 0;
    do {
        digits[count++] = (char)('0' + pid % 10);
        pid /= 10;
    } while (pid != 0);
    while (count != 0) path[at++] = digits[--count];
    for (size_t i = 0; i < sizeof(suffix); ++i) path[at++] = suffix[i];

    /* AT_FDCWD, O_RDONLY | O_CLOEXEC | O_NOFOLLOW. */
    long fd = syscall3(NR_OPENAT, -100, (long)path, 02000000 | 00400000);
    if (fd < 0) return 0;
    char text[32];
    long size = syscall3(NR_READ, fd, (long)text, sizeof(text) - 1);
    syscall3(NR_CLOSE, fd, 0, 0);
    if (size <= 0) return 0;
    text[size] = '\0';
    return parse_address(text);
}

static uintptr_t parse_address(const char *text) {
    uintptr_t value = 0;
    if (!text || text[0] != '0' || (text[1] != 'x' && text[1] != 'X') || !text[2]) {
        return 0;
    }
    text += 2;
    while (*text) {
        unsigned digit;
        if (*text >= '0' && *text <= '9') digit = (unsigned)(*text - '0');
        else if (*text >= 'a' && *text <= 'f') digit = (unsigned)(*text - 'a' + 10);
        else if (*text >= 'A' && *text <= 'F') digit = (unsigned)(*text - 'A' + 10);
        else return 0;
        value = (value << 4) | digit;
        ++text;
    }
    return value;
}

static struct pd_shared_state *shared_state(void) {
    if (cached_state) return cached_state;
    struct pd_shared_state *state = (struct pd_shared_state *)read_shared_address();
    if (!state || state->magic != PD_HYBRIS_PTHREAD_MAGIC ||
        state->abi_version != PD_HYBRIS_PTHREAD_ABI ||
        state->struct_size != sizeof(*state) || state->self != (uintptr_t)state) {
        return NULL;
    }
    if (!state->key_create || !state->key_delete || !state->getspecific ||
        !state->setspecific || !state->once || !state->record_owner) {
        return NULL;
    }
    cached_state = state;
    return state;
}

__attribute__((constructor)) static void preload_loaded(void) {
    struct pd_shared_state *state = shared_state();
    if (state) {
        __atomic_add_fetch(state->preload_loads, 1, __ATOMIC_RELAXED);
    }
}

int pthread_key_create(uint32_t *key, void (*destructor)(void *)) {
    struct pd_shared_state *state = shared_state();
    if (!state) return PD_ENOSYS;
    __atomic_add_fetch(state->key_creates, 1, __ATOMIC_RELAXED);
    int result = state->key_create(key, destructor);
    if (result == 0 && key) {
        __atomic_store_n(state->last_key, (size_t)*key, __ATOMIC_RELAXED);
        state->record_owner(*key, __builtin_return_address(0));
    }
    return result;
}

int pthread_key_delete(uint32_t key) {
    struct pd_shared_state *state = shared_state();
    if (!state) return PD_ENOSYS;
    __atomic_add_fetch(state->key_deletes, 1, __ATOMIC_RELAXED);
    return state->key_delete(key);
}

void *pthread_getspecific(uint32_t key) {
    struct pd_shared_state *state = shared_state();
    if (!state) return NULL;
    __atomic_add_fetch(state->getspecific_calls, 1, __ATOMIC_RELAXED);
    return state->getspecific(key);
}

int pthread_setspecific(uint32_t key, void *value) {
    struct pd_shared_state *state = shared_state();
    if (!state) return PD_ENOSYS;
    __atomic_add_fetch(state->setspecific_calls, 1, __ATOMIC_RELAXED);
    return state->setspecific(key, value);
}

int pthread_once(int *once, void (*routine)(void)) {
    struct pd_shared_state *state = shared_state();
    if (!state) return PD_ENOSYS;
    __atomic_add_fetch(state->once_calls, 1, __ATOMIC_RELAXED);
    return state->once(once, routine);
}
