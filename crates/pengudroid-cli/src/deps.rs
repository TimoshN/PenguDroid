//! `pengudroid deps <lib.so>` — coverage analysis for a native library.
//!
//! Loading an Android `.so` on glibc only works if every Bionic symbol it
//! imports is supplied by the `LD_PRELOAD` shim (or by glibc itself). This
//! command reads a target library's **undefined dynamic symbols** and compares
//! them against the shim's **actual exported symbols** — read from the built
//! `libpengudroid_shim.so`, so the report cannot drift from reality.
//!
//! Output classifies imports into:
//! * **bionic** — symbols the shim is expected to provide;
//! * **host** — ordinary libc/libm/etc. symbols served by glibc.
//!
//! and reports the bionic coverage gap.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use pengudroid_elf::{machine_name, read_file, Class};

/// Prefixes/exact names that indicate an Android-specific (Bionic/NDK) import.
const BIONIC_PREFIXES: &[&str] = &[
    "__android_",
    "ashmem_",
    "AAsset",
    "AAssetManager",
    "ANativeWindow",
    "ALooper_",
    "AInput",
    "ASensor",
    "AMedia",
    "ACamera",
    "android_",
    "__system_property",
    "android_dlopen",
];
const BIONIC_EXACT: &[&str] = &["property_get", "property_set", "__errno"];

/// Is this symbol one the Bionic shim is expected to provide?
pub fn is_bionic(sym: &str) -> bool {
    BIONIC_EXACT.contains(&sym) || BIONIC_PREFIXES.iter().any(|p| sym.starts_with(p))
}

/// Library directory of the installed Aurora package this executable belongs
/// to, derived from its own name: `/usr/bin/<package>` keeps its shims in
/// `/usr/share/<package>/lib` (seen as `/opt/app/<package>/current/data/lib`
/// inside the application sandbox). Unlike the compile-time
/// `PENGUDROID_AURORA_LIBDIR`, this works for a binary that the PenguDroid
/// Packager installs under a package name chosen at runtime.
pub(crate) fn package_libdir() -> Option<PathBuf> {
    if let Some(lib) = crate::launcher::aurora_package_data_dir().map(|data| data.join("lib")) {
        if lib.is_dir() {
            return Some(lib);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let name = exe.file_name()?.to_owned();
    let mut candidates = Vec::new();
    if exe.parent()? == Path::new("/usr/bin") {
        candidates.push(Path::new("/usr/share").join(&name).join("lib"));
        candidates.push(Path::new("/opt/app").join(&name).join("current/data/lib"));
    }
    // APM resolves /usr/bin/<package> to /opt/app/<package>/<version>/bin/<exe>
    // in /proc/self/exe; the data tree sits next to that version directory.
    let real = std::fs::canonicalize(&exe).unwrap_or_else(|_| exe.clone());
    if let Some(bin) = real.parent() {
        if bin.file_name()? == "bin" {
            if let Some(version_dir) = bin.parent() {
                candidates.push(version_dir.join("data/lib"));
                if let Some(package_dir) = version_dir.parent() {
                    candidates.push(package_dir.join("current/data/lib"));
                }
            }
        }
    }
    candidates.into_iter().find(|lib| lib.is_dir())
}

// Only look in the package's private provider directory. A bare libc.so
// in a search path can be a host linker script or an unrelated guest DSO.
fn packaged_shim(dir: &Path) -> Option<PathBuf> {
    ["pengudroid-bionic/libc.so", "libpengudroid_shim.so"]
        .into_iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file())
        .map(|path| std::fs::canonicalize(&path).unwrap_or(path))
}

/// Locate the built shim: explicit override, then the package's own library
/// directory (compile-time or derived from the executable name), then next to
/// this executable.
///
/// The returned path is **absolute**: it is used both as an `LD_PRELOAD` value
/// and as the target of the compat-directory symlinks, and a relative target
/// would resolve against the symlink's own directory rather than the caller's.
pub(crate) fn find_shim() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("PENGUDROID_SHIM") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(std::fs::canonicalize(&p).unwrap_or(p));
        }
    }
    if let Some(path) = option_env!("PENGUDROID_AURORA_LIBDIR")
        .and_then(|dir| packaged_shim(Path::new(dir)))
        .or_else(|| package_libdir().and_then(|dir| packaged_shim(&dir)))
    {
        return Some(path);
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidate = dir.join("libpengudroid_shim.so");
    if candidate.exists() {
        Some(std::fs::canonicalize(&candidate).unwrap_or(candidate))
    } else {
        None
    }
}

