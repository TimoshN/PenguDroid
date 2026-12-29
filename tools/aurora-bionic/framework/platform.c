// Private app_process only. Preserve Bionic's ABI and forward ordinary files
// to Bionic. This is path integration, not a filesystem sandbox.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/memfd.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/vfs.h>
#include <sys/syscall.h>
#include <unistd.h>

extern int __pengudroid_binder_open(const char *);
extern int64_t __pengudroid_binder_ioctl(int, unsigned long, void *);
extern int __pengudroid_binder_mmap_prot(int, int);
extern void __pengudroid_binder_mapping(int, void *, size_t);

// Retain the broker's own fd. libbinder and libhwbinder must be able to
// close independent opens without invalidating the other driver's mapping.
static atomic_int driver = -1;

static int is_binder(const char *p)
{
    return !strcmp(p, "/dev/binder") || !strcmp(p, "/dev/hwbinder") ||
           !strcmp(p, "/dev/vndbinder") || !strcmp(p, "/dev/binderfs/binder") ||
           !strcmp(p, "/dev/binderfs/hwbinder") || !strcmp(p, "/dev/binderfs/vndbinder");
}

static int broker_fd(int fd)
{
    int anchor = atomic_load(&driver);
    if (fd < 0 || anchor < 0) return -1;
    struct stat one, two;
    if (fstat(fd, &one) || fstat(anchor, &two) ||
        one.st_dev != two.st_dev || one.st_ino != two.st_ino)
        return -1;
    return anchor;
}

static int under(const char *path, const char *dir)
{
    size_t n = strlen(dir);
    return !strncmp(path, dir, n) && (path[n] == '/' || !path[n]);
}

static const char *map_path(const char *path, char *buf)
{
    const char *relative = NULL;
    int data = under(path, "/data");
    if (data) relative = path + strlen("/data");
    if (under(path, "/system")) relative = path + strlen("/system");
    if (under(path, "/vendor") || under(path, "/product") ||
        under(path, "/system_ext") || under(path, "/apex"))
        relative = path;
    if (!relative) return path;
    // Check the original path before shortening it to a boot JAR basename.
    const char *parent = strstr(path, "/..");
    while (parent) {
        if (!parent[3] || parent[3] == '/') {
            errno = EINVAL;
            return NULL;
        }
        parent = strstr(parent + 3, "/..");
    }
    // stage_art places only these APEX data subtrees under boot/etc.
    if (under(path, "/apex/com.android.tzdata/etc/tz"))
        relative = path + strlen("/apex/com.android.tzdata");
    if (under(path, "/apex/com.android.i18n/etc/icu"))
        relative = path + strlen("/apex/com.android.i18n");
    // The logical boot class path uses canonical API-37 locations. The RPM
    // stores the unique JAR basenames alongside the host's boot JAR.
    size_t len = strlen(path);
    if (!data && len > 4 && !strcmp(path + len - 4, ".jar")) {
        static const char *const jars[] = { PD_BOOT_JARS };
        const char *file = strrchr(path, '/');
        if (relative == file) {
            // The flat storage directory is not the logical /system root.
            errno = ENOENT;
            return NULL;
        }
        for (size_t i = 0; i < sizeof(jars) / sizeof(jars[0]); ++i) {
            if (!strcmp(path, jars[i])) {
                relative = file;
                break;
            }
        }
    }
    const char *root = getenv(data ? "ANDROID_DATA" : "ANDROID_ROOT");
    if (!root || root[0] != '/') {
        errno = EINVAL;
        return NULL;
    }
    if (snprintf(buf, PATH_MAX, "%s%s", root, relative) >= PATH_MAX) {
        errno = ENAMETOOLONG;
        return NULL;
    }
    return buf;
}

