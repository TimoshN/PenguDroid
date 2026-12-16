#!/usr/bin/env python3
"""Build an ARMv7 or AArch64 GLES loader facade for an Aurora APK package.

Android's libGLESv2 exports Bionic dispatch trampolines, not the host driver
entry points. A guest that dlopens it and dlsyms a GL function bypasses ELF
interposition. Replace that facade (not the driver) with ABI-transparent thunks
that resolve through PenguDroid's libEGL once the function is called.
"""

import argparse
import os
from pathlib import Path
import re
import shlex
import subprocess
import tempfile


MARKER = "PENGUDROID_AARCH64_GLES_FORWARDER_1"
EXPORT = re.compile(
    r"^\s*\d+:\s+[\da-f]+\s+\d+\s+FUNC\s+(?:GLOBAL|WEAK)\s+DEFAULT\s+\d+\s+"
    r"(gl[A-Z][A-Za-z0-9_]*)(\S*)\s*$"
)


def gl_symbols(readelf_output):
    names = set()
    for line in readelf_output.splitlines():
        match = EXPORT.match(line)
        if match:
            name, version = match.groups()
            if version:
                raise ValueError(f"versioned GLES export is unsupported: {name}{version}")
            names.add(name)
    if not {"glGetString", "glBindFramebuffer", "glDrawArrays"}.issubset(names):
        raise ValueError("input is not a GLESv2 facade")
    return sorted(names)


def assembly(names):
    # The fast path is one tail branch. The first call can go through the
    # dynamic loader, so preserve x0..x8 (including indirect results), the
    # return address, and every FP/vector argument. Stack arguments remain at
    # their original offsets when the tail branch runs.
    out = [".text"]
    for i, name in enumerate(names):
        out.append(f"""
.global {name}
.type {name}, %function
.p2align 2
{name}:
    hint #34 // BTI c, a no-op on earlier AArch64 cores
    adrp x16, .Lslot{i}
    add x16, x16, :lo12:.Lslot{i}
    ldar x17, [x16]
    cbz x17, .Lresolve{i}
    br x17
.Lresolve{i}:
    adrp x17, .Lname{i}
    add x17, x17, :lo12:.Lname{i}
    b .Lresolve
.size {name}, .-{name}""")
    out.append(f"""
.Lresolve:
    .cfi_startproc
    stp x29, x30, [sp, #-224]!
    .cfi_def_cfa_offset 224
    .cfi_offset x29, -224
    .cfi_offset x30, -216
    mov x29, sp
    stp x0, x1, [sp, #16]
    stp x2, x3, [sp, #32]
    stp x4, x5, [sp, #48]
    stp x6, x7, [sp, #64]
    stp x8, x16, [sp, #80]
    stp q0, q1, [sp, #96]
    stp q2, q3, [sp, #128]
    stp q4, q5, [sp, #160]
    stp q6, q7, [sp, #192]
    mov x0, x17
    bl eglGetProcAddress
    mov x17, x0
    ldp q6, q7, [sp, #192]
    ldp q4, q5, [sp, #160]
    ldp q2, q3, [sp, #128]
    ldp q0, q1, [sp, #96]
    ldp x8, x16, [sp, #80]
    ldp x6, x7, [sp, #64]
    ldp x4, x5, [sp, #48]
    ldp x2, x3, [sp, #32]
    ldp x0, x1, [sp, #16]
    ldp x29, x30, [sp], #224
    .cfi_def_cfa_offset 0
    .cfi_restore x29
    .cfi_restore x30
    cbz x17, .Lmissing
    stlr x17, [x16]
    br x17
.Lmissing:
    // Do not cache a miss: a later current context may provide the extension.
    mov x0, xzr
    movi v0.16b, #0
    ret
    .cfi_endproc
.section .rodata
    .asciz "{MARKER}"
""")
    out += [f'.Lname{i}: .asciz "{name}"' for i, name in enumerate(names)]
    out += [".bss", ".p2align 3"]
    out += [f".Lslot{i}: .zero 8" for i in range(len(names))]
    out.append('.section .note.GNU-stack,"",%progbits')
    return "\n".join(out) + "\n"


def arm_facade(names, shim):
    # The ARM shim already exports softfp -> hardfp thunks. eglGetProcAddress
    # can return *host* hardfp pointers, so do not use the AArch64 resolver.
    # dlsym(handle, name) searches DT_NEEDED dependencies. Link only libEGL
    # and reuse its one preloaded instance, with no second GL dispatch table.
    symbols = subprocess.check_output(["readelf", "--dyn-syms", "--wide", shim], text=True)
    provided = {match.group(1) for line in symbols.splitlines() if (match := EXPORT.match(line))}
    missing = set(names) - provided
    if missing:
        raise ValueError(f"ARM EGL shim lacks GLES exports: {sorted(missing)}")
    # The loader rejects assembly-only DSOs marked soft-float on armv7hl.
    return ('.eabi_attribute 28, 1\n.section .rodata\n    .asciz "PENGUDROID_ARMV7_GLES_FORWARDER_1"\n'
            '.section .note.GNU-stack,"",%progbits\n')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("guest_gles", type=Path, help="original libGLESv2.so (symbol list)")
    parser.add_argument("shim_egl", type=Path, help="staged PenguDroid libEGL.so")
    parser.add_argument("output", type=Path)
    parser.add_argument("--cc", default=os.environ.get("CC"))
    args = parser.parse_args()
    headers = subprocess.check_output(["readelf", "-hW", args.guest_gles], text=True)
    arm = bool(re.search(r"Machine:\s+ARM\b", headers))
    if not arm and not re.search(r"Machine:\s+AArch64", headers):
        parser.error("guest GLES library is neither ARM nor AArch64")
    cc = args.cc or ("arm-linux-gnueabihf-gcc" if arm else "aarch64-linux-gnu-gcc")
    if args.shim_egl.name != "libEGL.so":
        parser.error("pass the staged libEGL.so so DT_NEEDED names the guest shim")
    try:
        names = gl_symbols(subprocess.check_output(["readelf", "--dyn-syms", "--wide", args.guest_gles], text=True))
        code = arm_facade(names, args.shim_egl) if arm else assembly(names)
    except ValueError as exc:
        parser.error(str(exc))
    with tempfile.TemporaryDirectory() as work:
        source = Path(work) / "forward.S"
        source.write_text(code, encoding="ascii")
        temp_output = Path(work) / "libGLESv2.so"
        subprocess.run([
            *shlex.split(cc), "-nostdlib", "-shared", "-Wl,--no-as-needed", "-Wl,-z,now,-z,defs,-soname,libGLESv2.so",
            "-o", temp_output, source, "-L", args.shim_egl.parent, "-l:libEGL.so",
        ], check=True)
        # Read and link the original export list before replacing any staged file.
        args.output.write_bytes(temp_output.read_bytes())
    print(f"Forwarding {len(names)} {'ARMv7' if arm else 'AArch64'} GLES functions in {args.output}")


if __name__ == "__main__":
    main()
