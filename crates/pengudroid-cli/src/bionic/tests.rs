use super::*;
use std::fs;

fn parse(extra: &[&str]) -> Result<Launch, String> {
    let args = ["--sysroot", "test-root", "--arch", "arm", "--qemu"]
        .into_iter()
        .chain(extra.iter().copied())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    Launch::parse(&args)
}

#[test]
fn separates_guest_arguments_and_requires_one_mode() {
    let plan = parse(&[
        "--apk",
        "base.apk",
        "--apk",
        "split.apk",
        "--main",
        "demo.Main",
        "--",
        "--exec",
        "a b",
    ])
    .unwrap();
    assert_eq!(plan.args, ["--exec", "a b"]);
    assert_eq!(plan.arch, RuntimeArch::Arm);
    assert_eq!(
        plan.classpath,
        [PathBuf::from("base.apk"), PathBuf::from("split.apk")]
    );
    for bad in [
        &["--list"][..],
        &["--main", "demo.Main"],
        &["--main", "--exec"],
        &["--exec", "tool", "--list"],
        &["--exec", "tool", "--apk", "a.apk"],
        &["--apk", "a.apk", "--list", "--", "arg"],
        &["--apk", "a.apk", "--main", "-Xint"],
        &["--apk", "a.apk", "--main", "M", "--arch", "arm64"],
    ] {
        assert!(parse(bad).is_err(), "{bad:?}");
    }
}

fn program(arch: RuntimeArch) -> Vec<u8> {
    let mut image = vec![0u8; 128];
    image[..6].copy_from_slice(b"\x7fELF\x01\x01");
    image[4] = arch.elf_class();
    image[16] = 3;
    image[24] = 1;
    image[64] = 3;
    if arch == RuntimeArch::Arm {
        image[18] = 40;
        image[28] = 64;
        image[42] = 32;
        image[44] = 1;
        image[68] = 128;
        image[80] = 19;
        image.extend_from_slice(b"/system/bin/linker\0");
    } else {
        image[18] = 183;
        image[32] = 64;
        image[54] = 56;
        image[56] = 1;
        image[72] = 128;
        image[96] = 21;
        image.extend_from_slice(b"/system/bin/linker64\0");
    }
    image
}

#[test]
fn requires_matching_class_machine_and_android_interpreter() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test");
    for (arch, other) in [
        (RuntimeArch::Arm, RuntimeArch::Arm64),
        (RuntimeArch::Arm64, RuntimeArch::Arm),
    ] {
        let bytes = program(arch);
        fs::write(&path, &bytes).unwrap();
        check_program(&path, arch).unwrap();
        assert!(check_program(&path, other).is_err());
        for pos in [4, 5, 16, 18, 24, 64, 129, bytes.len() - 1] {
            let mut bad = bytes.clone();
            bad[pos] ^= 1;
            fs::write(&path, bad).unwrap();
            assert!(check_program(&path, arch).is_err(), "offset {pos}");
        }
        fs::write(&path, &bytes[..80]).unwrap();
        assert!(check_program(&path, arch).is_err());
    }
}

#[test]
fn checks_hash_even_for_identical_elf_identity_and_rejects_escape() {
    let dir = tempfile::tempdir().unwrap();
    let system = dir.path().join("system");
    let relative = "apex/com.android.runtime/bin/linker";
    let dest = system.join(relative);
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    fs::write(&dest, program(RuntimeArch::Arm)).unwrap();
    assert!(verify_platform(&system, relative, RuntimeArch::Arm)
        .unwrap_err()
        .contains("expected original"));
    let outside = dir.path().join("outside");
    fs::rename(&dest, &outside).unwrap();
    std::os::unix::fs::symlink(outside, dest).unwrap();
    assert!(verify_platform(&system, relative, RuntimeArch::Arm)
        .unwrap_err()
        .contains("escapes"));
}

#[test]
fn linker_paths_use_guest_names_not_host_paths() {
    let dir = tempfile::tempdir().unwrap();
    for apex in [
        "com.android.art",
        "com.android.i18n",
        "com.android.os.statsd",
    ] {
        for sub in ["lib", "lib64", "javalib"] {
            fs::create_dir_all(dir.path().join("apex").join(apex).join(sub)).unwrap();
        }
    }
    for lib in ["lib", "lib64"] {
        let (config, search) = linker_config(dir.path(), lib).unwrap();
        assert_eq!(search, format!("/apex/com.android.runtime/{lib}/bionic:/apex/com.android.art/{lib}:/system/{lib}:/apex/com.android.i18n/{lib}:/apex/com.android.os.statsd/{lib}"));
        assert!(!config.contains(dir.path().to_str().unwrap()));
        assert!(!config.contains("/app/lib"));
        assert!(config.contains("namespace.com_android_art.visible = true"));
    }
    fs::create_dir_all(dir.path().join("apex/com.android.bad\n.inject")).unwrap();
    assert!(linker_config(dir.path(), "lib").is_err());
}
