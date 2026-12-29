// Run from the Aurora launcher, not SSH. Only the probe's own data is written.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/personality.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <unistd.h>

#define ID "io.github.denizomer10.PenguDroidBionicProbe"
#define ROOT "/opt/app/" ID "/current"
#define LIB ROOT "/data/lib"
#define LINKER ROOT "/libexec/pd-linker"
#define GUEST ROOT "/libexec/pd-guest"

static void result(const char *test, int rc)
{
    int e = errno;
    if (rc < 0)
        printf("%s: errno=%d (%s)\n", test, e, strerror(e));
    else
        printf("%s: ok\n", test);
}

static void inspect(const char *path)
{
    struct stat st;
    if (stat(path, &st) < 0) {
        result(path, -1);
        return;
    }
    printf("%s: mode=%04o access=%c%c%c\n", path, (unsigned)st.st_mode & 07777,
           access(path, R_OK) ? '-' : 'r', access(path, W_OK) ? '-' : 'w',
           access(path, X_OK) ? '-' : 'x');
}

static void status(void)
{
    struct utsname u;
    if (!uname(&u))
        printf("host: bits=%zu kernel=%s machine=%s uid=%u\n", 8 * sizeof(void *),
               u.release, u.machine, (unsigned)getuid());
    FILE *f = fopen("/proc/self/status", "r");
    if (!f)
        return;
    char line[256];
    while (fgets(line, sizeof(line), f))
        if (!strncmp(line, "CapEff:", 7) || !strncmp(line, "Seccomp:", 8) ||
            !strncmp(line, "NoNewPrivs:", 11) || !strncmp(line, "NSpid:", 6))
            fputs(line, stdout);
    fclose(f);
}

// Verify two independent views as used for a property writer and reader.
static int shared(int fd)
{
    long size = sysconf(_SC_PAGESIZE);
    if (size <= 0 || ftruncate(fd, size))
        return 1;
    volatile char *writer = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    volatile char *reader = mmap(NULL, size, PROT_READ, MAP_SHARED, fd, 0);
    if (writer == MAP_FAILED || reader == MAP_FAILED)
        return 2;
    writer[0] = 0;
    pid_t pid = fork();
    if (pid == 0) {
        writer[0] = 42;
        _exit(0);
    }
    int w;
    return pid < 0 || waitpid(pid, &w, 0) != pid || !WIFEXITED(w) || WEXITSTATUS(w) ||
           reader[0] != 42;
}

static int test_file(void)
{
    char name[] = "pd-test-XXXXXX";
    int fd = mkstemp(name);
    if (fd < 0 || unlink(name))
        return 1;
    return shared(fd);
}

static int test_memfd(void)
{
    int fd = memfd_create("pd-test", MFD_CLOEXEC);
    if (fd < 0) {
        result("memfd_create", fd);
        return 1;
    }
    return shared(fd);
}

static int test_ipc(void)
{
    int pair[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, pair) < 0)
        return 1;
    char c = 0;
    return write(pair[0], "x", 1) != 1 || read(pair[1], &c, 1) != 1 || c != 'x';
}

static int test_wipe(void)
{
    long size = sysconf(_SC_PAGESIZE);
    if (size <= 0)
        return 1;
    void *p = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED)
        return 2;
    int rc = madvise(p, size, MADV_WIPEONFORK);
    result("MADV_WIPEONFORK", rc);
    return rc < 0;
}

static int query_personality(void)
{
    int rc = personality(0xffffffffUL); // query only, never set
    result("personality query", rc);
    return rc < 0;
}

#ifdef PROBE_PORTABLE
#include "../../aurora-bionic/launch.h"
#ifdef PROBE_ART
#define PD_DATA ROOT "/data"
#include "../../aurora-bionic/art.h"

#ifdef PROBE_FRAMEWORK
#include "../../aurora-bionic/framework/framework.h"

static int framework(const char *dir, const char *lib, char *linker, char *process, int window)
{
    alarm(90);
    if ((mkdir(dir, 0700) && errno != EEXIST) || chdir(dir)) {
        result("private data directory", -1);
        return 126;
    }
    pd_run_framework(lib, linker, process, window);
    result("execve private app_process", -1);
    return 127;
}

#ifndef PROBE_WINDOW
static int test_framework(void)
{
    return framework("display", LIB, LINKER, ROOT "/libexec/pd-process", 0);
}
#endif
#ifdef PROBE_MULTILIB
static int test_framework64(void)
{
    return framework("display64", LIB "/arm64", LINKER "64", ROOT "/libexec/pd-process64", 0);
}
#endif
#endif

static int dex(const char *lib, char *linker, char *vm)
{
    alarm(30);
    pd_run_core_dex(lib, linker, vm, "PortableMain");
    result("execve private ART", -1);
    return 127;
}

