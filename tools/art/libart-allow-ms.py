#!/usr/bin/env python3
"""Let mark-sweep / semi-space run in a libart.so that ties read barriers to uffd GC.

Android 17's libart.so derives ``art::gUseReadBarrier = !art::gUseUserfaultfd``
and therefore accepts the shipped boot image (compiled *without* read barriers)
only in userfaultfd-GC mode. ``Heap::Heap()`` then pins both collectors to the
userfaultfd mark-compact pair (art/runtime/gc/heap.cc):

    if (gUseUserfaultfd) {
      CHECK_EQ(foreground_collector_type_, kCollectorTypeCMC);            // 453
      CHECK_EQ(background_collector_type_, kCollectorTypeCMCBackground);  // 454
    }

so ``-Xgc:MS`` and ``-Xgc:SS`` abort before the image is even opened. The uffd
collector resolves missing pages with SIGBUS delivered into guest code, which a
translation bridge cannot resume. Mark-sweep and semi-space never compact
through userfaultfd, so those two CHECKs are all that separates the
read-barrier-free image from a collector that might work under a bridge. The rest of
Heap() still validates the pair, including
``CHECK_EQ(IsMovingGc(foreground), IsMovingGc(background))`` on line 469.

These CHECKs are only the first obstacle, not proof of a viable image mode. A
2026-11-28 AArch64 device experiment additionally needed an explicit matching
``-XX:BackgroundGC`` and exposed other CMC/read-barrier assumptions in OAT and
monitor code. See ``docs/STATUS.md`` before using the result for anything but
controlled diagnosis.

This neutralises the two conditional branches of those CHECKs in a *copy* of
the library and nothing else: a branch to the failure block becomes a NOP, and
a branch past it (compilers invert the second test) becomes unconditional. The
failure blocks themselves stay in place. Without ``-Xgc:MS``/``-Xgc:SS`` the
collectors stay CMC/CMCBackground and the bypassed checks would have passed
anyway, so the default imageless path is unaffected.

The sites are located by content, never by fixed offset: two compares against
3 and 4 of adjacent 32-bit fields, then the strings each failure block prints.
Any mismatch aborts.

    python3 -B tools/art/libart-allow-ms.py <in-libart.so> <out-libart.so>
    python3 -B tools/art/libart-allow-ms.py --check <libart.so>

Tests: python3 -B -m unittest discover -s tools -p test_libart_allow_ms.py -v
"""

import argparse
import hashlib
import struct
import sys
from collections import namedtuple

EM_X86_64, EM_AARCH64 = 62, 183
PT_LOAD, PF_X = 1, 1

NOP_A64 = 0xD503201F
NOP_X64_6 = b"\x66\x0f\x1f\x44\x00\x00"  # canonical six-byte NOP (covers near jcc)
NOP_X64_2 = b"\x90\x90"

UFFD_SYMBOL = b"_ZN3art18KernelSupportsUffdEv"
# The Android 17 AArch64 build starts with PACIASP and reserves 0xb0 bytes.
# Replacing the whole function by return true is safe for the MS/SS experiment:
# unlike CMC, those collectors never ask the kernel to resolve GC page faults.
UFFD_ORIGINAL_A64 = struct.pack("<II", 0xD503233F, 0xD102C3FF)
UFFD_RETURN_TRUE_A64 = struct.pack("<II", 0x52800020, 0xD65F03C0)  # mov w0,#1; ret

# What each bypassed CHECK prints; its failure block must reference every string.
CHECKS = (
    ("foreground_collector_type_ == kCollectorTypeCMC",
     (b"foreground_collector_type_", b"kCollectorTypeCMC")),
    ("background_collector_type_ == kCollectorTypeCMCBackground",
     (b"background_collector_type_", b"kCollectorTypeCMCBackground")),
)

# kind: NE = branch taken on mismatch (target is the failure block);
#       EQ = branch taken on success (fallthrough is the failure block);
#       PNE / PEQ = what an earlier run turned those into.
Site = namedtuple("Site", "va size kind target replac")

