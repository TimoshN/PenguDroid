//! `realpath(path, NULL)` must allocate under the shim, whatever implementation
//! `dlsym(RTLD_NEXT, "realpath")` reaches. glibc 2.35 serves its compat
//! `realpath@GLIBC_2.2.5` there, which rejects NULL with EINVAL and used to
//! fail every `std::fs::canonicalize` in the ART helper.
use std::path::PathBuf;
use std::process::Command;

#[test]
fn allocating_realpath_matches_the_buffered_form() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dir = std::env::temp_dir().join(format!("pd-realpath-null-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("root/system")).unwrap();
    std::fs::write(
        dir.join("root/system/build.prop"),
        "ro.build.version.sdk=37\n",
    )
    .unwrap();
    let executable = dir.join("probe");
    let compiled = Command::new("cc")
        .arg(manifest.join("fixtures/realpath_null.c"))
        .arg("-o")
        .arg(&executable)
        .output()
        .expect("a C compiler is required for the realpath probe");
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let profile = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let shim = profile.join("libpengudroid_shim.so");
    assert!(
        shim.is_file(),
        "build the workspace shared libraries before running the realpath probe"
    );
    let root = std::fs::canonicalize(dir.join("root")).unwrap();
    let result = Command::new(&executable)
        .arg(&root)
        .arg(root.join(".").join("."))
        .env("LD_PRELOAD", &shim)
        .env_remove("LD_LIBRARY_PATH")
        .env("PENGUDROID_ROOT", &root)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        result.status.success(),
        "realpath probe failed ({}):\n{}",
        result.status,
        text
    );
    assert!(text.contains("allocating form        ok"), "{}", text);
    assert!(text.contains("caller buffer form     ok"), "{}", text);
    assert!(text.contains("inside root, allocating ok"), "{}", text);
    assert!(
        text.contains("realpath NULL and buffer forms agree"),
        "{}",
        text
    );
}