pub fn run(args: &[String]) -> i32 {
    let verbose = args.iter().any(|a| a == "-v" || a == "--verbose");
    let Some(path) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("usage: pengudroid deps [-v] <lib.so>");
        return 2;
    };

    let info = match read_file(path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("pengudroid: {e}");
            return 1;
        }
    };

    let imports: BTreeSet<&str> = info.imports.iter().map(String::as_str).collect();
    let bionic: Vec<&str> = imports.iter().copied().filter(|s| is_bionic(s)).collect();

    let shim_path = find_shim();
    let shim_exports: BTreeSet<String> = match &shim_path {
        Some(p) => match read_file(p.to_str().unwrap_or_default()) {
            Ok(e) => e.exports.into_iter().collect(),
            Err(e) => {
                eprintln!("pengudroid: warning: cannot read shim: {e}");
                BTreeSet::new()
            }
        },
        None => {
            eprintln!("pengudroid: warning: libpengudroid_shim.so not found (set PENGUDROID_SHIM)");
            BTreeSet::new()
        }
    };

    let provided: Vec<&str> = bionic
        .iter()
        .copied()
        .filter(|s| shim_exports.contains(*s))
        .collect();
    let missing: Vec<&str> = bionic
        .iter()
        .copied()
        .filter(|s| !shim_exports.contains(*s))
        .collect();

    let class = match info.class {
        Class::Elf32 => "ELF32",
        Class::Elf64 => "ELF64",
    };
    println!(
        "file:    {} ({}, {})",
        path,
        class,
        machine_name(info.machine)
    );
    println!(
        "imports: {} ({} bionic-specific)",
        imports.len(),
        bionic.len()
    );
    println!("exports: {}", info.exports.len());
    match &shim_path {
        Some(p) => println!("shim:    {} ({} symbols)", p.display(), shim_exports.len()),
        None => println!("shim:    <not found>"),
    }

    if bionic.is_empty() {
        println!("bionic coverage: n/a (no Android-specific imports)");
    } else {
        let pct = provided.len() * 100 / bionic.len();
        println!(
            "bionic coverage: {}/{} ({}%)",
            provided.len(),
            bionic.len(),
            pct
        );
        if !missing.is_empty() {
            println!("missing (would fail to load):");
            for m in &missing {
                println!("  - {m}");
            }
        }
    }

    if verbose {
        println!("\nall imports:");
        for s in &imports {
            let tag = if shim_exports.contains(*s) {
                "shim"
            } else if is_bionic(s) {
                "MISS"
            } else {
                "host"
            };
            println!("  [{tag:>4}] {s}");
        }
    }

    if missing.is_empty() {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packaged_shim_uses_only_the_private_provider_or_legacy_shim() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        std::fs::write(dir.join("libc.so"), b"unrelated").unwrap();
        assert_eq!(packaged_shim(&dir), None);
        let old = dir.join("libpengudroid_shim.so");
        std::fs::write(&old, b"legacy").unwrap();
        assert_eq!(packaged_shim(&dir), Some(old));
        let provider = dir.join("pengudroid-bionic/libc.so");
        std::fs::create_dir(provider.parent().unwrap()).unwrap();
        std::fs::write(&provider, b"provider").unwrap();
        assert_eq!(packaged_shim(&dir), Some(provider));
    }

    #[test]
    fn classifies_bionic_symbols() {
        assert!(is_bionic("__android_log_print"));
        assert!(is_bionic("ashmem_create_region"));
        assert!(is_bionic("AAssetManager_open"));
        assert!(is_bionic("__system_property_get"));
        assert!(is_bionic("android_get_device_api_level"));
        assert!(is_bionic("property_get"));
        assert!(is_bionic("__errno"));
        assert!(!is_bionic("malloc"));
        assert!(!is_bionic("memcpy"));
        assert!(!is_bionic("pthread_create"));
    }
}
