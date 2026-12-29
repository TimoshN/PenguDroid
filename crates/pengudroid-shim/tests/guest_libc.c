// ARMv7 and AArch64: run with the packaged pengudroid-bionic/libc.so in LD_PRELOAD
// and its directory (or the application's compat directory) in LD_LIBRARY_PATH.
#define _GNU_SOURCE
#include <assert.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdio_ext.h>
#include <time.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#if defined(__arm__)
#define HOST_LIBC_VERSION "GLIBC_2.4"
_Static_assert(sizeof(off_t) == 4, "test the Bionic LP32 lseek ABI");
#elif defined(__aarch64__)
#define HOST_LIBC_VERSION "GLIBC_2.17"
#else
#error Expected ARMv7 or AArch64
#endif

static void *forward(void *provider, const char *name) {
    void *guest = dlvsym(provider, name, "LIBC");
    void *host = dlvsym(RTLD_DEFAULT, name, HOST_LIBC_VERSION);
    Dl_info info;
    if (!guest || !host || guest == host) {
        dprintf(2, "%s: missing distinct LIBC and %s exports\n", name, HOST_LIBC_VERSION);
        abort();
    }
    assert(dladdr(guest, &info) && info.dli_fname);
    const char *leaf = strrchr(info.dli_fname, '/');
    assert(leaf && !strcmp(leaf, "/libc.so"));
    return guest;
}

// Bionic omits pw_gecos on LP32. Use the guest layout, not <pwd.h>.
struct guest_passwd {
    char *name, *password;
    uid_t uid;
    gid_t gid;
#ifdef __aarch64__
    char *gecos;
#endif
    char *dir, *shell;
};

static void check_accounts(void *provider) {
    struct guest_passwd *(*by_name)(const char *) = forward(provider, "getpwnam");
    int (*by_uid)(uid_t, struct guest_passwd *, char *, size_t, struct guest_passwd **) =
        forward(provider, "getpwuid_r");
    struct group *(*by_gid)(gid_t) = forward(provider, "getgrgid");
    __typeof__(&getgrnam_r) group_name = dlvsym(provider, "getgrnam_r", "LIBC_N");
    struct guest_passwd *pw = by_name("u1_a25");
    assert(pw && pw->uid == 110025 && pw->gid == pw->uid && !strcmp(pw->dir, "/data"));
    struct group *grp = by_gid(20025);
    assert(grp && !strcmp(grp->gr_name, "u0_a25_cache") && !strcmp(pw->name, "u1_a25"));

    char scratch[1024];
    struct { struct guest_passwd pwd; uintptr_t guard; } out = { .guard = 0xabcdef };
    assert(!by_uid(1000, &out.pwd, scratch, sizeof scratch, &pw));
    assert(pw == &out.pwd && !strcmp(pw->name, "system") && out.guard == 0xabcdef);
    assert(!strcmp(pw->dir, "/") && !strcmp(pw->shell, "/bin/sh"));
    assert(by_uid(1000, &out.pwd, scratch, 1, &pw) == ERANGE && !pw);
    assert(by_uid(100000, &out.pwd, scratch, sizeof scratch, &pw) == ENOENT && !pw);
    struct group g;
    assert(group_name && !group_name("all_a13", &g, scratch + 1, sizeof scratch - 1, &grp));
    assert(grp == &g && g.gr_gid == 50013 && !strcmp(g.gr_mem[0], "all_a13") && !g.gr_mem[1]);
}

static pthread_barrier_t tid_gate;
static pid_t (*tid_of)(pthread_t);
static pthread_t (*guest_self)(void);
static pid_t (*guest_gettid)(void);
static pthread_t parent;
static pid_t parent_tid, worker_tid;

static void wait_for_peer(void) {
    int result = pthread_barrier_wait(&tid_gate);
    assert(result == 0 || result == PTHREAD_BARRIER_SERIAL_THREAD);
}

static void *tid_worker(void *arg) {
    worker_tid = gettid();
    assert(worker_tid > 0 && worker_tid != parent_tid);
    assert(guest_gettid() == worker_tid && guest_self() == pthread_self());
    assert(tid_of(guest_self()) == worker_tid);
    assert(tid_of(parent) == parent_tid);
    wait_for_peer();
    wait_for_peer();
    return arg;
}

static void check_thread_ids(void *provider) {
    tid_of = dlvsym(provider, "pthread_gettid_np", "LIBC");
    guest_self = dlvsym(provider, "pthread_self", "LIBC");
    guest_gettid = dlvsym(provider, "gettid", "LIBC");
    __typeof__(&pthread_getcpuclockid) guest_clock = dlvsym(provider, "pthread_getcpuclockid", "LIBC");
    assert(tid_of && guest_self && guest_gettid && guest_clock);
    parent = guest_self();
    parent_tid = gettid();
    assert(parent == pthread_self() && guest_gettid() == parent_tid);
    assert(tid_of(parent) == parent_tid);
    assert(!pthread_barrier_init(&tid_gate, NULL, 2));
    pthread_t worker;
    assert(!pthread_create(&worker, NULL, tid_worker, NULL));
    wait_for_peer();
    assert(tid_of(worker) == worker_tid);
    clockid_t theirs, ours;
    assert(!guest_clock(worker, &theirs) && !pthread_getcpuclockid(worker, &ours));
    assert(theirs == ours);
    wait_for_peer();
    assert(!pthread_join(worker, NULL));
    assert(!pthread_barrier_destroy(&tid_gate));
}

