// QEMU-only smoke test of the actual display protocol, without gestures.
// No screenshots or application data leave the disposable mount namespace.
#define _GNU_SOURCE
#define PD_TEST_QEMU
#define PD_DATA "/opt/app/data"
#include "framework/framework.h"
#include <stdint.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/wait.h>

// A status-bar gradient alone is nonuniform but is not app content.
// Check every row: a short label may be the only content near the top.
static int detail_rows(const uint32_t *pixels)
{
    int rows = 0;
    for (int y = 0; y < 720; ++y) {
        const uint32_t *row = pixels + y * 480;
        uint32_t first = row[0] >> 24 ? row[0] : 0;
        for (int x = 1; x < 480; ++x) {
            uint32_t color = row[x] >> 24 ? row[x] : 0;
            if (color != first) {
                ++rows;
                break;
            }
        }
    }
    return rows;
}

int main(void)
{
    const size_t count = 480 * 720;
    const size_t size = count * sizeof(uint32_t);
    int pair[2];
    int memory = memfd_create("frame", MFD_CLOEXEC | MFD_ALLOW_SEALING);
    if (memory < 0 || ftruncate(memory, size) ||
            fcntl(memory, F_ADD_SEALS, F_SEAL_GROW | F_SEAL_SHRINK | F_SEAL_SEAL) ||
            socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0, pair))
        return 125;
    const uint32_t *pixels = mmap(NULL, size, PROT_READ, MAP_SHARED, memory, 0);
    if (pixels == MAP_FAILED) return 125;
    pid_t pid = fork();
    if (pid < 0) return 125;
    if (!pid) {
        close(pair[0]);
        if (dup2(memory, 196) < 0 || dup2(pair[1], 197) < 0) _exit(125);
        pd_run_framework(PD_DATA "/lib", "/opt/app/libexec/ld", "/opt/app/libexec/pd-process", 1);
        _exit(127);
    }
    close(pair[1]);
    close(memory);
    int frames = 0, detailed = 0;
    for (; frames < 3; ++frames) {
        char c;
        if (frames) usleep(500000);
        if (send(pair[0], "N", 1, MSG_NOSIGNAL) != 1 ||
                recv(pair[0], &c, 1, MSG_TRUNC) != 1 || c != 'F') break;
        // The guest waits for another request before writing again.
        int rows = detail_rows(pixels);
        if (rows > 0) ++detailed;
        printf("display: frame=%d detail_rows=%d\n", frames + 1, rows);
        fflush(stdout);
    }
    send(pair[0], "Q", 1, MSG_NOSIGNAL);
    int status;
    if (waitpid(pid, &status, 0) != pid) return 125;
    int rc = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
    printf("display: frames=%d detailed=%d child_status=%d\n", frames, detailed, rc);
    if (rc) return rc;
    return frames == 3 && detailed > 0 ? 0 : 1;
}