class PatchError(Exception):
    pass


def u16(data, offset):
    return struct.unpack_from("<H", data, offset)[0]


def u32(data, offset):
    return struct.unpack_from("<I", data, offset)[0]


def u64(data, offset):
    return struct.unpack_from("<Q", data, offset)[0]


def sha256(data):
    return hashlib.sha256(data).hexdigest()


class Elf:
    """Just enough ELF64 little-endian to map addresses in a stripped shared object."""

    def __init__(self, data):
        self.data = data
        if data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
            raise PatchError("expected a 64-bit little-endian ELF")
        self.machine = u16(data, 18)
        if self.machine not in (EM_X86_64, EM_AARCH64):
            raise PatchError("unsupported ELF machine %d (need x86_64 or AArch64)" % self.machine)
        self.label = "x86_64" if self.machine == EM_X86_64 else "AArch64"
        phoff, phentsize, phnum = u64(data, 32), u16(data, 54), u16(data, 56)
        if not phnum:
            raise PatchError("ELF has no program headers")
        self.loads = []  # (file offset, vaddr, filesz, flags)
        for index in range(phnum):
            at = phoff + index * phentsize
            if at + 56 > len(data):
                raise PatchError("program header table is truncated")
            if u32(data, at) != PT_LOAD:
                continue
            self.loads.append((u64(data, at + 8), u64(data, at + 16), u64(data, at + 32), u32(data, at + 4)))

    def off_to_va(self, offset):
        for off, va, size, _ in self.loads:
            if off <= offset < off + size:
                return va + offset - off
        return None

    def va_to_off(self, va):
        for off, base, size, _ in self.loads:
            if base <= va < base + size:
                return off + va - base
        return None

    def exec_ranges(self):
        for off, _, size, flags in self.loads:
            if flags & PF_X:
                yield off, size

    def string_vas(self, needle):
        """Every virtual address holding ``needle`` as a NUL-terminated string."""
        found, at, want = [], 0, needle + b"\0"
        while True:
            at = self.data.find(want, at)
            if at < 0:
                return found
            va = self.off_to_va(at)
            if va is not None:
                found.append(va)
            at += 1

    def dynamic_symbol(self, wanted):
        """(value, size) of one STT_FUNC in .dynsym, with strict bounds checks."""
        shoff, shentsize, shnum = u64(self.data, 40), u16(self.data, 58), u16(self.data, 60)
        if not shoff or shentsize < 64 or shoff + shentsize * shnum > len(self.data):
            raise PatchError("ELF has no usable section table for .dynsym")
        sections = []
        for index in range(shnum):
            at = shoff + index * shentsize
            sections.append(struct.unpack_from("<IIQQQQIIQQ", self.data, at))
        matches = []
        for section in sections:
            name, kind, flags, addr, offset, size, link, info, align, entsize = section
            if kind != 11:  # SHT_DYNSYM
                continue
            if link >= shnum or not entsize or offset + size > len(self.data):
                raise PatchError("invalid .dynsym metadata")
            strings = sections[link]
            str_off, str_size = strings[4], strings[5]
            if str_off + str_size > len(self.data):
                raise PatchError("invalid .dynsym string table")
            for at in range(offset, offset + size, entsize):
                if at + 24 > offset + size:
                    raise PatchError("truncated dynamic symbol")
                str_index, st_info, other, shndx, value, sym_size = struct.unpack_from("<IBBHQQ", self.data, at)
                if st_info & 0xF != 2 or str_index >= str_size:  # STT_FUNC
                    continue
                start = str_off + str_index
                end = self.data.find(b"\0", start, str_off + str_size)
                if end >= 0 and self.data[start:end] == wanted:
                    matches.append((value, sym_size))
        if len(matches) != 1:
            raise PatchError("expected one dynamic function %s, found %d" % (wanted.decode(), len(matches)))
        return matches[0]


# --- AArch64 -----------------------------------------------------------------------

