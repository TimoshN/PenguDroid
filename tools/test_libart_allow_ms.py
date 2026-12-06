#!/usr/bin/env python3
"""Synthetic tests for tools/art/libart-allow-ms.py; no real GSI or libart.so."""
import importlib.util
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("art") / "libart-allow-ms.py"
spec = importlib.util.spec_from_file_location("libart_allow_ms", SCRIPT)
ms = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ms)

PAGE = 0x1000
TEXT = 0x1000  # vaddr of the executable page == its file offset
STRINGS = {  # NUL-terminated, placed in the read-only segment at these vaddrs
    b"foreground_collector_type_": 0x100,
    b"kCollectorTypeCMC": 0x120,
    b"background_collector_type_": 0x140,
    b"kCollectorTypeCMCBackground": 0x160,
    b"kCollectorTypeCC": 0x180,
}
FG, CMC, BG, CMC_BG, CC = (STRINGS[key] for key in (
    b"foreground_collector_type_", b"kCollectorTypeCMC",
    b"background_collector_type_", b"kCollectorTypeCMCBackground", b"kCollectorTypeCC"))
# How each CHECK's branch leaves: NE = taken on mismatch (to the failure block),
# EQ = taken on success (the failure block is the fallthrough). Compilers pick per test.
POLARITIES = (("NE", "NE"), ("NE", "EQ"), ("EQ", "EQ"), ("EQ", "NE"))


def elf64(machine, text):
    """ELF64 shared object: read-only segment 0 (headers + strings), executable page at 0x1000."""
    readonly = bytearray(PAGE)
    readonly[:7] = b"\x7fELF\x02\x01\x01"
    struct.pack_into("<HHI", readonly, 16, 3, machine, 1)  # ET_DYN
    struct.pack_into("<Q", readonly, 32, 64)  # e_phoff
    struct.pack_into("<HHHHHH", readonly, 52, 64, 56, 2, 0, 0, 0)
    for index, (flags, blob) in enumerate(((4, readonly), (5, text))):
        struct.pack_into("<IIQQQQQQ", readonly, 64 + 56 * index, 1, flags,
                         index * PAGE, index * PAGE, index * PAGE, len(blob), len(blob), PAGE)
    for string, at in STRINGS.items():
        readonly[at:at + len(string) + 1] = string + b"\0"
    return bytes(readonly) + bytes(text)


def layout(base, kinds, part, block):
    """Start addresses of the motif's two halves and of the two failure blocks."""
    at, addrs = base, {}
    addrs["part1"], at = at, at + part
    if kinds[0] == "EQ":
        addrs["fail1"], at = at, at + block
    addrs["part2"], at = at, at + part
    if kinds[1] == "EQ":
        addrs["fail2"], at = at, at + block
    for name in ("fail1", "fail2"):
        addrs.setdefault(name, at)
        at += block
    addrs["after"] = at
    return addrs


# --- AArch64 fixture assembler -----------------------------------------------------

def adrp(pc, page, rd):
    imm = ((page - (pc & ~0xFFF)) >> 12) & 0x1FFFFF  # 21-bit signed page delta
    return 0x90000000 | ((imm & 3) << 29) | ((imm >> 2) << 5) | rd


def add(rd, rn, imm):
    return 0x91000000 | imm << 10 | rn << 5 | rd


def b_cond(pc, target, kind):
    return 0x54000000 | ((((target - pc) >> 2) & 0x7FFFF) << 5) | (0 if kind == "EQ" else 1)


def bl(pc, target):
    return 0x94000000 | (((target - pc) >> 2) & 0x3FFFFFF)


def aarch64_text(specs):
    """Heap::Heap()'s shape per spec: (constant the foreground block names, background one, kinds)."""
    words = {}
    for index, (foreground, background, kinds) in enumerate(specs):
        addrs = layout(TEXT + 0x100 + 0x400 * index, kinds, 12, 20)
        part1, part2 = addrs["part1"], addrs["part2"]
        words[part1], words[part1 + 4] = 0xB940B674, 0x71000E9F  # ldr w20,[x19,#180]; cmp w20,#3
        words[part1 + 8] = b_cond(part1 + 8, addrs["fail1"] if kinds[0] == "NE" else part2, kinds[0])
        words[part2], words[part2 + 4] = 0xB940BA74, 0x7100129F  # ldr w20,[x19,#184]; cmp w20,#4
        words[part2 + 8] = b_cond(part2 + 8, addrs["fail2"] if kinds[1] == "NE" else addrs["after"], kinds[1])
        for fail, (name, constant) in ((addrs["fail1"], (FG, foreground)), (addrs["fail2"], (BG, background))):
            words[fail] = adrp(fail, 0, 19)
            words[fail + 4] = add(19, 19, name)
            words[fail + 8] = adrp(fail + 8, 0, 21)
            words[fail + 12] = add(21, 21, constant)
            words[fail + 16] = bl(fail + 16, TEXT + 0xF00)  # LogMessage::LogMessage(file, line, FATAL, -1)
    text = bytearray(PAGE)
    for va, word in words.items():
        struct.pack_into("<I", text, va - TEXT, word)
    return text


