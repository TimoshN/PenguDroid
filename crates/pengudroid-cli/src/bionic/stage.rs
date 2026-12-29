//! Assemble an immutable single-APK payload for the portable framework.
//! Never run app code during staging. Guest ART verifies the installed APK.
use super::{apk, check_elf, regular_file, RuntimeArch};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let [input, dest, targets @ ..] = args else {
        return Err("stage-apk needs an APK, new directory and target ABI".into());
    };
    if targets.is_empty() || targets.len() > 2 {
        return Err("specify arm, arm64 or both".into());
    }
    let input = regular_file(Path::new(input))?;
    let dest = Path::new(dest);
    if dest.symlink_metadata().is_ok() {
        return Err(format!("refusing to replace {}", dest.display()));
    }
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let tmp = tempfile::Builder::new()
        .prefix("pd-app-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
        .map_err(|e| e.to_string())?;
    let apk_path = tmp.path().join("base.apk");
    fs::copy(input, &apk_path).map_err(|e| e.to_string())?;
    fs::set_permissions(&apk_path, fs::Permissions::from_mode(0o444)).map_err(|e| e.to_string())?;
    let name = apk_path.to_str().ok_or("non-UTF8 staging path")?;
    let info = apk::read_apk(name)?;
    if info.split_name.is_some() {
        return Err("a split APK is not a standalone app".into());
    }
    let launcher = info
        .launcher_component
        .ok_or("no enabled exported MAIN/LAUNCHER component")?;
    if launcher.is_empty() || launcher.chars().any(char::is_control) {
        return Err("invalid launcher component".into());
    }
    fs::write(tmp.path().join("launcher"), &launcher).map_err(|e| e.to_string())?;
    let libs = apk::native_libs(name)?;
    for target in targets {
        let (abi, arch) = match target.as_str() {
            "arm" => ("armeabi-v7a", RuntimeArch::Arm),
            "arm64" => ("arm64-v8a", RuntimeArch::Arm64),
            _ => return Err(format!("unknown ABI {target}")),
        };
        let dir = tmp.path().join(abi);
        if dir.exists() {
            return Err(format!("duplicate ABI {abi}"));
        }
        let stage = apk::stage_original_libraries(tmp.path(), &[name.to_owned()], abi)?;
        let mut count = 0;
        for entry in fs::read_dir(stage.path()).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            check_elf(&path, arch)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o444))
                .map_err(|e| e.to_string())?;
            count += 1;
        }
        if count == 0 && !libs.is_empty() {
            return Err(format!("APK has no {abi} native libraries"));
        }
        fs::rename(stage.path(), &dir).map_err(|e| e.to_string())?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
        println!(
            "bionic: {} launcher={launcher} {abi}: {count} original DSOs",
            info.package
        );
    }
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755))
        .map_err(|e| e.to_string())?;
    fs::rename(tmp.path(), dest).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_only_standalone_launchable_apks_without_replacing_output() {
        let root = tempfile::tempdir().unwrap();
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/simple-activity/SimpleActivity.apk"
        );
        let dest = root.path().join("app");
        let mut args = vec![
            file.to_string(),
            dest.display().to_string(),
            "arm".into(),
            "arm".into(),
        ];
        assert!(run(&args).is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
        args[3] = "arm64".into();
        run(&args).unwrap();
        assert_eq!(
            fs::read(dest.join("base.apk")).unwrap(),
            fs::read(file).unwrap()
        );
        assert_eq!(
            fs::read_to_string(dest.join("launcher")).unwrap(),
            "org.pengudroid.simpleactivity.MainActivity"
        );
        assert!(dest.join("armeabi-v7a").is_dir() && dest.join("arm64-v8a").is_dir());
        assert!(run(&args).is_err());
    }
}
