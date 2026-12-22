//! ARM EABI: Elf32_Rel encodes the symbol in the upper 24 bits. The
//! addend, where applicable, is the original word at the relocation site.
use super::imp::Reloc;
pub(super) use libc::{Elf32_Ehdr as Ehdr, Elf32_Phdr as Phdr, Elf32_Rel as Rel, Elf32_Sym as Sym};

pub(super) const CLASS: u8 = 1;
pub(super) const MACHINE: u16 = 40;
pub(super) const NAME: &str = "ARM ELF32";
pub(super) const DT_RELOC: isize = 17; // DT_REL
pub(super) const DT_RELOCSZ: isize = 18;
pub(super) const DT_RELOCENT: isize = 19;
pub(super) const PT_ARM_EXIDX: u32 = 0x7000_0001;

pub(super) fn decode(r: &Rel) -> (Reloc, usize) {
    let kind = match r.r_info & 0xff {
        0 => Reloc::None,
        2 => Reloc::Absolute,
        3 => Reloc::PcRelative,
        17 => Reloc::TlsModule,
        18 => Reloc::TlsOffset,
        19 => Reloc::TlsStatic,
        21 => Reloc::Global,
        22 => Reloc::JumpSlot,
        23 => Reloc::Relative,
        160 => Reloc::IRelative,
        other => Reloc::Unsupported(other),
    };
    (kind, (r.r_info >> 8) as usize)
}

pub(super) fn addend(_: &Rel, kind: Reloc, original: usize) -> usize {
    // In particular, a PLT slot can initially point back into the PLT.
    // Bionic replaces it with the resolved address, including its Thumb bit.
    match kind {
        Reloc::Absolute
        | Reloc::PcRelative
        | Reloc::Relative
        | Reloc::IRelative
        | Reloc::TlsOffset => original,
        _ => 0,
    }
}
