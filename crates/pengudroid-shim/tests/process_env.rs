#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::path::PathBuf;
use std::process::Command;

#[test]
fn preloaded_guest_environment_survives_concurrent_updates() {
    let profile = std::env::current_exe().unwrap();
    let shim = profile
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("libpengudroid_shim.so");
    assert!(
        shim.is_file(),
        "build the shim cdylib before running this probe"
    );
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/process_env.c");
    let probe = std::env::temp_dir().join(format!("pd-process-env-{}", std::process::id()));
    let build = Command::new("cc")
        .arg(fixture)
        .args(["-O2", "-pthread", "-ldl", "-o"])
        .arg(&probe)
        .output()
        .expect("a C compiler is required for the environment ABI probe");
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let result = Command::new(&probe)
        .env("LD_PRELOAD", shim)
        .env_remove("LD_LIBRARY_PATH")
        .output();
    let _ = std::fs::remove_file(probe);
    let result = result.unwrap();
    assert!(
        result.status.success(),
        "environment probe failed ({}): {}",
        result.status,
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("passed concurrent reads and updates"));
}