static int test_dex(void) { return dex(LIB, LINKER, ROOT "/libexec/pd-vm"); }
#ifdef PROBE_MULTILIB
static int test_dex64(void) { return dex(LIB "/arm64", LINKER "64", ROOT "/libexec/pd-vm64"); }
#endif
#endif

static int portable(const char *dir, char *linker, char *guest)
{
    if (pd_prepare_runtime(dir)) {
        result("private runtime", -1);
        return 126;
    }
    char *args[] = {linker, guest, NULL};
    char *env[] = {NULL};
    execve(linker, args, env);
    result("execve private linker", -1);
    return 127;
}

static int test_guest(void) { return portable(LIB, LINKER, GUEST); }
#ifdef PROBE_MULTILIB
static int test_guest64(void) { return portable(LIB "/arm64", LINKER "64", GUEST "64"); }
#endif
#else
// Only read these specific, public build properties, never dump all keys.
static int platform_properties(void)
{
    const char *names[] = {"ro.build.version.sdk", "ro.product.cpu.abilist32",
                           "ro.product.cpu.abilist64", "ro.dalvik.vm.native.bridge"};
    for (unsigned i = 0; i < sizeof(names) / sizeof(*names); ++i) {
        printf("platform %s=", names[i]);
        pid_t pid = fork();
        if (pid == 0) {
            alarm(2);
            char *env[] = {NULL};
            execle("/system/bin/getprop", "getprop", names[i], (char *)NULL, env);
            result("execve getprop", -1);
            _exit(127);
        }
        int w;
        if (pid < 0 || waitpid(pid, &w, 0) != pid)
            return 1;
        if (WIFSIGNALED(w)) {
            printf("getprop signal=%d\n", WTERMSIG(w));
            return 2;
        }
        if (!WIFEXITED(w) || WEXITSTATUS(w))
            return 3;
    }
    return 0;
}

static int platform_pie(char *path, char *runtime)
{
    // Keep platform dependencies together. No packaged API-37 libraries here.
    char *env[] = {runtime, NULL};
    char *args[] = {path, "--platform-art", NULL};
    execve(path, args, env);
    result("execve NDK PIE", -1);
    return 127;
}

#define RUNTIME_LIB "LD_LIBRARY_PATH=/apex/com.android.runtime/lib"
static int platform_guest(void)
{
#ifdef __LP64__
    return platform_pie(GUEST, RUNTIME_LIB "64");
#else
    return platform_pie(GUEST, RUNTIME_LIB);
#endif
}
#ifdef PROBE_MULTILIB
static int platform_guest64(void) { return platform_pie(GUEST "64", RUNTIME_LIB "64"); }
#endif

static int run_linker(char *linker, char *libpath, char *argument)
{
    char *env[] = {libpath, NULL};
    char *args[] = {linker, argument, NULL};
    execve(linker, args, env);
    result("execve linker", -1);
    return 127;
}

static int test_help(void) { return run_linker(LINKER, "LD_LIBRARY_PATH=" LIB, "--help"); }
static int test_guest(void) { return run_linker(LINKER, "LD_LIBRARY_PATH=" LIB, GUEST); }
#ifdef PROBE_MULTILIB
static int test_guest64(void)
{
    return run_linker(LINKER "64", "LD_LIBRARY_PATH=" LIB "/arm64", GUEST "64");
}
#endif

#endif // PROBE_PORTABLE

// Each operation runs in a disposable child. No mounts, uid maps, or changes
// to the phone's namespace, security policy or property files.
static void child(const char *name, int flags, int (*run)(void))
{
    printf("test %s\n", name);
    pid_t pid = fork();
    if (pid == 0) {
        alarm(5);
        if (run)
            _exit(run());
        int rc = unshare(flags);
        result(name, rc);
        _exit(rc < 0);
    }
    if (pid < 0) {
        result("fork", -1);
        return;
    }
    int w;
    while (waitpid(pid, &w, 0) < 0) {
        if (errno == EINTR)
            continue;
        result("wait", -1);
        return;
    }
    if (WIFEXITED(w))
        printf("%s exit=%d\n", name, WEXITSTATUS(w));
    else if (WIFSIGNALED(w))
        printf("%s signal=%d\n", name, WTERMSIG(w));
}

#ifdef PROBE_WINDOW
extern int pd_present(int argc, char **argv, int socket, int memory);

