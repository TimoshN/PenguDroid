// Android native code may walk the initial Linux stack from argc to auxv.
// ARM glibc's _start pops argc into r1, then reuses that word for the
// seventh __libc_start_main argument (stack_end). AArch64 passes it in x6
// and needs no fix. Keep the system CRT, including its init/fini callbacks.
.syntax unified
.pushsection .text.pengudroid_start, "ax", %progbits
.thumb
.balign 2
.global __wrap___libc_start_main
.hidden __wrap___libc_start_main
.type __wrap___libc_start_main, %function
.thumb_func
__wrap___libc_start_main:
    // r0..r3 = main, argc, argv, init. Only adjust the known overlap.
    add ip, sp, #12
    cmp ip, r2
    bne 1f
    // Move fini, rtld_fini and stack_end down two words, retaining AAPCS
    // alignment and leaving argv, envp and the auxiliary vector in place.
    sub sp, sp, #8
    ldr ip, [sp, #8]
    str ip, [sp]
    ldr ip, [sp, #12]
    str ip, [sp, #4]
    ldr ip, [sp, #16]
    str ip, [sp, #8]
    str r1, [sp, #16]
1:
    b __real___libc_start_main
.size __wrap___libc_start_main, .-__wrap___libc_start_main
.popsection
.pushsection .note.GNU-stack, "", %progbits
.popsection
