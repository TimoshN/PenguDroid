use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if !matches!(arch.as_str(), "aarch64" | "arm" | "x86_64") {
        return;
    }
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let map = manifest.join("exports.map");
    println!(
        "cargo:rustc-cdylib-link-arg=-Wl,--version-script={}",
        map.display()
    );
    println!("cargo:rerun-if-changed={}", map.display());
    compile_bionic_preload(&manifest, &arch);
}

/// Build a freestanding companion which Hybris can load through
/// HYBRIS_LD_PRELOAD. Cargo supports one cdylib output per crate, so copy the
/// companion beside the Rust DSO as an additional packaging artifact.
fn compile_bionic_preload(manifest: &Path, arch: &str) {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let output = out.join("libpengudroid_hybris_pthread_bionic.so");
    let compiler = std::env::var("CC").unwrap_or_else(|_| match arch {
        "aarch64" => "aarch64-linux-gnu-gcc".to_string(),
        "arm" => "arm-linux-gnueabihf-gcc".to_string(),
        _ => "cc".to_string(),
    });
    let source = manifest.join("bionic_preload.c");
    let map = manifest.join("bionic_exports.map");
    let mut command = Command::new(&compiler);
    command
        .args([
            "-std=gnu11",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-fPIC",
            "-fno-builtin",
            "-fno-stack-protector",
            "-nostdlib",
            "-shared",
            "-Wl,--hash-style=both",
            "-Wl,-z,relro,-z,now,-z,noexecstack",
        ])
        .arg(format!("-Wl,--version-script={}", map.display()))
        .arg("-Wl,-soname,libpengudroid_hybris_pthread_bionic.so")
        .arg(&source)
        .arg("-o")
        .arg(&output);
    if arch == "aarch64" {
        // GCC otherwise outlines AtomicUsize updates into a libgcc helper;
        // this freestanding DSO must not acquire that dependency.
        command.arg("-mno-outline-atomics");
    }
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("cannot execute {compiler}: {error}"));
    assert!(
        status.success(),
        "failed to build the Bionic preload with {compiler}"
    );

    // OUT_DIR = <profile>/build/<crate-hash>/out.
    let profile = out
        .ancestors()
        .nth(3)
        .expect("OUT_DIR has no Cargo profile directory");
    std::fs::copy(
        &output,
        profile.join("libpengudroid_hybris_pthread_bionic.so"),
    )
    .expect("cannot publish the Bionic preload beside the Rust DSO");
    println!(
        "cargo:rustc-env=PENGUDROID_BIONIC_PRELOAD_PATH={}",
        output.display()
    );
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-changed={}", map.display());
}
