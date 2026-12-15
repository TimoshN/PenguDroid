/* ELF TLS slots 2..7, immediately after the GNU AArch64 TCB. */
SECTIONS {
  .pengudroid_bionic_tls : { KEEP(*(.pengudroid_bionic_tls)) }
}
INSERT BEFORE .tdata;
ASSERT(SIZEOF(.pengudroid_bionic_tls) == 48, "missing AArch64 Bionic TLS prefix");
ASSERT((ADDR(.pengudroid_bionic_tls) % 16) == 0, "misaligned AArch64 Bionic TLS prefix");
ASSERT(ALIGNOF(.tdata) <= 16 && ALIGNOF(.tbss) <= 16, "review AArch64 Bionic TLS layout: over-aligned ELF TLS");