def aarch64_branch(image, va):
    return ms.a64_branch(struct.unpack_from("<I", image, va)[0], va)


# --- x86_64 fixture assembler ------------------------------------------------------

def jcc(pc, target, kind, short):
    """JE (kind EQ) or JNE (kind NE) at pc; short form when it fits and `short`."""
    if short and -128 <= target - pc - 2 <= 127:
        return bytes([0x74 if kind == "EQ" else 0x75]) + struct.pack("<b", target - pc - 2)
    return b"\x0f" + bytes([0x84 if kind == "EQ" else 0x85]) + struct.pack("<i", target - pc - 6)


def x86_64_text(specs, short=False):
    text = bytearray(PAGE)
    for index, (foreground, background, kinds) in enumerate(specs):
        part = 7 + (2 if short else 6)
        addrs = layout(TEXT + 0x100 + 0x400 * index, kinds, part, 19)
        part1, part2 = addrs["part1"], addrs["part2"]
        code = bytes.fromhex("83bbb400000003")  # cmp dword [rbx+0xb4], 3
        code += jcc(part1 + 7, addrs["fail1"] if kinds[0] == "NE" else part2, kinds[0], short)
        text[part1 - TEXT:part1 - TEXT + len(code)] = code
        code = bytes.fromhex("83bbb800000004")  # cmp dword [rbx+0xb8], 4
        code += jcc(part2 + 7, addrs["fail2"] if kinds[1] == "NE" else addrs["after"], kinds[1], short)
        text[part2 - TEXT:part2 - TEXT + len(code)] = code
        for fail, (name, constant) in ((addrs["fail1"], (FG, foreground)), (addrs["fail2"], (BG, background))):
            block = b"\x48\x8d\x35" + struct.pack("<i", name - (fail + 7))  # lea rsi, [rip+name]
            block += b"\x48\x8d\x15" + struct.pack("<i", constant - (fail + 14))
            block += b"\xe8" + struct.pack("<i", TEXT + 0xF00 - (fail + 14 + 5))  # LogMessage::LogMessage
            text[fail - TEXT:fail - TEXT + len(block)] = block
    return text


def x86_64_branch(image, va):
    """(kind, target) of the JMP/JNE/JE at va in an image."""
    if image[va] == 0xE9:
        return "JMP", va + 5 + struct.unpack_from("<i", image, va + 1)[0]
    if image[va] == 0xEB:
        return "JMP", va + 2 + struct.unpack_from("<b", image, va + 1)[0]
    near = image[va] == 0x0F
    return ("EQ" if image[va + 1 if near else va] in (0x84, 0x74) else "NE",
            va + (6 if near else 2) + (struct.unpack_from("<i", image, va + 2)[0] if near
                                       else struct.unpack_from("<b", image, va + 1)[0]))


ASSEMBLERS = {ms.EM_AARCH64: (aarch64_text, aarch64_branch), ms.EM_X86_64: (x86_64_text, x86_64_branch)}


def with_uffd_symbol(image):
    """Add a minimal .dynstr/.dynsym and a synthetic KernelSupportsUffd."""
    image = bytearray(image)
    function = TEXT + 0x800
    image[function:function + 8] = ms.UFFD_ORIGINAL_A64
    struct.pack_into("<I", image, function + 0x54, 0x52802340)  # mov w0,#282
    strings = b"\0" + ms.UFFD_SYMBOL + b"\0"
    str_off = len(image)
    image.extend(strings)
    while len(image) % 8:
        image.append(0)
    sym_off = len(image)
    image.extend(bytes(24))
    image.extend(struct.pack("<IBBHQQ", 1, 0x12, 0, 1, function, 0x80))
    while len(image) % 8:
        image.append(0)
    shoff = len(image)
    image.extend(bytes(64 * 3))
    struct.pack_into("<Q", image, 40, shoff)
    struct.pack_into("<HHH", image, 58, 64, 3, 0)
    struct.pack_into("<IIQQQQIIQQ", image, shoff + 64,
                     0, 3, 0, 0, str_off, len(strings), 0, 0, 1, 0)
    struct.pack_into("<IIQQQQIIQQ", image, shoff + 128,
                     0, 11, 0, 0, sym_off, 48, 1, 0, 8, 24)
    return bytes(image)


