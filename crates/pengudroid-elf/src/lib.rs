//! Minimal ELF reader: what does a shared library *import* and *export*?
//!
//! PenguDroid needs this to answer a concrete question for the native-library
//! milestone: given an Android `.so`, which Bionic symbols does it require, and
//! how many of them does the translation shim already provide? The answer
//! determines whether the library can be `dlopen`ed at all.
//!
//! Reads the section table and the dynamic symbol and dependency tables in
//! little-endian ELF32 and ELF64 (the shapes used by Android). No external
//! dependencies and no `unsafe`. Import and dependency inspection reports
//! names without emulating the dynamic linker's resolution.

#![forbid(unsafe_code)]

use std::fmt;

/// ELF class (word size).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Elf32,
    Elf64,
}

/// The dynamic symbols of one ELF object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElfInfo {
    pub class: Class,
    /// `e_machine` (e.g. 0x28 = AArch64, 0x03 = x86, 0xB7 = AArch64...).
    pub machine: u16,
    /// Symbols referenced but not defined here (`SHN_UNDEF`).
    pub imports: Vec<String>,
    /// Symbols defined here and exported (non-`SHN_UNDEF`, non-local).
    pub exports: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElfError(pub String);

impl fmt::Display for ElfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ElfError {}

type Result<T> = std::result::Result<T, ElfError>;

fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(ElfError(msg.into()))
}

fn rd_u16(d: &[u8], o: usize) -> Result<u16> {
    let b = d
        .get(o..o + 2)
        .ok_or_else(|| ElfError("truncated u16".into()))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn rd_u32(d: &[u8], o: usize) -> Result<u32> {
    let b = d
        .get(o..o + 4)
        .ok_or_else(|| ElfError("truncated u32".into()))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn rd_u64(d: &[u8], o: usize) -> Result<u64> {
    let b = d
        .get(o..o + 8)
        .ok_or_else(|| ElfError("truncated u64".into()))?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

/// Read a NUL-terminated string from a string table.
fn strz(d: &[u8], o: usize) -> Result<String> {
    if o >= d.len() {
        return err("string offset out of range");
    }
    let end = d[o..]
        .iter()
        .position(|&b| b == 0)
        .map(|p| o + p)
        .unwrap_or(d.len());
    Ok(String::from_utf8_lossy(&d[o..end]).into_owned())
}

/// A section header, normalised across classes.
struct Section {
    sh_type: u32,
    offset: u64,
    size: u64,
    link: u32,
    entsize: u64,
}

const SHT_DYNSYM: u32 = 11;
/// `.gnu.version` (symbol version indices).
const SHT_GNU_VERSYM: u32 = 0x6FFF_FFFF;
/// `.gnu.version_r` (version requirements, `DT_VERNEED`).
const SHT_GNU_VERNEED: u32 = 0x6FFF_FFFE;
/// `VER_FLG_WEAK`: a version requirement glibc is allowed to ignore.
const VER_FLG_WEAK: u16 = 0x2;
const SHN_UNDEF: u16 = 0;
/// `st_info` binding values we consider "exported".
const STB_GLOBAL: u8 = 1;
const STB_WEAK: u8 = 2;

fn sections(d: &[u8]) -> Result<(Class, Vec<Section>)> {
    if d.len() < 16 || &d[0..4] != b"\x7fELF" {
        return err("not an ELF file");
    }
    let class = match d[4] {
        1 => Class::Elf32,
        2 => Class::Elf64,
        other => return err(format!("unknown ELF class {other}")),
    };
    if d[5] != 1 {
        return err("only little-endian ELF is supported");
    }

    let (shoff, shentsize, shnum, min_entsize) = match class {
        Class::Elf64 => (rd_u64(d, 0x28)?, rd_u16(d, 0x3A)?, rd_u16(d, 0x3C)?, 64),
        Class::Elf32 => (
            u64::from(rd_u32(d, 0x20)?),
            rd_u16(d, 0x2E)?,
            rd_u16(d, 0x30)?,
            40,
        ),
    };
    if shoff == 0 || shnum == 0 || shentsize < min_entsize {
        return err("ELF has no valid section header table");
    }
    let (shentsize, shnum) = (usize::from(shentsize), usize::from(shnum));
    let shoff = usize::try_from(shoff).map_err(|_| ElfError("section offset out of range".into()))?;
    let table_size = shentsize
        .checked_mul(shnum)
        .ok_or_else(|| ElfError("section table too large".into()))?;
    if table_size > d.len().saturating_sub(shoff) {
        return err("truncated section header table");
    }

    let mut sections = Vec::with_capacity(shnum);
    for i in 0..shnum {
        let base = shoff + i * shentsize;
        let s = match class {
            Class::Elf64 => Section {
                sh_type: rd_u32(d, base + 4)?,
                offset: rd_u64(d, base + 24)?,
                size: rd_u64(d, base + 32)?,
                link: rd_u32(d, base + 40)?,
                entsize: rd_u64(d, base + 56)?,
            },
            Class::Elf32 => Section {
                sh_type: rd_u32(d, base + 4)?,
                offset: rd_u32(d, base + 16)? as u64,
                size: rd_u32(d, base + 20)? as u64,
                link: rd_u32(d, base + 24)?,
                entsize: rd_u32(d, base + 36)? as u64,
            },
        };
        sections.push(s);
    }
    Ok((class, sections))
}

/// Parse an in-memory ELF image.
pub fn parse(d: &[u8]) -> Result<ElfInfo> {
    let (class, sections) = sections(d)?;
    let machine = rd_u16(d, 0x12)?;
    let Some(dynsym) = sections.iter().find(|s| s.sh_type == SHT_DYNSYM) else {
        return err("no .dynsym section (stripped or not a dynamic object)");
    };
    let strtab_idx = dynsym.link as usize;
    let strtab = sections
        .get(strtab_idx)
        .ok_or_else(|| ElfError("bad .dynsym sh_link".into()))?;

    let sym_size = match class {
        Class::Elf64 => 24,
        Class::Elf32 => 16,
    };
    let entsize = if dynsym.entsize == 0 {
        sym_size as u64
    } else {
        dynsym.entsize
    };
    let count = (dynsym.size / entsize) as usize;
    let str_base = strtab.offset as usize;

    let mut imports = Vec::new();
    let mut exports = Vec::new();
    for i in 0..count {
        let sym = dynsym.offset as usize + i * entsize as usize;
        let (name_off, info, shndx) = match class {
            Class::Elf64 => (
                rd_u32(d, sym)?,
                d.get(sym + 4).copied().unwrap_or(0),
                rd_u16(d, sym + 6)?,
            ),
            Class::Elf32 => (
                rd_u32(d, sym)?,
                d.get(sym + 12).copied().unwrap_or(0),
                rd_u16(d, sym + 14)?,
            ),
        };
        if name_off == 0 {
            continue; // index 0 / anonymous
        }
        let name = strz(d, str_base + name_off as usize)?;
        if name.is_empty() {
            continue;
        }
        if shndx == SHN_UNDEF {
            imports.push(name);
        } else {
            let bind = info >> 4;
            if bind == STB_GLOBAL || bind == STB_WEAK {
                exports.push(name);
            }
        }
    }

    imports.sort();
    imports.dedup();
    exports.sort();
    exports.dedup();

    Ok(ElfInfo {
        class,
        machine,
        imports,
        exports,
    })
}

/// Report the `DT_NEEDED` entries of an ELF object, in declaration order.
pub fn needed_libraries(d: &[u8]) -> Result<Vec<String>> {
    let (class, sections) = sections(d)?;
    let Some(dynamic) = sections.iter().find(|s| s.sh_type == SHT_DYNAMIC) else {
        return Ok(Vec::new());
    };
    let contents = |s: &Section| -> Result<&[u8]> {
        let end = s.offset
            .checked_add(s.size)
            .filter(|&end| end <= d.len() as u64)
            .ok_or_else(|| ElfError("truncated ELF section".into()))?;
        Ok(&d[s.offset as usize..end as usize])
    };
    let strings = sections
        .get(dynamic.link as usize)
        .ok_or_else(|| ElfError("bad .dynamic sh_link".into()))?;
    let strings = contents(strings)?;
    let word = if class == Class::Elf64 { 8 } else { 4 };
    let entries = contents(dynamic)?;
    if entries.len() % (word * 2) != 0 {
        return err("truncated dynamic table entry");
    }
    let mut needed = Vec::new();
    for entry in entries.chunks_exact(word * 2) {
        let read_word = |at| match class {
            Class::Elf64 => rd_u64(entry, at),
            Class::Elf32 => rd_u32(entry, at).map(u64::from),
        };
        match read_word(0)? {
            0 => break, // DT_NULL
            1 => {
                // DT_NEEDED
                let offset = usize::try_from(read_word(word)?)
                    .map_err(|_| ElfError("dependency name offset out of range".into()))?;
                let tail = strings.get(offset..)
                    .ok_or_else(|| ElfError("dependency name outside string table".into()))?;
                let name = std::ffi::CStr::from_bytes_until_nul(tail)
                    .map_err(|_| ElfError("unterminated dependency name".into()))?;
                needed.push(name.to_string_lossy().into_owned());
            }
            _ => {}
        }
    }
    Ok(needed)
}

/// Parse an ELF file from disk.
pub fn read_file(path: &str) -> Result<ElfInfo> {
    let data = std::fs::read(path).map_err(|e| ElfError(format!("cannot read {path}: {e}")))?;
    parse(&data)
}

impl Class {
    pub fn bits(self) -> u32 {
        match self {
            Class::Elf32 => 32,
            Class::Elf64 => 64,
        }
    }
}

/// Human-readable machine name for common `e_machine` values.
pub fn machine_name(m: u16) -> &'static str {
    match m {
        0x02 => "sparc",
        0x03 => "x86",
        0x08 => "mips",
        0x14 => "powerpc",
        0x28 => "arm",
        0x3E => "x86-64",
        0xB7 => "aarch64",
        0xF3 => "risc-v",
        _ => "unknown",
    }
}

/// Android's packed-relocation section types and dynamic tags.
const SHT_ANDROID_REL: u32 = 0x6000_0001;
const SHT_ANDROID_RELA: u32 = 0x6000_0002;
const SHT_RELA: u32 = 4;
const SHT_DYNAMIC: u32 = 6;
const SHT_REL: u32 = 9;
const DT_RELA: i64 = 7;
const DT_RELASZ: i64 = 8;
const DT_REL: i64 = 17;
const DT_RELSZ: i64 = 18;
const DT_RELACOUNT: u64 = 0x6fff_fff9;
const DT_RELCOUNT: u64 = 0x6fff_fffa;
const DT_ANDROID_REL: i64 = 0x6000_000f;
const DT_ANDROID_RELSZ: i64 = 0x6000_0010;
const DT_ANDROID_RELA: i64 = 0x6000_0011;
const DT_ANDROID_RELASZ: i64 = 0x6000_0012;
const DT_RELR: i64 = 0x24;
const DT_RELRSZ: i64 = 0x23;
const DT_RELRENT: i64 = 0x25;
const DT_ANDROID_RELR: i64 = 0x6fff_e000;
const DT_ANDROID_RELRSZ: i64 = 0x6fff_e001;
const DT_ANDROID_RELRENT: i64 = 0x6fff_e003;
const SHT_RELR: u32 = 0x13;
const SHT_ANDROID_RELR: u32 = 0x6fff_ff00;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;

/// `RELOCATION_GROUPED_BY_INFO_FLAG` — every relocation in the group shares one
/// `r_info`.
const GROUPED_BY_INFO: i64 = 1;
/// `RELOCATION_GROUPED_BY_OFFSET_DELTA_FLAG` — offsets advance by a fixed delta.
const GROUPED_BY_OFFSET_DELTA: i64 = 2;
/// `RELOCATION_GROUPED_BY_ADDEND_FLAG` — the group shares one addend delta.
const GROUPED_BY_ADDEND: i64 = 4;
/// `RELOCATION_GROUP_HAS_ADDEND_FLAG` — the group's relocations carry addends.
const HAS_ADDEND: i64 = 8;

/// A cursor over a signed LEB128 stream.
struct SlebReader<'a> {
    d: &'a [u8],
    pos: usize,
}

impl SlebReader<'_> {
    fn read(&mut self) -> Result<i64> {
        let mut result: i64 = 0;
        let mut shift: u32 = 0;
        loop {
            let byte = *self
                .d
                .get(self.pos)
                .ok_or_else(|| ElfError("truncated sleb128".into()))?;
            self.pos += 1;
            result |= ((byte & 0x7f) as i64) << shift;
            shift += 7;
            if byte & 0x80 == 0 {
                // Sign-extend from the final byte's bit 6.
                if shift < 64 && byte & 0x40 != 0 {
                    result |= -1i64 << shift;
                }
                return Ok(result);
            }
            if shift >= 64 {
                return err("sleb128 value too long");
            }
        }
    }
}