def a64_adrp(word, va):
    if word & 0x9F000000 != 0x90000000:
        return None
    imm = (((word >> 5) & 0x7FFFF) << 2) | ((word >> 29) & 3)
    if imm & 0x100000:
        imm -= 0x200000
    return (va & ~0xFFF) + (imm << 12), word & 31  # page, destination


def a64_add_imm(word):  # ADD Xd, Xn, #imm, LSL #0
    if word & 0xFF800000 != 0x91000000:
        return None
    return (word >> 10) & 0xFFF, (word >> 5) & 31, word & 31  # imm, n, d


def a64_ldr_w32(word):  # LDR Wt, [Xn, #imm] (unsigned offset, scaled by 4)
    if word & 0xFFC00000 != 0xB9400000:
        return None
    return ((word >> 10) & 0xFFF) * 4, (word >> 5) & 31, word & 31  # offset, n, t


def a64_cmp_w32(word):  # CMP Wn, #imm == SUBS Wzr, Wn, #imm
    if word & 0xFF80001F != 0x7100001F:
        return None
    return (word >> 10) & 0xFFF, (word >> 5) & 31  # imm, n


def a64_branch(word, va):
    """('NE'|'EQ'|'JMP', target) for B.NE, B.EQ and B; None for anything else."""
    if word & 0xFF000010 == 0x54000000:  # B.cond
        imm = (word >> 5) & 0x7FFFF
        if imm & 0x40000:
            imm -= 0x80000
        return {0: "EQ", 1: "NE"}.get(word & 0xF), va + imm * 4
    if word & 0xFC000000 == 0x14000000:  # B
        imm = word & 0x3FFFFFF
        if imm & 0x2000000:
            imm -= 0x4000000
        return "JMP", va + imm * 4
    return None


def a64_leaves_block(word):
    return (word >> 26) in (0b100101, 0b000101) or (word & 0xFFFFFC1F) == 0xD65F0000  # BL, B, RET


def a64_string_refs(elf, va, limit=96):
    """String addresses formed by ADRP+ADD from `va` up to the first call, jump or return."""
    found, pages = [], {}
    for _ in range(limit):
        offset = elf.va_to_off(va)
        if offset is None:
            break
        word = u32(elf.data, offset)
        if a64_leaves_block(word):
            break
        adrp = a64_adrp(word, va)
        if adrp:
            pages[adrp[1]] = adrp[0]
        add = a64_add_imm(word)
        if add and add[1] in pages:
            target = pages[add[1]] + add[0]
            found.append(target)
            pages.pop(add[1], None)
            pages[add[2]] = target
        va += 4
    return found


def a64_site(word, va):
    """The branch slot of a CHECK, or None when it is not one we recognise."""
    if word == NOP_A64:
        return Site(va, 4, "PNE", None, struct.pack("<I", NOP_A64))
    branch = a64_branch(word, va)
    if not branch:
        return None
    kind, target = branch
    if kind == "NE":
        return Site(va, 4, kind, target, struct.pack("<I", NOP_A64))
    if kind == "EQ":
        return Site(va, 4, kind, target, struct.pack("<I", 0x14000000 | (((target - va) >> 2) & 0x3FFFFFF)))
    return Site(va, 4, "PEQ", target, struct.pack("<I", word))  # B: an earlier run's work


