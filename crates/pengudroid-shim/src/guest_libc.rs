//! ARM guests may resolve libc through its ELF dynamic symbols rather
//! than through the global linker namespace. Export these ABI-identical
//! functions on the Bionic provider itself. Bind each tail call explicitly
//! to glibc: no dlsym/allocator recursion, no second heap, and no change to
//! host references carrying a GLIBC version.

// Use the host version for each ABI. Only forward integer/pointer calls:
// floating-point arguments have different PCS on Android arm and armhf.
#[cfg(target_arch = "arm")]
std::arch::global_asm!(
    r#"
    .syntax unified
    .pushsection .text.pd_guest_libc, "ax", %progbits
    .arm
    .macro pd_libc_forward name, host, guest
    .symver pd_host_\name, \name@\host
    .p2align 2
    .global pd_guest_\name
    .type pd_guest_\name, %function
pd_guest_\name:
    b pd_host_\name
    .size pd_guest_\name, .-pd_guest_\name
    .symver pd_guest_\name, \name@@\guest
    .endm
"#,
    include_str!(concat!(env!("OUT_DIR"), "/guest-libc.inc")),
    r#"
    .purgem pd_libc_forward
    .popsection
"#
);

#[cfg(target_arch = "aarch64")]
std::arch::global_asm!(
    r#"
    .text
    .macro pd_libc_forward name, host, guest
    .symver pd_host_\name, \name@\host
    .p2align 2
    .global pd_guest_\name
    .type pd_guest_\name, %function
pd_guest_\name:
    hint #34 // BTI c, also valid on CPUs without BTI
    b pd_host_\name
    .size pd_guest_\name, .-pd_guest_\name
    .symver pd_guest_\name, \name@@\guest
    .endm
"#,
    include_str!(concat!(env!("OUT_DIR"), "/guest-libc.inc")),
    r#"
    .purgem pd_libc_forward
"#
);
