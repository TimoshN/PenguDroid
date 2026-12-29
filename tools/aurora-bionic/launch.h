// Startup contract for the signed, read-only native runtime. Call in a
// dedicated child only. No mounts, host loader environment or shell.
#pragma once
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <unistd.h>

#define PD_RUNTIME_DIR_FD 198

static int pd_checked_file(int dir, const char *name)
{
    struct stat st;
    if (fstatat(dir, name, &st, AT_SYMLINK_NOFOLLOW) < 0)
        return -1;
    if (!S_ISREG(st.st_mode) || st.st_uid || st.st_gid || (st.st_mode & 022) || !st.st_size) {
        errno = EACCES;
        return -1;
    }
    return 0;
}

static int pd_prepare_runtime(const char *dir)
{
    int fd = open(dir, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (fd < 0)
        return -1;
    struct stat st;
    if (fstat(fd, &st) < 0)
        return -1;
    if (st.st_uid || st.st_gid || (st.st_mode & 022)) {
        errno = EACCES;
        return -1;
    }
    const char *files[] = {"p", "ld", "libc.so", "libdl.so", "libm.so", "libdl_android.so"};
    for (unsigned i = 0; i < sizeof(files) / sizeof(*files); ++i)
        if (pd_checked_file(fd, files[i]))
            return -1;
    if (fd == PD_RUNTIME_DIR_FD)
        return fcntl(fd, F_SETFD, 0);
    if (fcntl(PD_RUNTIME_DIR_FD, F_GETFD) != -1 || errno != EBADF) {
        errno = EBUSY;
        return -1;
    }
    if (dup2(fd, PD_RUNTIME_DIR_FD) < 0)
        return -1;
    close(fd);
    if (stat("/proc/self/fd/198", &st) < 0)
        return -1;
    return 0;
}