/// One decoded relocation: `(r_offset, r_info, r_addend)`.
type Reloc = (u64, u64, i64);

/// Decode an Android `APS2` packed-relocation stream.
///
/// The format (see bionic's `linker_reloc_iterators.h`) is a header of
/// `num_relocs` and an initial `r_offset`, then a sequence of *groups*. Each
/// group declares a size and a flag word; depending on the flags the group's
/// `r_info`, offset delta and addend delta are either shared by the whole group
/// or read per relocation. Offsets, `r_info` and addends all accumulate across
/// groups, which is what makes the encoding compact.
///
/// `with_addend` selects the `Elf64_Rela` shape (addends present) over the
/// `Elf32_Rel` one (no addends).
fn decode_aps2(data: &[u8], with_addend: bool) -> Result<Vec<Reloc>> {
    if data.len() < 4 || &data[0..4] != b"APS2" {
        return err("not an APS2 packed relocation stream");
    }
    let mut r = SlebReader { d: data, pos: 4 };
    let num_relocs = usize::try_from(r.read()?)
        .map_err(|_| ElfError("invalid packed relocation count".into()))?;
    let mut reloc_offset = r.read()? as u64;
    let mut reloc_info: u64 = 0;
    let mut reloc_addend: i64 = 0;

    let mut out = Vec::new();
    while out.len() < num_relocs {
        let group_size = usize::try_from(r.read()?)
            .ok()
            .filter(|&size| size > 0 && size <= num_relocs - out.len())
            .ok_or_else(|| ElfError("invalid packed relocation group size".into()))?;
        let group_flags = r.read()?;
        out.try_reserve(group_size)
            .map_err(|_| ElfError("packed relocation group is too large".into()))?;

        let mut group_offset_delta: i64 = 0;
        if group_flags & GROUPED_BY_OFFSET_DELTA != 0 {
            group_offset_delta = r.read()?;
        }
        if group_flags & GROUPED_BY_INFO != 0 {
            reloc_info = r.read()? as u64;
        }

        let grouped_by_addend = group_flags & GROUPED_BY_ADDEND != 0;
        let has_addend = with_addend && group_flags & HAS_ADDEND != 0;
        if has_addend {
            if grouped_by_addend {
                reloc_addend = reloc_addend.wrapping_add(r.read()?);
            }
        } else {
            reloc_addend = 0;
        }

        for _ in 0..group_size {
            if group_flags & GROUPED_BY_OFFSET_DELTA != 0 {
                reloc_offset = reloc_offset.wrapping_add(group_offset_delta as u64);
            } else {
                reloc_offset = reloc_offset.wrapping_add(r.read()? as u64);
            }
            if group_flags & GROUPED_BY_INFO == 0 {
                reloc_info = r.read()? as u64;
            }
            if has_addend && !grouped_by_addend {
                reloc_addend = reloc_addend.wrapping_add(r.read()?);
            }
            out.push((reloc_offset, reloc_info, reloc_addend));
        }
    }
    Ok(out)
}