def a64_pairs(elf):
    """Find

        LDR Wt,[Xn,#fg]; CMP Wt,#3; <branch>
        LDR Wu,[Xn,#fg+4]; CMP Wu,#4; <branch>

    in the executable segments. The second half follows the first branch, or
    sits at its target when that branch jumps past a failure block."""
    pairs = []
    for base, size in elf.exec_ranges():
        base_va = elf.off_to_va(base)
        words = struct.unpack_from("<%dI" % (size // 4), elf.data, base)
        for i in range(len(words) - 5):
            fg = a64_ldr_w32(words[i])
            if not fg or a64_cmp_w32(words[i + 1]) != (3, fg[2]):
                continue
            first = a64_site(words[i + 2], base_va + 4 * (i + 2))
            if not first:
                continue
            j = second_half_index(first, base_va, i + 3, len(words))
            if j is None:
                continue
            bg = a64_ldr_w32(words[j])
            if not bg or (bg[1], bg[0]) != (fg[1], fg[0] + 4) or a64_cmp_w32(words[j + 1]) != (4, bg[2]):
                continue
            second = a64_site(words[j + 2], base_va + 4 * (j + 2))
            if second:
                pairs.append((first, second))
    return pairs


def a64_block_strings(elf, entry):
    return a64_string_refs(elf, entry)


def force_uffd_plan(elf):
    """Return true from KernelSupportsUffd on kernels built without uffd.

    This is deliberately a separate opt-in: it does not emulate userfaultfd and
    must be combined with -Xgc:MS or -Xgc:SS, never with the CMC collector.
    """
    if elf.machine != EM_AARCH64:
        raise PatchError("--force-uffd-support is currently implemented for AArch64 only")
    va, size = elf.dynamic_symbol(UFFD_SYMBOL)
    offset = elf.va_to_off(va)
    if offset is None or size < 8 or offset + size > len(elf.data):
        raise PatchError("KernelSupportsUffd has an invalid address or size")
    if not any(elf.va_to_off(va + n) is not None and
               u32(elf.data, elf.va_to_off(va + n)) == 0x52802340  # mov w0,#282
               for n in range(0, min(size, 0x80), 4)):
        raise PatchError("KernelSupportsUffd does not contain the expected userfaultfd syscall")
    current = elf.data[offset:offset + 8]
    if current == UFFD_RETURN_TRUE_A64:
        return Site(va, 8, "PUFFD", None, UFFD_RETURN_TRUE_A64), True
    if current != UFFD_ORIGINAL_A64:
        raise PatchError("KernelSupportsUffd prologue mismatch (%s); refusing to patch" % current.hex())
    return Site(va, 8, "UFFD", None, UFFD_RETURN_TRUE_A64), False


# --- x86_64 ------------------------------------------------------------------------

def x64_compare(data, at, end):
    """Decode ``cmp dword [base+disp32], imm8`` or ``mov r32,[base+disp32]; cmp r32,imm8``.

    Returns (length, base, displacement, immediate), or None when that is not
    what starts at ``at``.
    """
    p, rex = at, 0
    if p < end and 0x40 <= data[p] <= 0x4F:
        rex, p = data[p], p + 1
    if p + 6 < end and data[p] == 0x83:  # group-1 /7 = CMP r/m32, imm8
        modrm = data[p + 1]
        if modrm >> 6 != 0b10 or modrm & 0x38 != 0x38 or modrm & 7 == 4:  # need [base+disp32], no SIB
            return None
        return p + 7 - at, (modrm & 7) | ((rex & 1) << 3), struct.unpack_from("<i", data, p + 2)[0], data[p + 6]
    if p + 5 < end and data[p] == 0x8B:  # MOV r32, r/m32
        modrm = data[p + 1]
        if modrm >> 6 != 0b10 or modrm & 7 == 4:
            return None
        reg, base = (modrm >> 3) & 7 | ((rex >> 2 & 1) << 3), (modrm & 7) | ((rex & 1) << 3)
        disp = struct.unpack_from("<i", data, p + 2)[0]
        q, rex2 = p + 6, 0
        if q < end and 0x40 <= data[q] <= 0x4F:
            rex2, q = data[q], q + 1
        if q + 2 >= end or data[q] != 0x83 or data[q + 1] >> 6 != 0b11 or data[q + 1] & 0x38 != 0x38:
            return None
        if (data[q + 1] & 7) | ((rex2 & 1) << 3) != reg:
            return None
        return q + 3 - at, base, disp, data[q + 2]
    return None


def x64_site(data, at, end, va):
    """The branch slot of a CHECK at ``at``: (site, address after it), or (None, at)."""
    if data[at:at + 6] == NOP_X64_6:
        return Site(va, 6, "PNE", None, NOP_X64_6), at + 6
    if data[at:at + 2] == NOP_X64_2:
        return Site(va, 2, "PNE", None, NOP_X64_2), at + 2
    opcode = data[at:at + 2]
    if opcode[0] in (0x75, 0x74) or opcode == b"\x0f\x85" or opcode == b"\x0f\x84":  # JNE / JE
        near = opcode[0] == 0x0F
        length = 6 if near else 2
        disp_size, disp = (4, struct.unpack_from("<i", data, at + 2)[0]) if near else (1, struct.unpack_from("<b", data, at + 1)[0])
        target = va + length + disp
        if opcode[0] == 0x74 or opcode == b"\x0f\x84":  # JE: success jumps past the failure block
            if near:
                replac = b"\xe9" + struct.pack("<i", target - (va + 5)) + b"\x90"
            else:
                replac = b"\xeb" + struct.pack("<b", target - (va + 2))
            return Site(va, length, "EQ", target, replac), at + length
        return Site(va, length, "NE", target, NOP_X64_6 if near else NOP_X64_2), at + length
    if data[at] in (0xE9, 0xEB):  # JMP: what an earlier run made of a JE
        near = data[at] == 0xE9
        length = 5 if near else 2
        target = va + length + (struct.unpack_from("<i", data, at + 1)[0] if near
                                else struct.unpack_from("<b", data, at + 1)[0])
        if near and data[at + 5:at + 6] == b"\x90":  # our JE replacement kept the slot's width
            length = 6
        return Site(va, length, "PEQ", target, data[at:at + length]), at + length
    return None, at


def second_half_index(first, base_va, fallthrough, limit):
    """Word index of the motif's second half: the first branch's target when it
    jumps over the failure block, else the instruction after it."""
    if first.kind in ("NE", "PNE"):
        return fallthrough
    if first.target % 4 or not base_va <= first.target < base_va + 4 * (limit - 3):
        return None
    return (first.target - base_va) // 4


def x64_pairs(elf):
    """Same motif as ``a64_pairs``; either branch polarity is accepted."""
    pairs = []
    for base, size in elf.exec_ranges():
        data, end, base_va = elf.data, base + size, elf.off_to_va(base)
        for at in range(base, end - 16):
            if data[at] not in (0x83, 0x8B) and not 0x40 <= data[at] <= 0x4F:
                continue
            one = x64_compare(data, at, end)
            if not one or one[3] != 3:
                continue
            first, after = x64_site(data, at + one[0], end, base_va + at + one[0] - base)
            if first is None:
                continue
            second_at = first.target if first.kind in ("EQ", "PEQ") else base_va + after - base
            if not base_va + 16 <= second_at < base_va + size:
                continue
            two = x64_compare(data, base + second_at - base_va, end)
            if not two or (two[3], two[1], two[2]) != (4, one[1], one[2] + 4):
                continue
            second, _ = x64_site(data, base + second_at - base_va + two[0], end, second_at + two[0])
            if second is not None:
                pairs.append((first, second))
    return pairs


def x64_block_strings(elf, entry):
    """RIP-relative LEA targets in the 1 KiB from the failure block's entry.

    x86_64 has no fixed instruction width, so this is a byte scan for the LEA
    encoding rather than a decode. It only ever *adds* candidates: a stray match
    inside a displacement cannot make a required string disappear.
    """
    start, end = elf.va_to_off(entry), elf.va_to_off(entry + 0x400)
    data, found = elf.data, set()
    for p in range(start, end - 7):
        q = p
        if 0x40 <= data[q] <= 0x4F:
            q += 1
        if data[q] == 0x8D and data[q + 1] & 0xC7 == 0x05:  # LEA r64, [RIP+disp32]
            disp = struct.unpack_from("<i", data, q + 2)[0]
            found.add(elf.off_to_va(p) + (q + 6 - p) + disp)
    return found


ARCH = {
    EM_AARCH64: (a64_pairs, a64_block_strings),
    EM_X86_64: (x64_pairs, x64_block_strings),
}


# --- verification and patching -----------------------------------------------------

def failure_entry(site):
    """Where the CHECK's failure block begins, once the branch no longer leads there."""
    if site.kind == "NE":
        return site.target
    if site.kind == "EQ":
        return site.va + site.size  # the block was the fallthrough
    return None


def plan(data):
    """Describe the rewrite: (elf, [(site, expression)], already_patched, candidates_seen)."""
    elf = Elf(data)
    find_pairs, block_strings = ARCH[elf.machine]
    pairs = find_pairs(elf)
    matches = []
    for pair in pairs:
        patched = [site.kind in ("PNE", "PEQ") for site in pair]
        if any(patched):
            if all(patched):
                matches.append((pair, True))
            continue  # half patched: neither original nor ours
        if all(set(elf.string_vas(needle)) & set(block_strings(elf, failure_entry(site)))
               for site, check in zip(pair, CHECKS) for needle in check[1]):
            matches.append((pair, False))
    if len(matches) != 1:
        state = "no matching CHECK pair" if not matches else "%d matching CHECK pairs" % len(matches)
        raise PatchError("%s in this %s libart.so (%d motif candidate(s)); refusing to patch"
                         % (state, elf.label, len(pairs)))
    pair, patched = matches[0]
    return elf, [(site, check[0]) for site, check in zip(pair, CHECKS)], patched, len(pairs)


def apply(data, sites, force_uffd=None):
    elf, out = Elf(data), bytearray(data)
    patches = [site for site, _ in sites]
    if force_uffd is not None:
        patches.append(force_uffd)
    for site in patches:
        offset = elf.va_to_off(site.va)
        out[offset:offset + site.size] = site.replac
    return bytes(out)


def report(elf, sites, patched, candidates):
    print("architecture: %s" % elf.label)
    for index, (site, expression) in enumerate(sites, 1):
        offset = elf.va_to_off(site.va)
        current = elf.data[offset:offset + site.size]
        if patched:
            print("  check %d: %-52s already neutralised (%s) at va=0x%x" % (index, expression, site.kind, site.va))
            continue
        branch = ("b.ne", "b.eq") if elf.machine == EM_AARCH64 else ("jne", "je")
        print("  check %d: %-52s %s %s at va=0x%x; failure block 0x%x"
              % (index, expression, branch[site.kind == "EQ"], current.hex(), site.va, failure_entry(site)))
    print("  candidates considered: %d; branches rewritten: %d" % (candidates, 0 if patched else len(sites)))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("input")
    parser.add_argument("output", nargs="?")
    parser.add_argument("--check", action="store_true", help="verify only; write nothing")
    parser.add_argument("--force-uffd-support", action="store_true",
                        help="also make AArch64 KernelSupportsUffd return true (MS/SS only)")
    args = parser.parse_args()
    try:
        if args.check and args.output:
            raise PatchError("--check takes no output path")
        if not args.check and not args.output:
            raise PatchError("an output path is required")
        if args.output and args.input == args.output:
            raise PatchError("refusing to patch in place; pass a different output path")
        data = open(args.input, "rb").read()
        elf, sites, patched, candidates = plan(data)
        report(elf, sites, patched, candidates)
        force_uffd, force_patched = (force_uffd_plan(elf) if args.force_uffd_support else (None, False))
        if force_uffd is not None:
            state = "already returns true" if force_patched else "replacing prologue with 'mov w0,#1; ret'"
            print("  KernelSupportsUffd: %s at va=0x%x" % (state, force_uffd.va))
        print("  input: %s  sha256=%s" % (args.input, sha256(data)))
        if args.check or (patched and force_patched) or (patched and not args.force_uffd_support):
            return 0
        output = apply(data, sites, force_uffd)
        if not plan(output)[2] or plan(output)[0].data != output:
            raise PatchError("post-patch verification failed; nothing written")
        if force_uffd is not None and not force_uffd_plan(Elf(output))[1]:
            raise PatchError("KernelSupportsUffd post-patch verification failed; nothing written")
        with open(args.output, "wb") as stream:
            stream.write(output)
        print("  wrote: %s  sha256=%s" % (args.output, sha256(output)))
        return 0
    except (PatchError, OSError) as error:
        print("libart-allow-ms: %s" % error, file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
