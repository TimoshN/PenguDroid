//! Private Qt-host helper. Resolve storage exactly as `launch` does, never from
//! a package name or a path scraped from guest-writable logs.

mod usage;

use super::settings::Settings;

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub(crate) fn run(args: &[String]) -> i32 {
    match execute(args) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("pengudroid app storage: {error}");
            1
        }
    }
}

fn execute(args: &[String]) -> Result<(), String> {
    let [apk, action, rest @ ..] = args else {
        return Err("expected APK and storage action".into());
    };
    super::configure_aurora_user_dirs();
    let path = super::resolve_package_apk_path(super::expand_user_path(apk.clone()));
    let package = crate::apk::read_apk(&path)?.package;
    if !valid_package(&package) {
        return Err("invalid APK package".into());
    }
    let dir = super::app_data_path(&package);
    let prefix = super::default_prefix(&package);
    // The host reads this private stdout pipe, not the launch log. Don't
    // create an identity just because someone opened the information page.
    if action == "info" && rest.is_empty() {
        let id = open_dir(&dir, &[])
            .and_then(|root| crate::android_id::read(&pinned(&root)))
            .unwrap_or_default();
        // A broken hand-edited config must not lock users out of the editor.
        let settings = Settings::load(&prefix).ok();
        let json = serde_json::to_string(&settings).map_err(|e| e.to_string())?;
        println!("{package}\n{id}\n{json}");
        return Ok(());
    }
    if action == "save-settings" {
        let [expected, json] = rest else {
            return Err("expected package and launch settings".into());
        };
        if expected != &package {
            return Err("APK changed since opening app info".into());
        }
        let settings = Settings::parse(json.as_bytes()).map_err(|e| e.to_string())?;
        let root = open_dir(&prefix, &[]).map_err(|e| e.to_string())?;
        settings.save(&pinned(&root)).map_err(|e| e.to_string())?;
        println!("{}", serde_json::to_string(&settings).map_err(|e| e.to_string())?);
        return Ok(());
    }
    if rest != [package.as_str()] {
        return Err("APK changed since opening app info".into());
    }
    match action.as_str() {
        "usage" => {
            let sizes = usage::measure(Path::new(&path), &dir, &prefix, &package)?;
            println!("{} {} {}", sizes.app, sizes.data, sizes.cache);
            return Ok(());
        }
        "clear-cache" => clear_cache(&dir, &prefix, &package),
        "clear-data" => {
            // The Qt host stops its supervised launcher first. Hold the same
            // lock through removal so a concurrent launch cannot start ART.
            let _lock = super::acquire_launch_lock(&package)
                .map_err(|e| e.to_string())?
                .ok_or("application is still running")?;
            clear_data(&dir, &prefix)
        }
        _ => return Err("unknown storage action".into()),
    }
    .map_err(|e| e.to_string())
}

pub(super) fn valid_package(package: &str) -> bool {
    package.split('.').all(|part| {
        !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    })
}

fn clear_data(dir: &Path, prefix: &Path) -> io::Result<()> {
    empty_dir(dir, &[])?;
    // The launcher prefix also holds the guest's software keystore. Clear
    // app state only, not the environment overrides, assets or installed code.
    for name in ["files", "shared_prefs", "keystore2", "cache", "code_cache"] {
        empty_dir(prefix, &[name])?;
    }
    Ok(())
}

fn clear_cache(dir: &Path, prefix: &Path, package: &str) -> io::Result<()> {
    visit_caches(dir, prefix, package, empty_dir)
}

fn visit_caches(
    dir: &Path,
    prefix: &Path,
    package: &str,
    mut visit: impl FnMut(&Path, &[&str]) -> io::Result<()>,
) -> io::Result<()> {
    for components in [
        &["cache"][..],
        &["code_cache"],
        &["device_protected", "cache"],
        &["device_protected", "code_cache"],
        &["external_storage", "Android", "data", package, "cache"],
    ] {
        visit(dir, components)?;
    }
    visit(prefix, &["cache"])?;
    visit(prefix, &["code_cache"])
}

