#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdlib.h>
#include <unistd.h>

#ifdef GUEST_DSO
// A loader finalizer, not an atexit registration.
__attribute__((destructor)) static void finalizer(void) {
    if (write(STDOUT_FILENO, "fini\n", 5) != 5) _exit(7);
}

void guest_exit(void) {
    void (*fn)(int) = dlsym(RTLD_DEFAULT, "exit");
    if (!fn || dlvsym(RTLD_DEFAULT, "exit", "LIBC") != (void *)fn)
        _exit(3);
    fn(37);
}

__attribute__((constructor)) static void init(void) {
    switch (getenv("PROBE_ENTRY")[0]) {
    case 'h': exit(37);  // linked against exit@GLIBC_*
    case 'g': guest_exit(); break;
    }
}
#else
int main(int argc, char **argv) {
    void *(*load)(const char *, int) = dlsym(RTLD_DEFAULT, "__loader_dlopen");
    if (argc != 2 || !load) return 2;
    void *handle = load(argv[1], RTLD_NOW);
    if (!handle) return 4;
    void (*after_load)(void) = dlsym(handle, "guest_exit");
    if (!after_load) return 5;
    after_load();
    return 6;
}
#endif
