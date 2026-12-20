//! ARM64 guests may resolve libc through its ELF dynamic symbols rather
//! than through the global linker namespace. Export these ABI-identical
//! functions on the Bionic provider itself. Bind each tail call explicitly
//! to glibc: no dlsym/allocator recursion, no second heap, and no change to
//! host references carrying a GLIBC version.

std::arch::global_asm!(
    r#"
    .text
    .macro pd_libc_forward name
    .symver pd_host_\name, \name@GLIBC_2.17
    .p2align 2
    .global pd_guest_\name
    .type pd_guest_\name, %function
pd_guest_\name:
    hint #34 // BTI c, also valid on CPUs without BTI
    b pd_host_\name
    .size pd_guest_\name, .-pd_guest_\name
    .symver pd_guest_\name, \name@@LIBC
    .endm
    pd_libc_forward read
    pd_libc_forward close
    pd_libc_forward lseek
    pd_libc_forward malloc
    pd_libc_forward free
    pd_libc_forward munmap
    pd_libc_forward mprotect
    pd_libc_forward strstr
    .purgem pd_libc_forward
"#
);