// Forward through Bionic, not our own openat interposer. In particular
// Bionic supplies O_LARGEFILE on ARM32 and tracks newly created fds.
// Use the NDK declaration of each function, including the ABI-specific
// stat buffer type. Resolve lazily: these entry points run before main.
#define BIONIC_CALL(fn, ...) do {                                      \
    static _Atomic(__typeof__(&fn)) next;                              \
    __typeof__(&fn) call = atomic_load(&next);                         \
    if (!call) {                                                       \
        call = (__typeof__(&fn))dlsym(RTLD_NEXT, #fn);                 \
        if (!call) { errno = ENOSYS; return -1; }                      \
        atomic_store(&next, call);                                     \
    }                                                                  \
    return call(__VA_ARGS__);                                          \
} while (0)

static int open_file(int dirfd, const char *path, int flags, mode_t mode)
{
    if (is_binder(path)) {
        int fd = __pengudroid_binder_open(path);
        if (fd < 0) return -1;
        atomic_store(&driver, fd);
        return fcntl(fd, F_DUPFD_CLOEXEC, 0);
    }
    char buf[PATH_MAX];
    const char *p = map_path(path, buf);
    if (!p) return -1;
    BIONIC_CALL(openat, dirfd, p, flags, (int)mode);
}

static int needs_mode(int flags)
{
    return (flags & O_CREAT) || (flags & O_TMPFILE) == O_TMPFILE;
}

int __openat_2(int dirfd, const char *path, int flags)
{
    if (needs_mode(flags)) {
        // Keep the platform's FORTIFY handling of a missing mode.
        typedef int (*checked_fn)(int, const char *, int);
        checked_fn checked = (checked_fn)dlsym(RTLD_NEXT, "__openat_2");
        if (!checked) abort();
        return checked(dirfd, path, flags);
    }
    return open_file(dirfd, path, flags, 0);
}

int __open_2(const char *path, int flags)
{
    return __openat_2(AT_FDCWD, path, flags);
}

int open(const char *path, int flags, ...)
{
    va_list ap;
    va_start(ap, flags);
    mode_t mode = needs_mode(flags) ? (mode_t)va_arg(ap, int) : 0;
    va_end(ap);
    return open_file(AT_FDCWD, path, flags, mode);
}

int openat(int dirfd, const char *path, int flags, ...)
{
    va_list ap;
    va_start(ap, flags);
    mode_t mode = needs_mode(flags) ? (mode_t)va_arg(ap, int) : 0;
    va_end(ap);
    return open_file(dirfd, path, flags, mode);
}

int openat64(int, const char *, int, ...) __attribute__((alias("openat")));
int open64(const char *, int, ...) __attribute__((alias("open")));

int faccessat(int dirfd, const char *path, int mode, int flags)
{
    if (!flags && is_binder(path)) {
        if (mode & ~(W_OK | R_OK)) {
            errno = EACCES;
            return -1;
        }
        return 0;
    }
    char buf[PATH_MAX];
    const char *p = map_path(path, buf);
    if (!p) return -1;
    BIONIC_CALL(faccessat, dirfd, p, mode, flags);
}

int access(const char *path, int mode)
{
    return faccessat(AT_FDCWD, path, mode, 0);
}

int fstatat(int dirfd, const char *path, struct stat *st, int flags)
{
    char buf[PATH_MAX];
    const char *p = map_path(path, buf);
    if (!p) return -1;
    BIONIC_CALL(fstatat, dirfd, p, st, flags);
}

int fstatat64(int dirfd, const char *path, struct stat64 *st, int flags)
{
    char buf[PATH_MAX];
    const char *p = map_path(path, buf);
    if (!p) return -1;
    BIONIC_CALL(fstatat64, dirfd, p, st, flags);
}

int stat(const char *path, struct stat *st)
{
    return fstatat(AT_FDCWD, path, st, 0);
}

int lstat(const char *path, struct stat *st)
{
    return fstatat(AT_FDCWD, path, st, AT_SYMLINK_NOFOLLOW);
}

int stat64(const char *path, struct stat64 *st)
{
    return fstatat64(AT_FDCWD, path, st, 0);
}

