// Bionic's AArch64 slots 2..7 are addressed directly from TPIDR_EL0 by
// Android libraries. A GNU main executable normally gets static TLS from
// TP+16, so without this prefix those loads/stores alias Rust's own TLS.
// Keep slots 0 and 1 (the GNU TCB) untouched. The linker script puts these
// actual TLS bytes first; mere alignment can leave a hole GNU ld.so reuses.
#[cfg(all(target_os = "linux", target_env = "gnu", target_arch = "aarch64"))]
core::arch::global_asm!(
    ".pushsection .pengudroid_bionic_tls, \"awT\", %progbits",
    ".balign 16",
    ".zero 48",
    ".popsection",
);