fn empty_dir(dir: &Path, components: &[&str]) -> io::Result<()> {
    let current = match open_dir(dir, components) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    // Keep the cache directories themselves: Android contexts memoize them.
    for entry in fs::read_dir(pinned(&current))? {
        let entry = entry?;
        // ANDROID_ID belongs to the settings provider, not to the app.
        // Leave the original file in place, even if removal is interrupted.
        if components.is_empty() && entry.file_name() == crate::android_id::FILE_NAME {
            continue;
        }
        let result = if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())
        } else {
            fs::remove_file(entry.path())
        };
        if let Err(e) = result {
            if e.kind() != ErrorKind::NotFound {
                return Err(e);
            }
        }
    }
    Ok(())
}

fn pinned(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn open_dir(dir: &Path, components: &[&str]) -> io::Result<File> {
    // ART can be running. Pin each parent while opening the next component,
    // refusing symlinks even if the guest swaps an intermediate directory.
    let open = |path: &Path| {
        File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
    };
    let mut current = open(dir)?;
    for component in components {
        current = open(&pinned(&current).join(component))?;
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn cache_preserves_login_and_reset_preserves_only_android_id() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("org.example");
        let prefix = root.path().join("prefix");
        fs::create_dir_all(prefix.join("keystore2")).unwrap();
        fs::write(prefix.join("keystore2/software-keys-v1"), b"test").unwrap();
        fs::write(prefix.join("pengudroid.env"), b"config").unwrap();
        fs::create_dir(prefix.join("cache")).unwrap();
        fs::write(prefix.join("cache/temp"), b"temp").unwrap();
        let login = dir.join("shared_prefs/login.xml");
        fs::create_dir_all(login.parent().unwrap()).unwrap();
        fs::write(&login, b"token").unwrap();
        let id = crate::android_id::load_or_create(&dir).unwrap();
        let caches = [
            "cache",
            "code_cache",
            "device_protected/cache",
            "device_protected/code_cache",
            "external_storage/Android/data/org.example/cache",
        ];
        for cache in caches {
            fs::create_dir_all(dir.join(cache).join("nested")).unwrap();
            fs::write(dir.join(cache).join("nested/.tmp"), b"data").unwrap();
        }
        let other = root.path().join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("keep"), b"data").unwrap();
        symlink(&other, dir.join("cache/link")).unwrap();
        clear_cache(&dir, &prefix, "org.example").unwrap();
        assert!(!prefix.join("cache/temp").exists());
        assert!(prefix.join("keystore2/software-keys-v1").exists());
        for cache in caches {
            assert_eq!(fs::read_dir(dir.join(cache)).unwrap().count(), 0);
        }
        assert_eq!(fs::read(login).unwrap(), b"token");
        assert_eq!(crate::android_id::read(&dir).unwrap(), id);
        symlink(&other, dir.join("link")).unwrap();
        clear_data(&dir, &prefix).unwrap();
        assert!(!prefix.join("keystore2/software-keys-v1").exists());
        assert!(prefix.join("pengudroid.env").exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(crate::android_id::load_or_create(&dir).unwrap(), id);
        assert!(other.join("keep").exists());
    }

    #[test]
    fn refuses_path_components_and_redirected_caches() {
        for bad in ["", ".", "..", "../other", "/tmp", "com.example/other"] {
            assert!(!valid_package(bad));
        }
        assert!(valid_package("com.example_1"));
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("app");
        fs::create_dir(&dir).unwrap();
        fs::create_dir(root.path().join("cache")).unwrap();
        let keep = root.path().join("cache/keep");
        fs::write(&keep, b"token").unwrap();
        symlink(root.path(), dir.join("device_protected")).unwrap();
        assert!(clear_cache(&dir, &root.path().join("prefix"), "app").is_err());
        assert!(keep.exists());
    }
}