int main(int argc, char **argv) {
    assert(argc > 0);
    void *provider = dlopen("libpengudroid_shim.so", RTLD_NOW | RTLD_NOLOAD);
    assert(provider && dlopen("libc.so", RTLD_NOW) == provider);
    for (int i = 1; i < argc; ++i) {
        void *alias = dlopen(argv[i], RTLD_NOW);
        assert(alias == provider && dlclose(alias) == 0);
    }
    check_accounts(provider);
    check_thread_ids(provider);
    _Static_assert(sizeof(time_t) == sizeof(long), "Bionic time_t");
    _Static_assert(sizeof(struct tm) == (sizeof(long) == 4 ? 44 : 56), "Bionic tm");
    __typeof__(&time) guest_time = forward(provider, "time");
    __typeof__(&gmtime_r) guest_gmtime = forward(provider, "gmtime_r");
    __typeof__(&timegm) guest_timegm = forward(provider, "timegm");
    time_t now;
    assert(guest_time(&now) != (time_t)-1 && now > 0);
    time_t leap = 951782400; // 2000-02-29 00:00:00 UTC
    struct tm tm;
    assert(guest_gmtime(&leap, &tm) == &tm && tm.tm_year == 100 &&
           tm.tm_mon == 1 && tm.tm_mday == 29 && tm.tm_gmtoff == 0);
    assert(guest_timegm(&tm) == leap);
    assert(forward(provider, "abort"));

    // Bionic's FILE stride must select stdout, not stdin, on LP32 too.
    unsigned char *sf = dlsym(provider, "__sF");
    __typeof__(&setvbuf) guest_buffer = forward(provider, "setvbuf");
    size_t stride = sizeof(void *) == 4 ? 84 : 152;
    assert(sf && guest_buffer);
    assert(guest_buffer((FILE *)(sf + stride), NULL, _IOLBF, BUFSIZ) == 0);
    assert(__flbf(stdout));
    assert(guest_buffer((FILE *)(sf + 2 * stride), NULL, _IONBF, 0) == 0);
    assert(__flbf(stdout) && !__flbf(stderr));

    __typeof__(&read) guest_read = forward(provider, "read");
    __typeof__(&close) guest_close = forward(provider, "close");
    __typeof__(&lseek) guest_lseek = forward(provider, "lseek");
    __typeof__(&malloc) guest_malloc = forward(provider, "malloc");
    __typeof__(&free) guest_free = forward(provider, "free");
    __typeof__(&munmap) guest_munmap = forward(provider, "munmap");
    __typeof__(&mprotect) guest_mprotect = forward(provider, "mprotect");
    __typeof__(&strstr) guest_strstr = forward(provider, "strstr");

    __typeof__(&calloc) guest_calloc = forward(provider, "calloc");
    __typeof__(&realloc) guest_realloc = forward(provider, "realloc");
    __typeof__(&strlen) guest_strlen = forward(provider, "strlen");
    __typeof__(&strcmp) guest_strcmp = forward(provider, "strcmp");
    char *text = guest_calloc(5, 1);
    assert(text && guest_strlen(text) == 0);
    memcpy(text, "test", 4);
    text = guest_realloc(text, 16);
    assert(text && guest_strlen(text) == 4 && !guest_strcmp(text, "test"));
#ifdef __arm__
    void (*clear)(void *, size_t, int) = dlvsym(provider, "__aeabi_memset", "LIBC_N");
    assert(clear);
    clear(text, 4, 'x');
    assert(!guest_strcmp(text, "xxxx"));
#endif
    guest_free(text);
    int fd = open(argv[0], O_RDONLY);
    char *buf = guest_malloc(8);
    assert(fd >= 0 && buf);
    assert(guest_lseek(fd, 1, SEEK_SET) == 1 && guest_read(fd, buf, 3) == 3);
    buf[3] = 0;
    assert(guest_strstr(buf, "LF") == buf + 1);
    assert(guest_close(fd) == 0);
    assert(guest_read(-1, buf, 1) == -1 && errno == EBADF);
    free(buf);
    guest_free(malloc(32));

    size_t size = (size_t)sysconf(_SC_PAGESIZE);
    void *page = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(page != MAP_FAILED);
    assert(guest_mprotect(page, size, PROT_READ) == 0);
    assert(guest_munmap(page, size) == 0);
    return 0;
}