/// Rewrite Android's packed relocations into the standard `RELA`/`REL` form
/// glibc's dynamic linker understands.
///
/// Android compresses `.rela.dyn` with the `APS2` scheme and tags it
/// `DT_ANDROID_RELA`, a tag glibc does not recognise — so a modern Android `.so`
/// loads with *no* relocations applied and crashes in its first constructor.
///
/// The unpacked table is larger than the packed one, so it cannot be written in
/// place. Instead it is appended at the end of the file together with a **new
/// `PT_LOAD`** that maps it, the program-header table is moved to the end (with
/// one extra entry) and `DT_ANDROID_RELA`/`DT_ANDROID_RELASZ` are retagged as
/// `DT_RELA`/`DT_RELASZ`. A new segment is used rather than extending the last
/// one because that segment usually carries `.bss`, and growing its file size
/// would overwrite the zero-filled tail.
///
/// Returns `None` when the object has no packed relocations (the common case for
/// host binaries and older Android objects), so callers can avoid a copy.
pub fn unpack_android_relocations(d: &[u8]) -> Result<Option<Vec<u8>>> {
    if d.len() < 64 || &d[0..4] != b"\x7fELF" {
        return err("not an ELF file");
    }
    let is64 = match d[4] {
        1 => false,
        2 => true,
        other => return err(format!("unknown ELF class {other}")),
    };
    if d[5] != 1 {
        return err("only little-endian ELF is supported");
    }

    let (phoff, phentsize, phnum, shoff, shentsize, shnum) = if is64 {
        (
            rd_u64(d, 0x20)? as usize,
            rd_u16(d, 0x36)? as usize,
            rd_u16(d, 0x38)? as usize,
            rd_u64(d, 0x28)? as usize,
            rd_u16(d, 0x3A)? as usize,
            rd_u16(d, 0x3C)? as usize,
        )
    } else {
        (
            rd_u32(d, 0x1C)? as usize,
            rd_u16(d, 0x2A)? as usize,
            rd_u16(d, 0x2C)? as usize,
            rd_u32(d, 0x20)? as usize,
            rd_u16(d, 0x2E)? as usize,
            rd_u16(d, 0x30)? as usize,
        )
    };
    // The dynamic linker uses PT_DYNAMIC, not the section headers. Recent
    // Android libraries can label APS2 data SHT_RELA, or omit sections entirely.
    let (segments, dynamic) = load_and_dynamic_segments(d, is64, phoff, phentsize, phnum)?;
    let Some((dyn_off, dyn_size)) = dynamic else {
        return Ok(None);
    };
    let dyn_ent = if is64 { 16 } else { 8 };
    let mut entries = Vec::new();
    for index in 0..dyn_size / dyn_ent {
        let p = dyn_off + index * dyn_ent;
        let (tag, val) = if is64 {
            (rd_u64(d, p)? as i64, rd_u64(d, p + 8)?)
        } else {
            (rd_u32(d, p)? as i32 as i64, rd_u32(d, p + 4)? as u64)
        };
        if tag == 0 {
            break;
        }
        entries.push((p, tag, val));
    }
    let value = |tag| entries.iter().find(|e| e.1 == tag).map(|e| e.2);
    let packed = match (
        (value(DT_ANDROID_RELA), value(DT_ANDROID_RELASZ)),
        (value(DT_ANDROID_REL), value(DT_ANDROID_RELSZ)),
    ) {
        ((Some(addr), Some(size)), (None, None)) => Some((addr, size, true)),
        ((None, None), (Some(addr), Some(size))) => Some((addr, size, false)),
        ((None, None), (None, None)) => None,
        _ => return err("invalid Android packed relocation tags"),
    };
    let relocs = if let Some((addr, size, is_rela)) = packed {
        let off = segment_file_offset(d, &segments, addr, size)?;
        let bytes = &d[off..off + size as usize];
        Some((decode_aps2(bytes, is_rela)?, is_rela))
    } else {
        None
    };

    let mut out = d.to_vec();
    let mut changed = false;

    // The unpacked table is larger than the packed one, so it cannot be written
    // in place: it is appended with a new `PT_LOAD` and the program-header table
    // is moved to the end. A new segment is used rather than extending the last
    // one because that segment usually carries `.bss`, and growing its file size
    // would overwrite the zero-filled tail.
    let mut rela_vaddr: u64 = 0;
    let mut rela_size: u64 = 0;
    let mut rela_off: usize = 0;
    let mut rela_ent: usize = 0;
    let mut rela_is_rela = false;
    if let Some((relocs, is_rela)) = &relocs {
        if !relocs.is_empty() {
            rela_is_rela = *is_rela;
            rela_ent = match (is64, *is_rela) {
                (true, true) => 24,
                (true, false) => 16,
                (false, true) => 12,
                (false, false) => 8,
            };
            rela_size = (relocs.len() * rela_ent) as u64;

            // Collect the loadable segments so the new one can be placed after
            // them.
            let max_vaddr_end = segments.iter().map(|s| s.mem_end).max().unwrap_or(0);

            // Lay out the appended data: [new PHDR table][RELA array].
            while out.len() % 8 != 0 {
                out.push(0);
            }
            let new_phoff = out.len();
            let new_phnum = phnum + 1;
            let phdr_bytes = new_phnum * phentsize;
            out.resize(new_phoff + phdr_bytes, 0);
            while out.len() % 8 != 0 {
                out.push(0);
            }
            rela_off = out.len();
            out.resize(rela_off + rela_size as usize, 0);

            // The new segment maps the whole appended block. Its virtual address
            // is placed past every existing segment, and `p_vaddr - p_offset` is
            // kept a multiple of the page size, which the loader requires.
            let total = (rela_off + rela_size as usize - new_phoff) as u64;
            let p_offset = new_phoff as u64;
            let base = (max_vaddr_end + 0xFFF) & !0xFFF;
            let p_vaddr = base + (p_offset & 0xFFF);
            rela_vaddr = p_vaddr + (rela_off as u64 - p_offset);

            // Copy the original program headers, then append the new PT_LOAD.
            let orig_phdrs = d
                .get(phoff..phoff + phnum * phentsize)
                .ok_or_else(|| ElfError("program header table out of range".into()))?;
            out[new_phoff..new_phoff + phnum * phentsize].copy_from_slice(orig_phdrs);
            let new_ph = new_phoff + phnum * phentsize;
            if is64 {
                w_u32(&mut out, new_ph, PT_LOAD);
                w_u32(&mut out, new_ph + 4, 4); // PF_R
                w_u64(&mut out, new_ph + 8, p_offset);
                w_u64(&mut out, new_ph + 16, p_vaddr);
                w_u64(&mut out, new_ph + 24, p_vaddr);
                w_u64(&mut out, new_ph + 32, total);
                w_u64(&mut out, new_ph + 40, total);
                w_u64(&mut out, new_ph + 48, 0x1000);
            } else {
                w_u32(&mut out, new_ph, PT_LOAD);
                w_u32(&mut out, new_ph + 4, p_offset as u32);
                w_u32(&mut out, new_ph + 8, p_vaddr as u32);
                w_u32(&mut out, new_ph + 12, p_vaddr as u32);
                w_u32(&mut out, new_ph + 16, total as u32);
                w_u32(&mut out, new_ph + 20, total as u32);
                w_u32(&mut out, new_ph + 24, 4); // PF_R
                w_u32(&mut out, new_ph + 28, 0x1000);
            }

            // Write the unpacked relocations.
            for (i, &(r_offset, r_info, r_addend)) in relocs.iter().enumerate() {
                let p = rela_off + i * rela_ent;
                if is64 {
                    w_u64(&mut out, p, r_offset);
                    w_u64(&mut out, p + 8, r_info);
                    if *is_rela {
                        w_u64(&mut out, p + 16, r_addend as u64);
                    }
                } else {
                    w_u32(&mut out, p, r_offset as u32);
                    w_u32(&mut out, p + 4, r_info as u32);
                    if *is_rela {
                        w_u32(&mut out, p + 8, r_addend as u32);
                    }
                }
            }

            // Point the ELF header at the moved program-header table.
            if is64 {
                w_u64(&mut out, 0x20, new_phoff as u64);
                w_u16(&mut out, 0x38, new_phnum as u16);
            } else {
                w_u32(&mut out, 0x1C, new_phoff as u32);
                w_u16(&mut out, 0x2C, new_phnum as u16);
            }
            changed = true;
        }
    }

    // Retag Android's relocation dynamic entries as the standard ones glibc
    // understands. `DT_ANDROID_RELR` carries the standard RELR payload, so only
    // the tag needs changing.
    for (p, tag, val) in entries {
        let (new_tag, new_val) = match tag {
            DT_ANDROID_RELA => (DT_RELA, rela_vaddr),
            DT_ANDROID_RELASZ => (DT_RELASZ, rela_size),
            DT_ANDROID_REL => (DT_REL, rela_vaddr),
            DT_ANDROID_RELSZ => (DT_RELSZ, rela_size),
            DT_ANDROID_RELR => (DT_RELR, val),
            DT_ANDROID_RELRSZ => (DT_RELRSZ, val),
            DT_ANDROID_RELRENT => (DT_RELRENT, val),
            _ => (tag, val),
        };
        if new_tag != tag || new_val != val {
            if is64 {
                w_u64(&mut out, p, new_tag as u64);
                w_u64(&mut out, p + 8, new_val);
            } else {
                w_u32(&mut out, p, new_tag as u32);
                w_u32(&mut out, p + 4, new_val as u32);
            }
            changed = true;
        }
    }

    // Update relocations' section metadata when present, without touching .rel[a].plt.
    if shoff != 0 && shnum != 0 && shentsize != 0 {
        for i in 0..shnum {
            let base = shoff + i * shentsize;
            let sh_type = rd_u32(d, base + 4)?;
            let (addr, size) = if is64 {
                (rd_u64(d, base + 16)?, rd_u64(d, base + 32)?)
            } else {
                (rd_u32(d, base + 12)? as u64, rd_u32(d, base + 20)? as u64)
            };
            if rela_size > 0
                && matches!(
                    sh_type,
                    SHT_ANDROID_RELA | SHT_ANDROID_REL | SHT_RELA | SHT_REL
                )
                && packed.is_some_and(|(a, n, _)| a == addr && n == size)
            {
                let new_type = if rela_is_rela { SHT_RELA } else { SHT_REL };
                w_u32(&mut out, base + 4, new_type);
                if is64 {
                    w_u64(&mut out, base + 16, rela_vaddr);
                    w_u64(&mut out, base + 24, rela_off as u64);
                    w_u64(&mut out, base + 32, rela_size);
                    w_u64(&mut out, base + 56, rela_ent as u64);
                } else {
                    w_u32(&mut out, base + 12, rela_vaddr as u32);
                    w_u32(&mut out, base + 16, rela_off as u32);
                    w_u32(&mut out, base + 20, rela_size as u32);
                    w_u32(&mut out, base + 36, rela_ent as u32);
                }
            } else if sh_type == SHT_ANDROID_RELR {
                w_u32(&mut out, base + 4, SHT_RELR);
            }
        }
    }

    if changed {
        Ok(Some(out))
    } else {
        Ok(None)
    }
}

fn w_u16(d: &mut [u8], o: usize, v: u16) {
    d[o..o + 2].copy_from_slice(&v.to_le_bytes());
}