class AllowMarkSweepTest(unittest.TestCase):
    def image(self, machine, specs=((CMC, CMC_BG, ("NE", "NE")),), **options):
        assemble, _ = ASSEMBLERS[machine]
        return elf64(machine, assemble(list(specs), **options))

    def test_rewrites_exactly_the_two_branches_for_either_polarity(self):
        for machine, (assemble, branch) in ASSEMBLERS.items():
            for kinds in POLARITIES:
                with self.subTest(machine=elf_label(machine), kinds=kinds):
                    original = self.image(machine, ((CMC, CMC_BG, kinds),))
                    elf, sites, patched, candidates = ms.plan(original)
                    self.assertEqual((patched, candidates), (False, 1))
                    self.assertEqual([expression for _, expression in sites], [check[0] for check in ms.CHECKS])
                    self.assertEqual([site.kind for site, _ in sites], list(kinds))
                    output = ms.apply(original, sites)
                    changed = {index for index, (a, b) in enumerate(zip(original, output)) if a != b}
                    touched = set()
                    for site, _ in sites:
                        offset = elf.va_to_off(site.va)
                        touched |= set(range(offset, offset + site.size))
                        self.assertEqual(output[offset:offset + site.size], site.replac)
                        if site.kind == "NE":  # no longer branches anywhere: a NOP of the same width
                            self.assertIn(output[offset:offset + site.size],
                                          (struct.pack("<I", ms.NOP_A64), ms.NOP_X64_6, ms.NOP_X64_2))
                        else:  # still reaches the success path, now unconditionally
                            self.assertEqual(branch(output, site.va), ("JMP", site.target))
                    self.assertEqual(changed - touched, set())

    def test_second_pass_sees_it_already_patched(self):
        for machine in ASSEMBLERS:
            for kinds in POLARITIES:
                with self.subTest(machine=elf_label(machine), kinds=kinds):
                    original = self.image(machine, ((CMC, CMC_BG, kinds),))
                    output = ms.apply(original, ms.plan(original)[1])
                    self.assertTrue(ms.plan(output)[2])
                    self.assertEqual(ms.apply(output, ms.plan(output)[1]), output)

    def test_force_uffd_support_is_symbol_based_and_idempotent(self):
        original = with_uffd_symbol(self.image(ms.EM_AARCH64))
        elf, sites, _, _ = ms.plan(original)
        force, patched = ms.force_uffd_plan(elf)
        self.assertFalse(patched)
        self.assertEqual(force.va, TEXT + 0x800)
        output = ms.apply(original, sites, force)
        at = elf.va_to_off(force.va)
        self.assertEqual(output[at:at + 8], ms.UFFD_RETURN_TRUE_A64)
        self.assertTrue(ms.force_uffd_plan(ms.Elf(output))[1])
        self.assertTrue(ms.plan(output)[2])
        again = ms.force_uffd_plan(ms.Elf(output))[0]
        self.assertEqual(ms.apply(output, ms.plan(output)[1], again), output)

        broken = bytearray(original)
        broken[at] = 0
        with self.assertRaisesRegex(ms.PatchError, "prologue mismatch"):
            ms.force_uffd_plan(ms.Elf(broken))
        with self.assertRaisesRegex(ms.PatchError, "no usable section table"):
            ms.force_uffd_plan(ms.Elf(self.image(ms.EM_AARCH64)))
        with self.assertRaisesRegex(ms.PatchError, "AArch64 only"):
            ms.force_uffd_plan(ms.Elf(self.image(ms.EM_X86_64)))

    def test_short_conditional_jumps_on_x86_64(self):
        for kinds in POLARITIES:
            with self.subTest(kinds=kinds):
                original = self.image(ms.EM_X86_64, ((CMC, CMC_BG, kinds),), short=True)
                elf, sites, patched, candidates = ms.plan(original)
                self.assertEqual((patched, candidates), (False, 1))
                self.assertEqual([site.size for site, _ in sites], [2, 2])
                output = ms.apply(original, sites)
                for site, _ in sites:
                    at = elf.va_to_off(site.va)
                    if site.kind == "NE":
                        self.assertEqual(output[at:at + 2], b"\x90\x90")
                    else:
                        self.assertEqual(x86_64_branch(output, site.va), ("JMP", site.target))
                self.assertTrue(ms.plan(output)[2])

    def test_load_then_compare_shape_on_x86_64(self):
        text, kinds = bytearray(PAGE), ("NE", "NE")
        addrs = layout(TEXT + 0x100, kinds, 10 + 6, 19)
        code = bytes.fromhex("418b87b400000083f803")  # mov eax,[r15+0xb4]; cmp eax,3
        code += b"\x0f\x85" + struct.pack("<i", addrs["fail1"] - (addrs["part1"] + 16))
        code += bytes.fromhex("418b87b800000083f804")  # mov eax,[r15+0xb8]; cmp eax,4
        code += b"\x0f\x85" + struct.pack("<i", addrs["fail2"] - (addrs["part2"] + 16))
        at = addrs["part1"] - TEXT
        text[at:at + len(code)] = code
        for fail, (name, constant) in ((addrs["fail1"], (FG, CMC)), (addrs["fail2"], (BG, CMC_BG))):
            block = b"\x48\x8d\x35" + struct.pack("<i", name - (fail + 7))
            block += b"\x48\x8d\x15" + struct.pack("<i", constant - (fail + 14))
            block += b"\xe8" + struct.pack("<i", TEXT + 0xF00 - (fail + 14 + 5))
            text[fail - TEXT:fail - TEXT + len(block)] = block
        elf, sites, patched, candidates = ms.plan(elf64(ms.EM_X86_64, text))
        self.assertEqual((patched, candidates), (False, 1))

    def test_refuses_when_the_block_does_not_print_the_cmc_check(self):
        for machine in ASSEMBLERS:
            with self.subTest(machine=elf_label(machine)):
                with self.assertRaisesRegex(ms.PatchError, "no matching CHECK pair"):
                    ms.plan(self.image(machine, ((CC, CMC_BG, ("NE", "NE")),)))
                with self.assertRaisesRegex(ms.PatchError, "no matching CHECK pair"):
                    ms.plan(self.image(machine, ((CMC, CMC, ("EQ", "NE")),)))

    def test_refuses_an_ambiguous_image(self):
        for machine in ASSEMBLERS:
            with self.subTest(machine=elf_label(machine)):
                with self.assertRaisesRegex(ms.PatchError, "2 matching CHECK pairs"):
                    ms.plan(self.image(machine, ((CMC, CMC_BG, ("NE", "NE")), (CMC, CMC_BG, ("EQ", "EQ")))))

    def test_refuses_unrelated_binaries(self):
        with self.assertRaisesRegex(ms.PatchError, "no matching CHECK pair"):
            ms.plan(self.image(ms.EM_AARCH64, specs=()))
        with self.assertRaisesRegex(ms.PatchError, "64-bit little-endian ELF"):
            ms.plan(b"\x7fELF\x01\x01\x01" + bytes(60))
        foreign = self.image(ms.EM_AARCH64)
        with self.assertRaisesRegex(ms.PatchError, "unsupported ELF machine"):
            ms.plan(foreign[:18] + struct.pack("<H", 40) + foreign[20:])

    def test_command_line_patch_check_and_in_place_refusal(self):
        with tempfile.TemporaryDirectory() as directory:
            source, target = Path(directory) / "libart.so", Path(directory) / "patched.so"
            source.write_bytes(self.image(ms.EM_X86_64, ((CMC, CMC_BG, ("NE", "EQ")),)))
            run = lambda *arguments: subprocess.run([sys.executable, "-B", str(SCRIPT), *arguments],
                                                    capture_output=True, text=True)
            patched = run(str(source), str(target))
            self.assertEqual(patched.returncode, 0, patched.stderr)
            self.assertIn("branches rewritten: 2", patched.stdout)
            self.assertIn("jne", patched.stdout)
            self.assertIn("je ", patched.stdout)
            self.assertIn("already neutralised", run("--check", str(target)).stdout)
            checked = run("--check", str(source))
            self.assertEqual((checked.returncode, "already neutralised" in checked.stdout), (0, False))
            self.assertIn("background_collector_type_ == kCollectorTypeCMCBackground", checked.stdout)
            refused = run(str(source), str(source))
            self.assertEqual((refused.returncode, "refusing to patch in place" in refused.stderr), (1, True))
            self.assertEqual(run(str(source)).returncode, 1)  # no output path


def elf_label(machine):
    return "x86_64" if machine == ms.EM_X86_64 else "aarch64"


if __name__ == "__main__":
    unittest.main()
