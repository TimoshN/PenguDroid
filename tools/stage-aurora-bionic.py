#!/usr/bin/env python3
"""Stage private API-37 runtime copies for the Aurora NDK probe, never APKs."""
import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from aurora_dex2oat_compat import adapt_bionic

ROOT = Path(__file__).resolve().parents[1]
PINS = ROOT / "crates/pengudroid-cli/src/bionic/CP2A.260605.012.sha256"
BUILD_PROP = "2907bd5d1583139d89c985de45870644b37160f32485ec72a03ef6d11f1de258"
AOSP_REV = "06356e41c5ed7b12220b24c05ba4fdb873b126a7"  # android-17.0.0_r1
BASE = b"/proc/self/fd/198/"  # directory supplied by the supervisor before exec


def read_checked(root, relative, digest):
    path = root / relative
    if not path.is_file() or path.resolve() != path:
        raise ValueError(f"expected regular file: {path}")
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"unexpected SHA-256 for {relative}")
    return data


def properties(system):
    # A GSI is not a full device. Only use runtime facts from this image;
    # no device identity, OEM, hardware, attestation or security properties.
    fields = {}
    for line in read_checked(system, "build.prop", BUILD_PROP).decode().splitlines():
        key, sep, value = line.partition("=")
        if sep and (key.startswith("ro.build.version.") or key in {
            "ro.build.id", "ro.build.date", "ro.build.date.utc", "ro.product.cpu.abi",
            "ro.system.product.cpu.abilist", "ro.system.product.cpu.abilist32",
            "ro.system.product.cpu.abilist64", "ro.dalvik.vm.native.bridge",
        }):
            fields[key] = value
    for suffix in ("", "32", "64"):
        key = "product.cpu.abilist" + suffix
        fields["ro." + key] = fields["ro.system." + key]
    if fields["ro.build.version.sdk"] != "37":
        raise ValueError("unexpected Android release")
    return "".join(f"{key}={value}\n" for key, value in sorted(fields.items()))


def property_writer(aosp, output):
    rev = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=aosp, text=True).strip()
    if rev != AOSP_REV:
        raise ValueError("requires AOSP bionic android-17.0.0_r1")
    subprocess.run(["git", "diff", "--quiet", "HEAD", "--", "libc"], cwd=aosp, check=True)
    ndk = Path(os.environ["ANDROID_NDK_HOME"]) / "toolchains/llvm/prebuilt/linux-x86_64/bin"
    libc = aosp / "libc"
    props = libc / "system_properties"
    subprocess.run([ndk / "aarch64-linux-android29-clang++", "-std=c++17", "-static",
                    "-O2", "-fno-exceptions", "-fno-rtti", "-include", "linux/xattr.h",
                    "-I", props / "include", "-I", libc / "async_safe/include", "-I", libc,
                    ROOT / "tools/aurora-bionic/properties.cpp",
                    props / "prop_area.cpp", props / "prop_info.cpp", "-o", output], check=True)


def private_paths(path, isa):
    # Only called after adapt_bionic has verified the exact input, including
    # the ABI. Preserve file size and offsets, including suffix references.
    data = path.read_bytes()

    def replace(old, new, count=1):
        nonlocal data
        if data.count(old) != count or len(new) > len(old):
            raise ValueError(f"unexpected path layout: {old!r} in {path}")
        data = data.replace(old, new.ljust(len(old), b"\0"))

    replace(b"/dev/__properties__", BASE + b"p", 3)
    if path.name == "ld-android.so":
        for name in (b"/linkerconfig/ld.config.txt", b"/system/etc/ld.config.txt",
                     b"/system/etc/ld.config." + isa.encode() + b".txt",
                     b"/system/etc/ld.config.vndk_lite.txt"):
            replace(name + b"\0", BASE + b"ld\0")
    else:
        # The signed snapshot is immutable. No property service is listening
        # inside this read-only directory; never send writes to the device.
        replace(b"/dev/socket/property_service", BASE + b"socket", 2)
    path.write_bytes(data)


def stage_art(system, stage, targets, framework=False):
    """Pinned transitive closure of dalvikvm, core JNI, ICU and the ART palette."""
    boot = stage / "boot"
    boot.mkdir()
    manifest = ROOT / "tools/aurora-bionic/art-api37.sha256"
    for line in manifest.read_text().splitlines():
        digest, rel = line.split()
        name = Path(rel).name
        if name.endswith(".so") or name.startswith("dalvikvm"):
            isa = "arm64" if "lib64" in Path(rel).parts or name == "dalvikvm64" else "arm"
            if isa not in targets:
                continue
            dst = stage / isa / ("vm" if name.startswith("dalvikvm") else name)
        elif name.endswith(".jar"):
            dst = boot / name
        else:
            dst = boot / "etc" / rel.split("etc/", 1)[1]
        data = read_checked(system, rel, digest)
        if rel == "etc/public.libraries.txt":
            public_list = data.decode()
            continue
        dst.parent.mkdir(parents=True, exist_ok=True)
        with dst.open("xb") as f:
            f.write(data)
        dst.chmod(0o755 if dst.name == "vm" else 0o644)

    if framework:
        stage_framework(system, stage, targets)
    # Framework adds more public NDK DSOs (libandroid, nativewindow, EGL,
    # GLES, ...). Filter only after staging the complete platform. Never
    # export an app library or fall back to a device copy.
    public = public_libraries(public_list, stage, targets)
    (boot / "etc/public.libraries.txt").write_text("\n".join(public) + "\n")