fn w_u32(d: &mut [u8], o: usize, v: u32) {
    d[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn w_u64(d: &mut [u8], o: usize, v: u64) {
    d[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

#[derive(Clone, Copy)]
struct LoadSegment {
    offset: u64,
    vaddr: u64,
    filesz: u64,
    mem_end: u64,
}

fn load_and_dynamic_segments(
    data: &[u8],
    is64: bool,
    phoff: usize,
    phentsize: usize,
    phnum: usize,
) -> Result<(Vec<LoadSegment>, Option<(usize, usize)>)> {
    if phnum == 0 {
        return Ok((Vec::new(), None));
    }
    let expected_phentsize = if is64 { 56 } else { 32 };
    if phoff == 0 || phentsize < expected_phentsize {
        return err("invalid ELF program-header table");
    }
    if phoff
        .checked_add(phentsize * phnum)
        .is_none_or(|end| end > data.len())
    {
        return err("ELF program-header table out of range");
    }
    let mut segments = Vec::new();
    let mut dynamic = None;
    for i in 0..phnum {
        let base = phoff + i * phentsize;
        let ty = rd_u32(data, base)?;
        if ty != PT_LOAD && ty != PT_DYNAMIC {
            continue;
        }
        let (offset, vaddr, filesz, memsz) = if is64 {
            (
                rd_u64(data, base + 8)?,
                rd_u64(data, base + 16)?,
                rd_u64(data, base + 32)?,
                rd_u64(data, base + 40)?,
            )
        } else {
            (
                rd_u32(data, base + 4)? as u64,
                rd_u32(data, base + 8)? as u64,
                rd_u32(data, base + 16)? as u64,
                rd_u32(data, base + 20)? as u64,
            )
        };
        if ty == PT_LOAD {
            let mem_end = vaddr
                .checked_add(memsz)
                .ok_or_else(|| ElfError("ELF load segment address overflow".into()))?;
            segments.push(LoadSegment {
                offset,
                vaddr,
                filesz,
                mem_end,
            });
        } else {
            if offset
                .checked_add(filesz)
                .is_none_or(|end| end > data.len() as u64)
            {
                return err("PT_DYNAMIC out of range");
            }
            dynamic = Some((offset as usize, filesz as usize));
        }
    }
    Ok((segments, dynamic))
}

fn segment_file_offset(
    d: &[u8],
    segments: &[LoadSegment],
    address: u64,
    length: u64,
) -> Result<usize> {
    for segment in segments {
        let Some(relative) = address.checked_sub(segment.vaddr) else {
            continue;
        };
        let Some(end) = relative.checked_add(length) else {
            continue;
        };
        if end <= segment.filesz {
            let offset = segment
                .offset
                .checked_add(relative)
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| ElfError("ELF virtual address overflows file offset".into()))?;
            let length = usize::try_from(length)
                .map_err(|_| ElfError("ELF mapping length overflows file offset".into()))?;
            if offset.checked_add(length).is_some_and(|end| end <= d.len()) {
                return Ok(offset);
            }
        }
    }
    err(format!(
        "ELF virtual address {address:#x} is not file-backed"
    ))
}

#[derive(Default)]
struct RelocationTable {
    address: Option<u64>,
    size: u64,
    entry_size: Option<u64>,
    count: Option<(usize, u64)>, // offset of the dynamic value and its declared count
}

impl RelocationTable {
    // glibc applies the first DT_REL[A]COUNT records as RELATIVE without
    // inspecting r_info. Some Android DSOs interleave other types, including
    // NONE with r_offset=0. Leave those to the normal type-aware loop.
    fn clamp_relative_count(
        &self,
        out: &mut [u8],
        segments: &[LoadSegment],
        is64: bool,
        stride: u64,
    ) -> Result<()> {
        let Some((offset, declared)) = self.count else {
            return Ok(());
        };
        if declared == 0 {
            return Ok(());
        }
        let relative = match (rd_u16(out, 18)?, is64) {
            (183, true) => 1027,          // R_AARCH64_RELATIVE
            (40, false) => 23,            // R_ARM_RELATIVE
            (62, true) | (3, false) => 8, // R_X86_64_RELATIVE / R_386_RELATIVE
            (243, _) => 3,                // R_RISCV_RELATIVE
            _ => return Ok(()),
        };
        let mut prefix = 0;
        if let Some(address) = self.address.filter(|_| self.size != 0) {
            if self.entry_size.unwrap_or(stride) != stride || self.size % stride != 0 {
                return err("invalid ELF relocation table size or stride");
            }
            let limit = declared.min(self.size / stride);
            let start = segment_file_offset(out, segments, address, limit * stride)?;
            while prefix < limit {
                let entry = start + (prefix * stride) as usize;
                // A plain RELATIVE has symbol index zero in either class.
                let info = if is64 {
                    rd_u64(out, entry + 8)?
                } else {
                    rd_u32(out, entry + 4)? as u64
                };
                if info != relative {
                    break;
                }
                prefix += 1;
            }
        }
        if prefix != declared {
            if is64 {
                w_u64(out, offset, prefix);
            } else {
                w_u32(out, offset, prefix as u32);
            }
        }
        Ok(())
    }
}

/// Use the loader's PT_DYNAMIC view, including tables expanded from APS2.
fn normalize_dynamic_metadata(out: &mut [u8], is64: bool, keep: &[&str]) -> Result<usize> {
    let (phoff, phentsize, phnum) = if is64 {
        (
            rd_u64(out, 0x20)? as usize,
            rd_u16(out, 0x36)? as usize,
            rd_u16(out, 0x38)? as usize,
        )
    } else {
        (
            rd_u32(out, 0x1c)? as usize,
            rd_u16(out, 0x2a)? as usize,
            rd_u16(out, 0x2c)? as usize,
        )
    };
    let (segments, dynamic) = load_and_dynamic_segments(out, is64, phoff, phentsize, phnum)?;
    let (dynamic_offset, dynamic_size) = dynamic.unwrap_or_default();
    let mut versions = VersionTags::default();
    let entry_size = if is64 { 16 } else { 8 };
    let mut array_address = None;
    let mut array_size = None;
    let mut array_size_value_offset = None;
    let mut rela = RelocationTable::default();
    let mut rel = RelocationTable::default();
    for index in 0..(dynamic_size / entry_size) {
        let base = dynamic_offset + index * entry_size;
        let tag = if is64 {
            rd_u64(out, base)?
        } else {
            rd_u32(out, base)? as u64
        };
        let (value, value_offset) = if is64 {
            (rd_u64(out, base + 8)?, base + 8)
        } else {
            (rd_u32(out, base + 4)? as u64, base + 4)
        };
        match tag {
            0 => break, // DT_NULL
            4 => versions.hash = Some(value),
            5 => versions.strtab = Some(value),
            6 => versions.symtab = Some(value),
            10 => versions.strsz = Some(value),
            11 => versions.syment = Some(value),
            0x6fff_fef5 => versions.gnu_hash = Some(value),
            0x6fff_fff0 => versions.versym = Some(value),
            0x6fff_fffe => versions.verneed = Some(value),
            0x6fff_ffff => versions.verneed_num = Some(value),
            7 => rela.address = Some(value),
            8 => rela.size = value,
            9 => rela.entry_size = Some(value),
            DT_RELACOUNT => rela.count = Some((value_offset, value)),
            17 => rel.address = Some(value),
            18 => rel.size = value,
            19 => rel.entry_size = Some(value),
            DT_RELCOUNT => rel.count = Some((value_offset, value)),
            25 => array_address = Some(value), // DT_INIT_ARRAY
            27 => {
                // DT_INIT_ARRAYSZ
                array_size = Some(value);
                array_size_value_offset = Some(value_offset);
            }
            _ => {}
        }
    }
    let word = if is64 { 8u64 } else { 4u64 };
    versions.normalize(out, &segments, is64, keep)?;
    let tables = [(&rela, 3 * word), (&rel, 2 * word)];
    for (table, stride) in tables {
        table.clamp_relative_count(out, &segments, is64, stride)?;
    }

    // Bionic ignores null DT_INIT_ARRAY entries, glibc calls them. Trim only
    // trailing null sentinels without a relocation, not real constructors.
    let (Some(array_address), Some(mut size), Some(size_offset)) =
        (array_address, array_size, array_size_value_offset)
    else {
        return Ok(0);
    };
    let has_relocation = |target: u64, out: &[u8]| -> Result<bool> {
        for (table, expected) in tables {
            let Some(address) = table.address else {
                continue;
            };
            if table.size == 0 {
                continue;
            }
            let ent = table.entry_size.unwrap_or(expected);
            if ent < expected {
                return err("invalid ELF relocation entry size");
            }
            let table_offset = segment_file_offset(out, &segments, address, table.size)?;
            for index in 0..(table.size / ent) as usize {
                let entry = table_offset + index * ent as usize;
                let offset = if is64 {
                    rd_u64(out, entry)?
                } else {
                    rd_u32(out, entry)? as u64
                };
                if offset == target {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    };

    let original = size;
    while size >= word {
        let target = array_address + size - word;
        let file = segment_file_offset(out, &segments, target, word)?;
        let value = if is64 {
            rd_u64(out, file)?
        } else {
            rd_u32(out, file)? as u64
        };
        if value != 0 || has_relocation(target, out)? {
            break;
        }
        size -= word;
    }
    let trimmed = ((original - size) / word) as usize;
    if trimmed != 0 {
        if is64 {
            w_u64(out, size_offset, size);
        } else {
            w_u32(out, size_offset, size as u32);
        }
    }
    Ok(trimmed)
}

/// Remove Android's coarse symbol versioning so glibc's dynamic linker will
/// resolve a Bionic object's symbols.
///
/// Android's linker versions every libc symbol against a **single version node
/// per library** — Bionic's `libc.so` exports one version named `LIBC` (and
/// `LIBM`, `LD`) — whereas glibc exports granular `GLIBC_2.x` versions. Two
/// things then go wrong:
///
/// 1. the object carries a `VERNEED` for `libc.so`/`LIBC`, which a glibc
///    `libc.so` does not provide;
/// 2. its symbol references demand `free@LIBC`, `__cxa_finalize@LIBC`, ... and
///    glibc's `free@GLIBC_2.2.5` does not match a `LIBC` request.
///
/// This fixes (2): every non-zero `.gnu.version` entry is set to `1`
/// (*global*), so symbol references become **unversioned** and resolve normally
/// against glibc — or, for Bionic symbols, against the shim.
///
/// Fix (1) is handled two ways. For the Bionic sonames (`libc.so`, `libm.so`,
/// `libdl.so`) the `VERNEED` is satisfied by pointing those sonames at the shim,
/// which exports `LIBC`/`LIBM`/`LD` via a linker version script. For **every
/// other** version node — Android-only ones such as `ZLIB_NDK`,
/// `LIBUNWINDSTACK`, `LIBBACKTRACE`, ... — there is no host library that carries
/// them. glibc's `_dl_check_map_versions` rejects a missing, non-weak version
/// requirement, so this function marks every `Vernaux` entry `VER_FLG_WEAK`:
/// glibc then skips the lookup and resolves the (already unversioned) symbol by
/// name. Rewriting the dynamic section (retagging `DT_VERNEED`) was tried and is
/// unreliable: glibc still walks the `vn_aux` chain, and an unrecognised tag can
/// be misread as `DT_FILTER`/`DT_AUXILIARY`.
///
/// Returns a modified copy; the input is not touched.
pub fn strip_android_versions(d: &[u8]) -> Result<Vec<u8>> {
    strip_android_versions_except(d, &[])
}

/// Keep selected imports versioned when the shim distinguishes the Android
/// and glibc ABI of those same-named entry points.
pub fn strip_android_versions_except(d: &[u8], keep: &[&str]) -> Result<Vec<u8>> {
    // Packed relocations are expanded first: the unpacker rewrites the dynamic
    // section and appends a segment, and the version fixups below must operate
    // on the result.
    let unpacked = unpack_android_relocations(d)?;
    let d: &[u8] = unpacked.as_deref().unwrap_or(d);
    if d.len() < 64 || &d[0..4] != b"\x7fELF" {
        return err("not an ELF file");
    }
    let is64 = match d[4] {
        1 => false,
        2 => true,
        other => return err(format!("unknown ELF class {other}")),
    };
    if d[5] != 1 {
        return err("only little-endian ELF is supported");
    }
    let mut out = d.to_vec();

    // Android's 32-bit ARM objects carry EF_ARM_ABI_FLOAT_SOFT (softfp),
    // while Aurora's armv7hl glibc loader accepts only its hard-float ABI
    // tag. Mark the prepared container with the host tag so glibc will map it.
    // This does not rewrite instructions: integer/pointer calls keep the same
    // AAPCS registers, and the hosted boundaries that accept floating-point
    // arguments must provide their own softfp-to-hard-float forwarding.
    if !is64 && rd_u16(&out, 18)? == 40 {
        let flags = rd_u32(&out, 36)?;
        if flags & 0x0000_0200 != 0 {
            let host_flags = (flags & !0x0000_0200) | 0x0000_0400;
            out[36..40].copy_from_slice(&host_flags.to_le_bytes());
        }
    }

    normalize_dynamic_metadata(&mut out, is64, keep)?;
    Ok(out)
}

#[derive(Default)]
struct VersionTags {
    versym: Option<u64>,
    verneed: Option<u64>,
    verneed_num: Option<u64>,
    hash: Option<u64>,
    gnu_hash: Option<u64>,
    symtab: Option<u64>,
    syment: Option<u64>,
    strtab: Option<u64>,
    strsz: Option<u64>,
}

// DT_GNU_HASH and DT_VERNEED have no byte-size tag. Never follow their
// variable-length chains past the file-backed part of the containing PT_LOAD.
fn mapped_tail(d: &[u8], segments: &[LoadSegment], addr: u64) -> Result<std::ops::Range<usize>> {
    for segment in segments {
        let Some(delta) = addr.checked_sub(segment.vaddr) else {
            continue;
        };
        if delta < segment.filesz {
            let len = segment.filesz - delta;
            let start = segment_file_offset(d, std::slice::from_ref(segment), addr, len)?;
            return Ok(start..start + len as usize);
        }
    }
    err(format!("unmapped ELF table at {addr:#x}"))
}

/// Number of dynamic symbols described by a GNU hash table. The caller
/// bounds the slice to the segment containing the table.
pub fn gnu_hash_symbol_count(hash: &[u8], is64: bool) -> Result<u64> {
    let nbuckets = rd_u32(hash, 0)? as u64;
    let first = rd_u32(hash, 4)? as u64;
    let bloom = rd_u32(hash, 8)? as u64;
    let buckets = 16 + bloom * if is64 { 8 } else { 4 };
    let chains = buckets + 4 * nbuckets;
    if chains > hash.len() as u64 {
        return err("truncated GNU hash buckets");
    }
    let mut last = 0;
    for bucket in hash[buckets as usize..chains as usize].chunks_exact(4) {
        last = last.max(rd_u32(bucket, 0)? as u64);
    }
    if last == 0 {
        return Ok(first);
    }
    if last < first || chains + 4 * (last - first) > hash.len() as u64 {
        return err("invalid GNU hash bucket");
    }
    let chain = &hash[(chains + 4 * (last - first)) as usize..];
    let end = chain
        .chunks_exact(4)
        .position(|entry| entry[0] & 1 != 0)
        .ok_or_else(|| ElfError("unterminated GNU hash chain".into()))?;
    Ok(last + end as u64 + 1)
}

impl VersionTags {
    // DT_VERSYM has one halfword per dynamic symbol. SysV hash gives the
    // count directly; for GNU hash the last nonempty bucket's chain ends
    // at the last symbol. Table order and padding are not significant.
    fn symbol_count(&self, d: &[u8], segments: &[LoadSegment], is64: bool) -> Result<u64> {
        if let Some(addr) = self.hash {
            let start = segment_file_offset(d, segments, addr, 8)?;
            return Ok(rd_u32(d, start + 4)? as u64); // nchain
        }
        let addr = self
            .gnu_hash
            .ok_or_else(|| ElfError("no hash table for DT_VERSYM".into()))?;
        let hash = &d[mapped_tail(d, segments, addr)?];
        gnu_hash_symbol_count(hash, is64)
    }

    fn normalize(
        &self,
        out: &mut [u8],
        segments: &[LoadSegment],
        is64: bool,
        keep: &[&str],
    ) -> Result<()> {
        let shoff = if is64 {
            rd_u64(out, 0x28)?
        } else {
            rd_u32(out, 0x20)? as u64
        };
        let headers = if shoff == 0 && !segments.is_empty() {
            Vec::new()
        } else {
            sections(out)?.1
        };
        let section = |ty| headers.iter().find(|s| s.sh_type == ty);
        let range = |s: &Section| -> Result<std::ops::Range<usize>> {
            let end = s
                .offset
                .checked_add(s.size)
                .filter(|&end| end <= out.len() as u64)
                .ok_or_else(|| ElfError("truncated ELF section".into()))?;
            Ok(s.offset as usize..end as usize)
        };

        // Stripped DSOs can omit .gnu.version, .gnu.version_r and .dynsym
        // independently, even when other section headers are present.
        let symbols = section(SHT_DYNSYM);
        let stride = if is64 { 24 } else { 16 };
        let versions = if let Some(s) = section(SHT_GNU_VERSYM) {
            Some(range(s)?)
        } else if let Some(addr) = self.versym {
            let count = if let Some(s) = symbols {
                range(s)?.len() as u64 / stride
            } else {
                let count = self.symbol_count(out, segments, is64)?;
                if let Some(sym) = self.symtab {
                    segment_file_offset(out, segments, sym, count * stride)?;
                }
                count
            };
            let size = count * 2;
            let start = segment_file_offset(out, segments, addr, size)?;
            Some(start..start + size as usize)
        } else {
            None
        };
        let requirements = if let Some(s) = section(SHT_GNU_VERNEED) {
            Some((range(s)?, self.verneed_num.unwrap_or(s.size / 16)))
        } else if let Some(addr) = self.verneed {
            let count = self
                .verneed_num
                .ok_or_else(|| ElfError("missing DT_VERNEEDNUM".into()))?;
            Some((mapped_tail(out, segments, addr)?, count))
        } else {
            None
        };
        if let Some(versions) = versions {
            let mut retained = Vec::new();
            if !keep.is_empty() {
                let (table, strings) = if let Some(s) = symbols {
                    let names = headers
                        .get(s.link as usize)
                        .ok_or_else(|| ElfError("bad .dynsym sh_link".into()))?;
                    (&out[range(s)?], &out[range(names)?])
                } else {
                    let (Some(sym), Some(names), Some(len)) =
                        (self.symtab, self.strtab, self.strsz)
                    else {
                        return err("missing dynamic symbol or string table");
                    };
                    if self.syment.unwrap_or(stride) != stride {
                        return err("invalid DT_SYMENT");
                    }
                    let bytes = (versions.len() / 2) as u64 * stride;
                    let p = segment_file_offset(out, segments, sym, bytes)?;
                    let q = segment_file_offset(out, segments, names, len)?;
                    (&out[p..p + bytes as usize], &out[q..q + len as usize])
                };
                for (i, sym) in table.chunks_exact(stride as usize).enumerate() {
                    let name = rd_u32(sym, 0)? as usize;
                    if name != 0
                        && rd_u16(sym, if is64 { 6 } else { 14 })? == SHN_UNDEF
                        && keep.contains(&strz(strings, name)?.as_str())
                    {
                        retained.push(i);
                    }
                }
            }
            for (i, version) in out[versions].chunks_exact_mut(2).enumerate() {
                if version != [0, 0] && retained.binary_search(&i).is_err() {
                    version.copy_from_slice(&1u16.to_le_bytes()); // VER_NDX_GLOBAL
                }
            }
        }
        if let Some((range, count)) = requirements {
            mark_verneed_weak(&mut out[range], count)?;
        }
        Ok(())
    }
}

/// Set `DF_SYMBOLIC` so a DSO prefers its own definitions. Unlike
/// `RTLD_DEEPBIND`, this does not promote its dependency group over the shim
/// for undefined symbols (e.g. Android libc imports).
pub fn prefer_local_definitions(d: &mut [u8]) -> Result<()> {
    const DT_FLAGS: u64 = 30;
    const DF_SYMBOLIC: u64 = 2;
    let (class, sections) = sections(d)?;
    let dynamic = sections
        .iter()
        .find(|s| s.sh_type == SHT_DYNAMIC)
        .ok_or_else(|| ElfError("ELF has no dynamic section".into()))?;
    let start = usize::try_from(dynamic.offset)
        .map_err(|_| ElfError("invalid .dynamic offset".into()))?;
    let end = dynamic
        .offset
        .checked_add(dynamic.size)
        .and_then(|end| usize::try_from(end).ok())
        .filter(|&end| end <= d.len())
        .ok_or_else(|| ElfError("truncated .dynamic section".into()))?;
    let word = (class.bits() / 8) as usize;
    let entry = word * 2;
    for pos in (start..end).step_by(entry).take((end - start) / entry) {
        let tag = match class {
            Class::Elf64 => rd_u64(d, pos)?,
            Class::Elf32 => u64::from(rd_u32(d, pos)?),
        };
        match tag {
            0 => break,
            16 => return Ok(()), // DT_SYMBOLIC is already present.
            DT_FLAGS => {
                let value = pos + word;
                match class {
                    Class::Elf64 => w_u64(d, value, rd_u64(d, value)? | DF_SYMBOLIC),
                    Class::Elf32 => w_u32(d, value, rd_u32(d, value)? | DF_SYMBOLIC as u32),
                }
                return Ok(());
            }
            _ => {}
        }
    }
    err("ELF has no DT_FLAGS entry for DF_SYMBOLIC")
}

/// Both ELF classes use the same Verneed and Vernaux layout. Relative
/// offsets are bounded by the section or load segment and the record counts.
fn mark_verneed_weak(mut table: &mut [u8], count: u64) -> Result<()> {
    for _ in 0..count {
        let aux_count = rd_u16(table, 2)?;
        let aux = rd_u32(table, 8)? as usize;
        let next = rd_u32(table, 12)? as usize;
        // LLD can place all Verneed headers before all Vernaux lists.
        // vn_next points to the next header, not the end of this list.
        let end = table.len();
        if (next != 0 && next < 16) || next > end || (aux_count != 0 && aux < 16) {
            return err("invalid ELF version requirement");
        }
        let mut va = aux;
        for i in 0..aux_count {
            if end.saturating_sub(va) < 16 {
                return err("truncated ELF version auxiliary entry");
            }
            let flags = rd_u16(table, va + 4)? | VER_FLG_WEAK;
            w_u16(table, va + 4, flags);
            if i + 1 < aux_count {
                let step = rd_u32(table, va + 12)? as usize;
                if step < 16 || step > end - va {
                    return err("invalid ELF version auxiliary offset");
                }
                va += step;
            }
        }
        if next == 0 {
            break;
        }
        table = &mut table[next..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_elf() {
        assert!(parse(&[0, 1, 2, 3]).is_err());
        assert!(parse(b"not an elf at all").is_err());
    }

    #[test]
    fn parses_the_running_test_binary() {
        // The test binary is a real dynamically-linked ELF: it must have
        // undefined dynamic symbols (libc imports) and parse cleanly.
        let exe = std::env::current_exe().expect("current_exe");
        let info = read_file(exe.to_str().unwrap()).expect("parse test binary");
        let expected = if cfg!(target_pointer_width = "32") {
            Class::Elf32
        } else {
            Class::Elf64
        };
        assert_eq!(info.class, expected);
        assert!(
            !info.imports.is_empty(),
            "a linked ELF should import symbols"
        );
        // Symbols must be clean, printable names.
        for s in info.imports.iter().chain(info.exports.iter()) {
            assert!(!s.contains('\0'));
            assert!(!s.is_empty());
        }
    }

    #[test]
    fn reads_dynamic_dependencies_from_the_running_binary() {
        let exe = std::env::current_exe().unwrap();
        let data = std::fs::read(exe).unwrap();
        let deps = needed_libraries(&data).unwrap();
        assert!(deps.iter().any(|name| name.starts_with("libc.so")), "{deps:?}");
        assert!(needed_libraries(&data[..64]).is_err());
    }

    #[test]
    fn reports_a_known_libc_import() {
        // Every Rust test binary imports something from libc/libgcc.
        let exe = std::env::current_exe().unwrap();
        let info = read_file(exe.to_str().unwrap()).unwrap();
        let looks_libc = info.imports.iter().any(|s| {
            s.starts_with("__libc")
                || s == "malloc"
                || s == "free"
                || s.starts_with("pthread_")
                || s.starts_with("mem")
        });
        assert!(
            looks_libc,
            "expected libc imports, got: {:?}",
            &info.imports[..info.imports.len().min(20)]
        );
    }

    #[test]
    fn strip_preserves_symbols_on_a_normal_binary() {
        // A host binary has no Android versions, so stripping must be a no-op
        // from the symbol table's point of view and must round-trip cleanly.
        let exe = std::env::current_exe().unwrap();
        let data = std::fs::read(&exe).unwrap();
        let before = parse(&data).unwrap();
        let stripped = strip_android_versions(&data).unwrap();
        assert_eq!(stripped.len(), data.len());
        let after = parse(&stripped).unwrap();
        assert_eq!(before.imports, after.imports);
        assert_eq!(before.exports, after.exports);
    }

    #[test]
    fn strip_marks_android_arm32_containers_for_hard_float_loader() {
        let mut elf = vec![0u8; 92];
        elf[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
        elf[16..18].copy_from_slice(&2u16.to_le_bytes());
        elf[18..20].copy_from_slice(&40u16.to_le_bytes());
        elf[32..36].copy_from_slice(&52u32.to_le_bytes());
        elf[36..40].copy_from_slice(&0x0500_0200u32.to_le_bytes());
        elf[46..48].copy_from_slice(&40u16.to_le_bytes());
        elf[48..50].copy_from_slice(&1u16.to_le_bytes());
        let out = strip_android_versions(&elf).unwrap();
        assert_eq!(
            u32::from_le_bytes(out[36..40].try_into().unwrap()),
            0x0500_0400
        );
    }

    #[test]
    fn keeps_only_the_selected_versioned_imports() {
        let mut elf = init_array_fixture(false);
        w_u64(&mut elf, 0x28, 0x280);
        w_u16(&mut elf, 0x3a, 64);
        w_u16(&mut elf, 0x3c, 3);
        // .dynsym references the following string table; strings have offsets
        // 1 (setlocale) and 11 (strtod).
        w_u32(&mut elf, 0x284, SHT_DYNSYM);
        w_u64(&mut elf, 0x298, 0x350);
        w_u64(&mut elf, 0x2a0, 3 * 24);
        w_u32(&mut elf, 0x2a8, 1);
        w_u64(&mut elf, 0x2b8, 24);
        w_u32(&mut elf, 0x350 + 24, 1);
        w_u32(&mut elf, 0x350 + 48, 11);
        let names = b"\0setlocale\0strtod\0";
        w_u32(&mut elf, 0x2c4, 3); // SHT_STRTAB
        w_u64(&mut elf, 0x2d8, 0x3a0);
        w_u64(&mut elf, 0x2e0, names.len() as u64);
        elf[0x3a0..0x3a0 + names.len()].copy_from_slice(names);
        w_u32(&mut elf, 0x304, SHT_GNU_VERSYM);
        w_u64(&mut elf, 0x318, 0x3c0);
        w_u64(&mut elf, 0x320, 6);
        w_u16(&mut elf, 0x3c2, 2);
        w_u16(&mut elf, 0x3c4, 3);

        let prepared = strip_android_versions_except(&elf, &["setlocale"]).unwrap();
        assert_eq!(&prepared[0x3c0..0x3c6], &[0, 0, 2, 0, 1, 0]);
        let prepared = strip_android_versions(&elf).unwrap();
        assert_eq!(&prepared[0x3c0..0x3c6], &[0, 0, 1, 0, 1, 0]);
    }

    fn stripped_versions_fixture(gnu: bool) -> Vec<u8> {
        let mut elf = init_array_fixture(false);
        // Nonzero load bias, no section headers. The three symbols have
        // indices 0 (local), 1 (import), 2 (definition).
        w_u64(&mut elf, 0x50, 0x10000);
        w_u64(&mut elf, 0x88, 0x10200);
        w_u64(&mut elf, 0x98, 0xa0);
        elf[0x200..0x400].fill(0);
        for (i, (tag, value)) in [
            (0x6fff_fff0, 0x10350), // DT_VERSYM
            (0x6fff_fffe, 0x10360), // DT_VERNEED
            (0x6fff_ffff, 1),       // DT_VERNEEDNUM
            (6, 0x10300),           // DT_SYMTAB
            (11, 24),
            (5, 0x103a0), // DT_STRTAB
            (10, 9),
            (if gnu { 0x6fff_fef5 } else { 4 }, 0x103c0),
        ]
        .into_iter()
        .enumerate()
        {
            w_u64(&mut elf, 0x200 + i * 16, tag);
            w_u64(&mut elf, 0x208 + i * 16, value);
        }
        w_u32(&mut elf, 0x318, 1);
        w_u32(&mut elf, 0x330, 1);
        w_u16(&mut elf, 0x336, 1); // Not an import, even with the same name.
        elf[0x350..0x358].copy_from_slice(&[0, 0, 3, 0, 2, 0, 0xaa, 0xbb]);
        w_u16(&mut elf, 0x362, 1);
        w_u32(&mut elf, 0x368, 16);
        elf[0x3a0..0x3a9].copy_from_slice(b"\0environ\0");
        w_u32(&mut elf, 0x3c0, 1); // One bucket
        if gnu {
            w_u32(&mut elf, 0x3c4, 2); // First hashed symbol
            w_u32(&mut elf, 0x3c8, 1); // One 64-bit bloom word
            w_u32(&mut elf, 0x3d8, 2);
            w_u32(&mut elf, 0x3dc, 1); // Last chain entry
        } else {
            w_u32(&mut elf, 0x3c4, 3); // nchain
        }
        elf
    }

    #[test]
    fn dynamic_versions_work_with_missing_or_partial_section_headers() {
        for gnu in [false, true] {
            let mut elf = stripped_versions_fixture(gnu);
            if !gnu {
                w_u64(&mut elf, 0x28, 0x100);
                w_u16(&mut elf, 0x3a, 64);
                w_u16(&mut elf, 0x3c, 1); // Only SHT_NULL
            }
            let mut want = elf.clone();
            w_u16(&mut want, 0x352, 1);
            w_u16(&mut want, 0x354, 1);
            w_u16(&mut want, 0x374, VER_FLG_WEAK);
            let prepared = strip_android_versions(&elf).unwrap();
            assert_eq!(prepared, want);
            assert_eq!(strip_android_versions(&prepared).unwrap(), want);
            w_u16(&mut want, 0x352, 3);
            assert_eq!(
                strip_android_versions_except(&elf, &["environ"]).unwrap(),
                want
            );
        }
    }

    #[test]
    fn gnu_hash_uses_32_bit_bloom_words_and_the_last_bucket_chain() {
        let mut data = [0u8; 40];
        w_u32(&mut data, 0, 2); // nbuckets
        w_u32(&mut data, 4, 3); // symoffset
        w_u32(&mut data, 8, 1); // bloom_size
        w_u32(&mut data, 20, 4);
        w_u32(&mut data, 24, 3);
        w_u32(&mut data, 28, 1); // symbol 3 ends its chain
        w_u32(&mut data, 32, 2); // symbol 4
        w_u32(&mut data, 36, 3); // symbol 5 ends its chain
        let segment = LoadSegment {
            offset: 0,
            vaddr: 0x1000,
            filesz: 40,
            mem_end: 0x1028,
        };
        let tags = VersionTags {
            gnu_hash: Some(0x1000),
            ..Default::default()
        };
        assert_eq!(tags.symbol_count(&data, &[segment], false).unwrap(), 6);
    }

    #[test]
    fn rejects_unmapped_or_unterminated_dynamic_version_metadata() {
        for (offset, value) in [
            (0x3dc, 0),        // No chain terminator
            (0x3d8, u32::MAX), // Bucket beyond PT_LOAD
            (0x368, 0xa0),     // Auxiliary record past the segment
            (0x208, 0x103fc),  // Only two of three version entries mapped
        ] {
            let mut elf = stripped_versions_fixture(true);
            w_u32(&mut elf, offset, value);
            assert!(strip_android_versions(&elf).is_err());
        }
    }

    #[test]
    fn local_definitions_preserve_existing_flags_and_ignore_data_after_dt_null() {
        let mut elf = init_array_fixture(false);
        w_u64(&mut elf, 0x28, 0x100);
        w_u16(&mut elf, 0x3a, 64);
        w_u16(&mut elf, 0x3c, 1);
        w_u32(&mut elf, 0x104, SHT_DYNAMIC);
        w_u64(&mut elf, 0x118, 0x200);
        w_u64(&mut elf, 0x120, 0x50);
        elf[0x200..0x250].fill(0);
        w_u64(&mut elf, 0x200, 30); // DT_FLAGS
        w_u64(&mut elf, 0x208, 8); // DF_BIND_NOW
        prefer_local_definitions(&mut elf).unwrap();
        assert_eq!(rd_u64(&elf, 0x208).unwrap(), 10);
        prefer_local_definitions(&mut elf).unwrap();
        assert_eq!(rd_u64(&elf, 0x208).unwrap(), 10);

        w_u64(&mut elf, 0x200, 0); // DT_NULL
        w_u64(&mut elf, 0x210, 30);
        w_u64(&mut elf, 0x218, 8);
        assert!(prefer_local_definitions(&mut elf).is_err());
        assert_eq!(rd_u64(&elf, 0x218).unwrap(), 8);
    }

    #[test]
    fn strip_rejects_non_elf() {
        assert!(strip_android_versions(&[0, 1, 2, 3]).is_err());
    }

    /// Encode a value as signed LEB128 (test helper mirroring the decoder).
    fn sleb(mut v: i64, out: &mut Vec<u8>) {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            let done = (v == 0 && byte & 0x40 == 0) || (v == -1 && byte & 0x40 != 0);
            out.push(if done { byte } else { byte | 0x80 });
            if done {
                break;
            }
        }
    }

    #[test]
    fn decodes_a_grouped_aps2_stream() {
        // Two relocations sharing one r_info and a fixed offset delta.
        let mut s = b"APS2".to_vec();
        sleb(2, &mut s); // num_relocs
        sleb(0, &mut s); // initial r_offset
        sleb(2, &mut s); // group_size
        sleb(GROUPED_BY_OFFSET_DELTA | GROUPED_BY_INFO, &mut s);
        sleb(0x10, &mut s); // group_r_offset_delta
        sleb(0x100, &mut s); // r_info
        let relocs = decode_aps2(&s, true).unwrap();
        assert_eq!(relocs, vec![(0x10, 0x100, 0), (0x20, 0x100, 0)]);
    }

    #[test]
    fn decodes_aps2_with_per_reloc_addends() {
        let mut s = b"APS2".to_vec();
        sleb(1, &mut s); // num_relocs
        sleb(0x1000, &mut s); // initial r_offset
        sleb(1, &mut s); // group_size
        sleb(HAS_ADDEND, &mut s); // flags: addends present, not grouped
        sleb(0x8, &mut s); // r_offset delta
        sleb(0x200, &mut s); // r_info
        sleb(0x10, &mut s); // r_addend delta
        let relocs = decode_aps2(&s, true).unwrap();
        assert_eq!(relocs, vec![(0x1008, 0x200, 0x10)]);
    }

    #[test]
    fn decode_rejects_a_bad_magic() {
        assert!(decode_aps2(b"XXXX\x00", true).is_err());
    }

    fn packed_relocation_fixture(section_type: Option<u32>) -> Vec<u8> {
        let mut elf = init_array_fixture(false);
        // Use a non-zero load address so interpreting d_ptr as a file offset fails.
        w_u64(&mut elf, 0x40 + 16, 0x10000);
        w_u64(&mut elf, 0x40 + 40, 0x400);
        w_u64(&mut elf, 0x78 + 16, 0x10200);
        let mut stream = b"APS2".to_vec();
        for value in [1, 0x10300, 1, HAS_ADDEND, 8, 1027, 0x10100] {
            sleb(value, &mut stream);
        }
        elf[0x380..0x380 + stream.len()].copy_from_slice(&stream);
        elf[0x200..0x280].fill(0);
        for (index, tag, value) in [
            (0, DT_ANDROID_RELA, 0x10380),
            (1, DT_ANDROID_RELASZ, stream.len() as u64),
            (2, 9, 24),
        ] {
            w_u64(&mut elf, 0x200 + index * 16, tag as u64);
            w_u64(&mut elf, 0x208 + index * 16, value);
        }
        if let Some(ty) = section_type {
            w_u64(&mut elf, 0x28, 0x100);
            w_u16(&mut elf, 0x3a, 64);
            w_u16(&mut elf, 0x3c, 2);
            w_u32(&mut elf, 0x144, ty);
            w_u64(&mut elf, 0x150, 0x10380);
            w_u64(&mut elf, 0x158, 0x380);
            w_u64(&mut elf, 0x160, stream.len() as u64);
            w_u64(&mut elf, 0x170, 8); // sh_addralign
        }
        elf
    }

    #[test]
    fn unpack_follows_dynamic_tags_even_if_the_section_is_standard_or_absent() {
        for section_type in [Some(SHT_RELA), Some(SHT_ANDROID_RELA), None] {
            let elf = packed_relocation_fixture(section_type);
            let patched = unpack_android_relocations(&elf).unwrap().unwrap();
            assert_eq!(rd_u64(&patched, 0x200).unwrap(), DT_RELA as u64);
            assert_eq!(rd_u64(&patched, 0x210).unwrap(), DT_RELASZ as u64);
            assert_eq!(rd_u64(&patched, 0x218).unwrap(), 24);
            let address = rd_u64(&patched, 0x208).unwrap();
            let phoff = rd_u64(&patched, 0x20).unwrap() as usize;
            let (segments, _) = load_and_dynamic_segments(&patched, true, phoff, 56, 3).unwrap();
            let p = segment_file_offset(&patched, &segments, address, 24).unwrap();
            assert_eq!(rd_u64(&patched, p).unwrap(), 0x10308);
            assert_eq!(rd_u64(&patched, p + 8).unwrap(), 1027);
            assert_eq!(rd_u64(&patched, p + 16).unwrap(), 0x10100);
            if section_type.is_some() {
                assert_eq!(rd_u32(&patched, 0x144).unwrap(), SHT_RELA);
                assert_eq!(rd_u64(&patched, 0x150).unwrap(), address);
                assert_eq!(rd_u64(&patched, 0x158).unwrap(), p as u64);
                assert_eq!(rd_u64(&patched, 0x170).unwrap(), 8);
            }
            assert!(unpack_android_relocations(&patched).unwrap().is_none());
        }
    }

    #[test]
    fn unpack_rejects_an_invalid_packed_table_instead_of_writing_zero_relocations() {
        let mut elf = packed_relocation_fixture(Some(SHT_RELA));
        w_u64(&mut elf, 0x208, 0x10400); // beyond the file-backed PT_LOAD
        assert!(unpack_android_relocations(&elf).is_err());
    }

    #[test]
    fn unpack_is_a_noop_without_packed_relocations() {
        // A host binary carries no `APS2` section, so nothing is rewritten.
        let exe = std::env::current_exe().unwrap();
        let data = std::fs::read(&exe).unwrap();
        assert!(unpack_android_relocations(&data).unwrap().is_none());
    }

    #[test]
    fn unpack_rejects_non_elf() {
        assert!(unpack_android_relocations(&[0, 1, 2, 3]).is_err());
    }

    fn init_array_fixture(relocate_last: bool) -> Vec<u8> {
        let mut elf = vec![0u8; 0x400];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        w_u64(&mut elf, 0x20, 0x40);
        w_u16(&mut elf, 0x36, 56);
        w_u16(&mut elf, 0x38, 2);
        // One file-backed PT_LOAD and one PT_DYNAMIC.
        w_u32(&mut elf, 0x40, 1);
        w_u64(&mut elf, 0x40 + 8, 0);
        w_u64(&mut elf, 0x40 + 16, 0);
        w_u64(&mut elf, 0x40 + 32, 0x400);
        w_u32(&mut elf, 0x78, 2);
        w_u64(&mut elf, 0x78 + 8, 0x200);
        w_u64(&mut elf, 0x78 + 16, 0x200);
        w_u64(&mut elf, 0x78 + 32, 0x80);
        for (index, tag, value) in [
            (0, 25, 0x300),
            (1, 27, 24),
            (2, 7, 0x380),
            (3, 8, if relocate_last { 72 } else { 48 }),
            (4, 9, 24),
        ] {
            w_u64(&mut elf, 0x200 + index * 16, tag);
            w_u64(&mut elf, 0x200 + index * 16 + 8, value);
        }
        // Raw pointers are zero and become valid only through RELATIVE relocs.
        for (index, address, addend) in [(0, 0x300, 0x1234), (1, 0x308, 0x2345), (2, 0x310, 0x3456)]
        {
            if index == 2 && !relocate_last {
                continue;
            }
            w_u64(&mut elf, 0x380 + index * 24, address);
            w_u64(&mut elf, 0x380 + index * 24 + 8, 1027);
            w_u64(&mut elf, 0x380 + index * 24 + 16, addend);
        }
        elf
    }

    #[test]
    fn rela_count_only_covers_the_leading_relative_run() {
        let mut elf = init_array_fixture(true);
        w_u16(&mut elf, 18, 183); // AArch64
        w_u64(&mut elf, 0x28, 0x280);
        w_u16(&mut elf, 0x3a, 64);
        w_u16(&mut elf, 0x3c, 1); // No relocation section, only PT_DYNAMIC.
        w_u64(&mut elf, 0x200, DT_RELACOUNT);
        w_u64(&mut elf, 0x210, 0x6fff_fffb); // DT_FLAGS_1, no init array
        w_u64(&mut elf, 0x218, 0);
        for (declared, middle_info, expected) in [
            (3, (7 << 32) | 1025, 1), // GLOB_DAT, then another RELATIVE
            (3, 0, 1),                // NONE
            (3, 1027, 3),
            (1, 1027, 1), // Never extend a conservative hint.
            (u64::MAX, 1027, 3),
        ] {
            w_u64(&mut elf, 0x208, declared);
            w_u64(&mut elf, 0x3a0, middle_info);
            let mut want = elf.clone();
            w_u64(&mut want, 0x208, expected);
            let prepared = strip_android_versions(&elf).unwrap();
            assert_eq!(prepared, want);
            assert_eq!(strip_android_versions(&prepared).unwrap(), prepared);
        }
    }

    #[test]
    fn rela_count_uses_the_expanded_table_after_aps2_unpacking() {
        let mut elf = packed_relocation_fixture(Some(SHT_ANDROID_RELA));
        w_u16(&mut elf, 18, 183);
        w_u64(&mut elf, 0x230, DT_RELACOUNT);
        w_u64(&mut elf, 0x238, 2);
        let prepared = strip_android_versions(&elf).unwrap();
        assert_eq!(rd_u64(&prepared, 0x238).unwrap(), 1);
    }

    #[test]
    fn rela_count_rejects_bad_stride_and_unmapped_entries() {
        let mut elf = init_array_fixture(true);
        w_u16(&mut elf, 18, 183);
        w_u64(&mut elf, 0x250, DT_RELACOUNT);
        w_u64(&mut elf, 0x258, 3);
        w_u64(&mut elf, 0x248, 0); // DT_RELAENT
        assert!(strip_android_versions(&elf).is_err());
        w_u64(&mut elf, 0x248, 24);
        w_u64(&mut elf, 0x228, 0x3e0); // DT_RELA crosses the PT_LOAD boundary.
        assert!(strip_android_versions(&elf).is_err());
    }

    #[test]
    fn rel_count_can_shrink_to_zero_on_arm32() {
        let mut elf = vec![0u8; 0x200];
        elf[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
        w_u16(&mut elf, 18, 40);
        w_u32(&mut elf, 0x1c, 0x40);
        w_u16(&mut elf, 0x2a, 32);
        w_u16(&mut elf, 0x2c, 2);
        w_u32(&mut elf, 0x40, PT_LOAD);
        w_u32(&mut elf, 0x50, 0x200);
        w_u32(&mut elf, 0x60, PT_DYNAMIC);
        w_u32(&mut elf, 0x64, 0x100);
        w_u32(&mut elf, 0x70, 32);
        w_u32(&mut elf, 0x100, DT_REL as u32);
        w_u32(&mut elf, 0x104, 0x180);
        w_u32(&mut elf, 0x108, DT_RELSZ as u32);
        w_u32(&mut elf, 0x10c, 16);
        w_u32(&mut elf, 0x110, DT_RELCOUNT as u32);
        w_u32(&mut elf, 0x114, 2);
        w_u32(&mut elf, 0x18c, 23); // NONE, then R_ARM_RELATIVE
        let elf = strip_android_versions(&elf).unwrap();
        assert_eq!(rd_u32(&elf, 0x114).unwrap(), 0);
    }

    #[test]
    fn trailing_unrelocated_null_init_sentinel_is_excluded() {
        let mut elf = init_array_fixture(false);
        assert_eq!(normalize_dynamic_metadata(&mut elf, true, &[]).unwrap(), 1);
        assert_eq!(rd_u64(&elf, 0x218).unwrap(), 16);
        // The relocated entries themselves remain untouched.
        assert_eq!(&elf[0x300..0x318], &[0; 24]);
    }

    #[test]
    fn relocated_zero_init_entry_is_not_mistaken_for_a_sentinel() {
        let mut elf = init_array_fixture(true);
        assert_eq!(normalize_dynamic_metadata(&mut elf, true, &[]).unwrap(), 0);
        assert_eq!(rd_u64(&elf, 0x218).unwrap(), 24);
    }
}