int lstat64(const char *path, struct stat64 *st)
{
    return fstatat64(AT_FDCWD, path, st, AT_SYMLINK_NOFOLLOW);
}

// SQLiteGlobal queries StatFs("/data") even when Context.getDataDir()
// already names the private directory. Ask its actual filesystem; do not
// fabricate page sizes or available space. Use each NDK buffer declaration.
#define FILESYSTEM_QUERY(fn)                               \
    int fn(const char *path, struct fn *st)                \
    {                                                      \
        char buf[PATH_MAX];                                \
        const char *p = map_path(path, buf);               \
        if (!p) return -1;                                 \
        BIONIC_CALL(fn, p, st);                            \
    }

FILESYSTEM_QUERY(statvfs)
FILESYSTEM_QUERY(statvfs64)
FILESYSTEM_QUERY(statfs)
FILESYSTEM_QUERY(statfs64)

// API 37 routes Process.setThreadPriority through ART's native niceness
// setter or libutils. Only adapt the runtime libraries beside this adapter,
// not arbitrary native callers in the application class-loader namespace.
static int framework_scheduler(void *pc)
{
    Dl_info caller, self;
    if (!dladdr(pc, &caller) || !caller.dli_fname ||
        !dladdr((void *)&framework_scheduler, &self) || !self.dli_fname)
        return 0;
    const char *name = strrchr(caller.dli_fname, '/');
    const char *here = strrchr(self.dli_fname, '/');
    return name && here && name - caller.dli_fname == here - self.dli_fname &&
           !strncmp(caller.dli_fname, self.dli_fname, here - self.dli_fname) &&
           (!strcmp(name, "/libart.so") || !strcmp(name, "/libutils.so"));
}

// Aurora does not grant Android's zygote RLIMIT_NICE. Translate only
// framework hints for our own threads to the closest permitted nice value.
// Keep the NDK setpriority/getpriority ABI and propagate real failures.
int setpriority(int which, id_t tid, int priority)
{
    void *pc = __builtin_extract_return_addr(__builtin_return_address(0));
    if (which == PRIO_PROCESS && framework_scheduler(pc) &&
            (tid == 0 || tid == (id_t)gettid() || syscall(SYS_tgkill, getpid(), tid, 0) == 0)) {
        struct rlimit limit;
        if (getrlimit(RLIMIT_NICE, &limit) == 0 && limit.rlim_cur < 40) {
            errno = 0;
            int current = getpriority(PRIO_PROCESS, tid);
            if (!errno) {
                int floor = 20 - (int)limit.rlim_cur;
                if (floor > current) floor = current;
                if (priority < floor) priority = floor;
            }
        }
    }
    BIONIC_CALL(setpriority, which, tid, priority);
}

int ashmem_create_region(const char *name, size_t size)
{
    int fd = syscall(SYS_memfd_create, name ? name : "ashmem", MFD_CLOEXEC | MFD_ALLOW_SEALING);
    if (fd < 0) return -1;
    if (ftruncate64(fd, size) || fcntl(fd, F_ADD_SEALS, F_SEAL_GROW | F_SEAL_SHRINK)) {
        int error = errno;
        close(fd);
        errno = error;
        return -1;
    }
    return fd;
}

void *mmap(void *p, size_t len, int prot, int flags, int fd, off_t off)
{
    int anchor = broker_fd(fd);
    if (anchor >= 0) prot = __pengudroid_binder_mmap_prot(anchor, prot);
    void *result = mmap64(p, len, prot, flags, fd, off);
    if (anchor >= 0 && result != MAP_FAILED)
        __pengudroid_binder_mapping(anchor, result, len);
    return result;
}

int ioctl(int fd, int request, ...)
{
    va_list ap;
    va_start(ap, request);
    void *arg = va_arg(ap, void *);
    va_end(ap);
    int anchor = broker_fd(fd);
    if (anchor >= 0)
        return (int)__pengudroid_binder_ioctl(anchor, (unsigned)request, arg);
    return syscall(SYS_ioctl, fd, (unsigned)request, arg);
}