def public_libraries(text, stage, targets):
    public = []
    for line in text.splitlines():
        tokens = line.partition("#")[0].split()
        if not tokens:
            continue
        required = [isa for isa in targets if ("64" not in tokens or isa == "arm64")
                    and ("32" not in tokens or isa == "arm")]
        if required and all((stage / isa / tokens[0]).is_file() for isa in required):
            public.append(" ".join(tokens))
    return public


def stage_framework(system, stage, targets):
    """Platform files for app_process. APKs are not added to the boot class path."""
    root = ROOT / "tools/aurora-bionic"
    boot = stage / "boot"
    manifest = root / "framework-api37.sha256"
    for line in manifest.read_text().splitlines():
        digest, rel = line.split()
        name = Path(rel).name
        if name.endswith(".so") or rel.startswith("bin/app_process"):
            isa = "arm64" if "lib64" in Path(rel).parts or name == "app_process64" else "arm"
            if isa not in targets:
                continue
            dst = stage / isa / ("process" if name.startswith("app_process") else name)
        elif name.endswith(".jar"):
            dst = boot / name
        elif "/compatconfig/" in rel:
            dst = boot / "policy/system/etc/compatconfig" / name
        else:
            dst = boot / rel
        data = read_checked(system, rel, digest)
        dst.parent.mkdir(parents=True, exist_ok=True)
        with dst.open("xb") as f:
            f.write(data)
        dst.chmod(0o755 if dst.name == "process" else 0o644)

    locations = (root / "framework-api37.bcp").read_text().splitlines()
    for location in locations:
        if not (boot / Path(location).name).is_file():
            raise ValueError(f"missing boot jar: {location}")
    (boot / "boot.locations").write_text(":".join(locations))
    names = sorted({p.split("/")[2].replace(".", "_") for p in locations if p.startswith("/apex/")})
    for isa in targets:
        with (stage / isa / "ld").open("a") as f:
            # libnativeloader looks up the named namespace of each APEX caller.
            f.write("additional.namespaces = " + ",".join(names) + "\n")
            for name in names:
                for option in ("visible = true", "isolated = true", "links = default",
                               "link.default.allow_all_shared_libs = true"):
                    f.write(f"namespace.{name}.{option}\n")


def stage(system, aosp, dest, targets, art=False, framework=False):
    system = system.resolve(strict=True)
    pins = {name: digest for digest, name in
            (line.split() for line in PINS.read_text().splitlines())}
    text = properties(system)
    if framework:
        # Only the framework child has a linked, in-process service manager.
        # Set the initial heap before app_process starts the imageless boot.
        text += ("servicemanager.ready=true\ndalvik.vm.heapsize=192m\n"
                 "dalvik.vm.heapstartsize=48m\ndalvik.vm.usejit=false\n")
    if dest.exists() or dest.is_symlink() or dest.resolve().is_relative_to(system):
        raise ValueError("use a new staging directory outside the GSI")
    with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
        work = Path(tmp)
        writer = work / "mkprops"
        property_writer(aosp, writer)
        subprocess.run(["qemu-aarch64-static", writer, work / "p"], check=True,
                       input=text, text=True, timeout=30)
        for isa in targets:
            suffix = "64" if isa == "arm64" else ""
            base = "apex/com.android.runtime/"
            out = work / "stage" / isa
            out.mkdir(parents=True)
            shutil.copyfile(work / "p", out / "p")
            (out / "ld").write_text(
                "dir.pd = /opt/app\n[pd]\nnamespace.default.visible = true\n"
                "namespace.default.isolated = true\n"
                f"namespace.default.search.paths = {BASE.decode().rstrip('/')}\n")
            for name in ("ld-android.so", "libc.so", "libm.so", "libdl.so", "libdl_android.so"):
                linker = name == "ld-android.so"
                rel = base + (f"bin/linker{suffix}" if linker else f"lib{suffix}/bionic/{name}")
                path = out / name
                path.write_bytes(read_checked(system, rel, pins[rel]))
                if linker or name == "libc.so":
                    adapt_bionic(path, isa)
                    private_paths(path, isa)
                path.chmod(0o755 if linker else 0o644)
        if art or framework:
            stage_art(system, work / "stage", targets, framework)
        (work / "stage").rename(dest)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--art", action="store_true", help="include the core-only DEX runtime")
    parser.add_argument("--framework", action="store_true", help="include app_process and framework")
    parser.add_argument("system", type=Path)
    parser.add_argument("aosp", type=Path)
    parser.add_argument("dest", type=Path)
    parser.add_argument("targets", nargs="+", choices=("arm", "arm64"))
    args = parser.parse_args()
    stage(**vars(args))
