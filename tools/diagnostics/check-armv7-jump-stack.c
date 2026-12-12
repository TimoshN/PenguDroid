/* Load the actual ARMv7 shim with the host loader's --preload option. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

_Static_assert(sizeof(void *) == 4, "ARM32 probe");
typedef int (*save_fn)(void *, int);
typedef void (*jump_fn)(void *, int);

struct observation {
    int32_t sp_delta;
    uint32_t guard;
    int32_t result;
};

/* Mirror a decoder frame that accesses a guard relative to SP after a
 * successful non-local return. Print the actual SP delta even on an old
 * shim, then restore the real frame base so the diagnostic can report it. */
extern void check_stack(save_fn, jump_fn, void *, struct observation *);
__asm__(
    ".syntax unified\n.arm\n.text\n"
    ".balign 4\n.global check_stack\n.type check_stack,%function\n"
    "check_stack:\n"
    " push {r4-r8, lr}\n"
    " sub sp, sp, #4096\n"
    " sub sp, sp, #8\n"
    " mov r4, sp\n"
    " mov r5, r1\n"
    " mov r6, r2\n"
    " mov r7, r3\n"
    " add r8, sp, #4096\n"
    " ldr r1, =0xc001cafe\n"
    " str r1, [r8, #4]\n"
    " ldr r1, =0x0badf00d\n"
    " str r1, [r8]\n"
    " mov r3, r0\n"
    " mov r0, r6\n"
    " mov r1, #1\n"
    " blx r3\n"
    " cmp r0, #0\n"
    " bne 1f\n"
    " mov r0, r6\n"
    " mov r1, #2\n"
    " blx r5\n"
    " udf #0\n"
    "1:\n"
    " sub r1, sp, r4\n"
    " add r2, sp, #4096\n"
    " ldr r2, [r2, #4]\n"
    " str r1, [r7, #0]\n"
    " str r2, [r7, #4]\n"
    " str r0, [r7, #8]\n"
    " add sp, r4, #4096\n"
    " add sp, sp, #8\n"
    " pop {r4-r8, pc}\n"
    ".size check_stack, .-check_stack\n.ltorg\n");

int main(void) {
    static const char *names[][2] = {
        {"setjmp", "longjmp"}, {"_setjmp", "_longjmp"}, {"sigsetjmp", "siglongjmp"},
    };
    int failed = 0;
    for (unsigned i = 0; i < sizeof(names) / sizeof(*names); ++i) {
        save_fn save = (save_fn)dlvsym(RTLD_DEFAULT, names[i][0], "LIBC");
        jump_fn jump = (jump_fn)dlvsym(RTLD_DEFAULT, names[i][1], "LIBC");
        if (!save || !jump) {
            fputs("ARMv7 Bionic jump exports unavailable\n", stderr);
            return 2;
        }
        _Alignas(8) uint32_t env[64] = {0};
        struct observation o = {0};
        check_stack(save, jump, env, &o);
        printf("%s/%s: returned=%d sp_delta=%d guard=%08x\n",
               names[i][0], names[i][1], o.result, o.sp_delta, o.guard);
        failed |= o.result != 2 || o.sp_delta != 0 || o.guard != UINT32_C(0xc001cafe);
    }
    return failed;
}
