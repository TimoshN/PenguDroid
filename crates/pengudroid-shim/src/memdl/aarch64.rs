//! AArch64: Elf64_Rela carries a separate signed addend.
use super::imp::Reloc;
pub(super) use libc::{
    Elf64_Ehdr as Ehdr, Elf64_Phdr as Phdr, Elf64_Rela as Rel, Elf64_Sym as Sym,
};

pub(super) const CLASS: u8 = 2;
pub(super) const MACHINE: u16 = 183;
pub(super) const NAME: &str = "AArch64 ELF64";
pub(super) const DT_RELOC: isize = 7; // DT_RELA
pub(super) const DT_RELOCSZ: isize = 8;
pub(super) const DT_RELOCENT: isize = 9;

pub(super) fn decode(r: &Rel) -> (Reloc, usize) {
    let kind = match r.r_info as u32 {
        0 => Reloc::None,
        257 => Reloc::Absolute,
        1024 => Reloc::Copy,
        1025 => Reloc::Global,
        1026 => Reloc::JumpSlot,
        1027 => Reloc::Relative,
        1028 => Reloc::TlsModule,
        1029 => Reloc::TlsOffset,
        1030 => Reloc::TlsStatic,
        1031 => Reloc::TlsDesc,
        1032 => Reloc::IRelative,
        other => Reloc::Unsupported(other),
    };
    (kind, (r.r_info >> 32) as usize)
}

pub(super) fn addend(r: &Rel, _: Reloc, _: usize) -> usize {
    r.r_addend as usize
}
