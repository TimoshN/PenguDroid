#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::path::PathBuf;
use std::process::Command;

#[test]
fn suppression_skips_loader_finalizers_only_for_guest_exit_during_load() {
    let exe = std::env::current_exe().unwrap();
    let shim = exe
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("libpengudroid_shim.so");
    assert!(shim.is_file(), "build the shim cdylib before this test");
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/guest_exit.c");
    let probe = std::env::temp_dir().join(format!("pd-guest-exit-{}", std::process::id()));
    let library = probe.with_extension("so");
    for dest in [&probe, &library] {
        let mut cc = Command::new("cc");
        if dest == &library {
            cc.args(["-DGUEST_DSO", "-shared", "-fPIC"]);
        }
        assert!(cc
            .arg(&fixture)
            .args(["-ldl", "-o"])
            .arg(dest)
            .status()
            .unwrap()
            .success());
    }

    for (entry, suppress, skips_fini) in [
        ("guest", "1", true),
        ("guest", "0", false),
        ("host", "1", false),
        ("after-load", "1", false),
    ] {
        let output = Command::new(&probe)
            .arg(&library)
            .env("LD_PRELOAD", &shim)
            .env_remove("LD_LIBRARY_PATH")
            .env("PENGUDROID_SUPPRESS_DESTRUCTORS", suppress)
            .env("PROBE_ENTRY", entry)
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(37), "{entry}/{suppress}: {log}");
        let expected = if skips_fini { "" } else { "fini\n" };
        assert_eq!(output.stdout, expected.as_bytes(), "{entry}/{suppress}");
        assert_eq!(
            log.contains("guest exit(37)"),
            skips_fini,
            "{entry}/{suppress}"
        );
    }
    std::fs::remove_file(probe).unwrap();
    std::fs::remove_file(library).unwrap();
}