static int window(int argc, char **argv)
{
    int pair[2];
    int memory = memfd_create("pengudroid-display", MFD_CLOEXEC | MFD_ALLOW_SEALING);
    if (memory < 0 || ftruncate(memory, 480 * 720 * 4) ||
        fcntl(memory, F_ADD_SEALS, F_SEAL_SHRINK | F_SEAL_GROW) ||
        socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0, pair))
        return 1;
    pid_t pid = fork();
    if (pid == 0) {
        close(pair[0]);
        if (memory >= 196 || pair[1] >= 196 || dup2(memory, 196) < 0 || dup2(pair[1], 197) < 0)
            _exit(125);
        _exit(framework("display", LIB, LINKER, ROOT "/libexec/pd-process", 1));
    }
    if (pid < 0) return 1;
    close(pair[1]);
    int result = pd_present(argc, argv, pair[0], memory);
    close(memory);
    int status;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR) return 1;
    }
    close(pair[0]);
    if (WIFEXITED(status)) printf("framework exit=%d\n", WEXITSTATUS(status));
    if (WIFSIGNALED(status)) printf("framework signal=%d\n", WTERMSIG(status));
    return result || !WIFEXITED(status) || WEXITSTATUS(status);
}
#endif

int main(int argc, char **argv)
{
    (void)argc;
    (void)argv;
    umask(077);
    const char *home = getenv("HOME");
    if (!home || chdir(home))
        return 1;
    const char *dirs[] = {".local", "share", "io.github.denizomer10", "PenguDroidBionicProbe"};
    for (unsigned i = 0; i < sizeof(dirs) / sizeof(*dirs); ++i) {
        if (chdir(dirs[i]) && (errno != ENOENT || mkdir(dirs[i], 0700) || chdir(dirs[i])))
            return 2;
    }
    char tmp[] = "report-XXXXXX";
    int fd = mkstemp(tmp);
    if (fd < 0 || dup2(fd, STDOUT_FILENO) < 0 || dup2(fd, STDERR_FILENO) < 0)
        return 4;
    if (fd > STDERR_FILENO)
        close(fd);
    setbuf(stdout, NULL);
    struct rlimit zero = {0, 0};
    setrlimit(RLIMIT_CORE, &zero);
    status();
    const char *paths[] = {
        "/usr/bin/bwrap", "/proc/self/ns/user", "/proc/self/ns/mnt", "/proc/self/ns/pid",
#ifndef PROBE_PORTABLE
        "/dev", "/dev/__properties__", "/dev/__properties__/property_info",
        "/dev/socket/property_service", "/dev/binder", "/dev/binderfs", "/dev/ashmem",
        "/system", "/system/build.prop", "/system/bin/linker", "/system/bin/linker64",
        "/system/bin/getprop", "/system/bin/app_process32", "/system/bin/app_process64",
        "/system/framework/framework.jar", "/system/framework/core-oj.jar",
        "/apex/com.android.runtime/javalib/core-oj.jar", "/apex/com.android.runtime/lib64/libart.so",
        "/apex", "/apex/com.android.runtime/bin/linker", "/apex/com.android.runtime/bin/linker64",
        "/apex/com.android.art", "/linkerconfig/ld.config.txt", "/data", "/tmp",
#endif
        LINKER, GUEST, LIB "/libc.so"
    };
    for (unsigned i = 0; i < sizeof(paths) / sizeof(*paths); ++i)
        inspect(paths[i]);
#ifndef PROBE_PORTABLE
    int prop = open("/dev/__properties__/property_info", O_RDONLY | O_CLOEXEC);
    result("property_info read-only open", prop);
    if (prop >= 0)
        close(prop);
#endif
    child("user_ns", CLONE_NEWUSER, NULL);
    child("mount_ns", CLONE_NEWNS, NULL);
    child("pid_ns", CLONE_NEWPID, NULL);
    child("user_mount_ns", CLONE_NEWUSER | CLONE_NEWNS, NULL);
    child("file_shared", 0, test_file);
    child("memfd_shared", 0, test_memfd);
    child("socketpair", 0, test_ipc);
    child("wipeonfork", 0, test_wipe);
    child("personality_query", 0, query_personality);
#ifdef PROBE_PORTABLE
    child("portable", 0, test_guest);
#ifdef PROBE_MULTILIB
    child("portable64", 0, test_guest64);
#endif
#ifdef PROBE_ART
    child("portable_art", 0, test_dex);
#ifdef PROBE_MULTILIB
    child("portable_art64", 0, test_dex64);
#endif
#endif
#ifdef PROBE_FRAMEWORK
#ifdef PROBE_MULTILIB
    child("framework64", 0, test_framework64);
#endif
#ifdef PROBE_WINDOW
    int failed = window(argc, argv);
    printf("window exit=%d\n", failed);
#else
    child("framework", 0, test_framework);
#endif
#endif
#else
    child("platform_getprop", 0, platform_properties);
    child("platform_linker", 0, platform_guest);
#ifdef PROBE_MULTILIB
    child("platform_linker64", 0, platform_guest64);
#endif
    child("original_linker_help", 0, test_help);
    child("original_linker", 0, test_guest);
#ifdef PROBE_MULTILIB
    child("original_linker64", 0, test_guest64);
#endif
#endif
    puts("complete");
    if (rename(tmp, "report.txt")) return 5;
#ifdef PROBE_WINDOW
    return failed;
#else
    return 0;
#endif
}
