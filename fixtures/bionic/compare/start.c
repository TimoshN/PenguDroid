#include "launch.h"

int main(void)
{
    if (pd_prepare_runtime("/opt/app/data/lib")) {
        perror("private runtime");
        return 2;
    }
    execl("/qemu", "qemu", "-E", "LD_PRELOAD=libpdplatform.so",
          "/opt/app/libexec/pd-linker", "/opt/app/libexec/run", NULL);
    perror("start QEMU");
    return 1;
}
