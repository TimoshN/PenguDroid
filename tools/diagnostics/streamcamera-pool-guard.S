/* Scratch AArch64 interposer. This is not linked into PenguDroid.
 * The validated caller holds the pool lock and has the callback buffer in
 * x21. x8 is the AAPCS64 indirect shared_ptr result address.
 */
.text
.p2align 2
.global _ZN6Aurora12StreamCamera22DroidGraphicBufferPool4Item7acquireEi
.type _ZN6Aurora12StreamCamera22DroidGraphicBufferPool4Item7acquireEi, %function
_ZN6Aurora12StreamCamera22DroidGraphicBufferPool4Item7acquireEi:
    .cfi_startproc
    stp x29, x30, [sp, #-48]!
    .cfi_def_cfa_offset 48
    .cfi_offset x29, -48
    .cfi_offset x30, -40
    mov x29, sp
    stp x0, x1, [sp, #16]
    str x8, [sp, #32]
    mov x1, x21
    mov x2, x30
    bl pool_guard_target
    mov x16, x0
    ldp x0, x1, [sp, #16]
    ldr x8, [sp, #32]
    ldp x29, x30, [sp], #48
    .cfi_restore x29
    .cfi_restore x30
    .cfi_def_cfa_offset 0
    cbz x16, 1f
    br x16
1:
    stp xzr, xzr, [x8]
    mov x0, x8
    ret
    .cfi_endproc
.size _ZN6Aurora12StreamCamera22DroidGraphicBufferPool4Item7acquireEi, .-_ZN6Aurora12StreamCamera22DroidGraphicBufferPool4Item7acquireEi
.section .note.GNU-stack,"",%progbits
