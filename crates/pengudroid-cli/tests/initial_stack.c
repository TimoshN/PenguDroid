// Native process-entry probe. Run under the target loader with extra arguments.
#include <stdint.h>
#include <stdio.h>
#include <sys/auxv.h>

int main(int argc, char **argv, char **envp) {
    // Read the ABI word by address, not a C index before the argv array.
    const uintptr_t *start = (const uintptr_t *)((uintptr_t)argv - sizeof(uintptr_t));
    if (*start != (uintptr_t)argc) {
        fprintf(stderr, "argc overwritten before main (%d arguments)\n", argc);
        return 1;
    }
    if (argv[argc] || &argv[argc + 1] != envp)
        return 2;
    while (*envp)
        ++envp;
    const uintptr_t *aux = (const uintptr_t *)(envp + 1);
    for (; aux[0] != AT_NULL; aux += 2)
        if (aux[0] == AT_PAGESZ)
            return aux[1] == getauxval(AT_PAGESZ) ? 0 : 3;
    return 4;
}
