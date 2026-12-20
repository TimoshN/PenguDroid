//! Disk usage for the info page. Runs in a separate helper: a game may have
//! many thousands of files, and reading the ID or clearing data must not wait.

use super::{open_dir, pinned, visit_caches};
use crate::launcher::{aurora_package_data_dir, packaged_split_paths};
use std::collections::HashSet;
use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[derive(Default)]
pub(super) struct Usage {
    pub app: u64,
    pub data: u64,
    pub cache: u64,
}

#[derive(Default)]
struct Scanner {
    cache_dirs: HashSet<(u64, u64)>,
    hard_links: HashSet<(u64, u64)>,
    usage: Usage,
}

#[derive(Clone, Copy)]
enum Kind {
    App,
    Data,
    Cache,
}

pub(super) fn measure(
    apk: &Path,
    dir: &Path,
    prefix: &Path,
    package: &str,
) -> Result<Usage, String> {
    let mut scan = Scanner::default();
    // Installed Aurora apps ship their own runtime, native libraries and APKs.
    // For a standalone APK do not count unrelated files in its parent folder.
    let installed = aurora_package_data_dir().filter(|data| {
        matches!((apk.canonicalize(), data.canonicalize()), (Ok(a), Ok(d)) if a.starts_with(d.join("apps")))
    });
    if let Some(data) = installed {
        scan.tree(&data, Kind::App).map_err(|e| e.to_string())?;
        if let Some(version) = data.parent() {
            scan.tree(&version.join("bin"), Kind::App)
                .map_err(|e| e.to_string())?;
        }
    } else {
        scan.file(&fs::metadata(apk).map_err(|e| e.to_string())?, Kind::App);
        for split in packaged_split_paths(apk)? {
            scan.file(&fs::metadata(split).map_err(|e| e.to_string())?, Kind::App);
        }
    }
    scan.private_storage(dir, prefix, package)
        .map_err(|e| e.to_string())?;
    Ok(scan.usage)
}

impl Scanner {
    fn private_storage(&mut self, dir: &Path, prefix: &Path, package: &str) -> io::Result<()> {
        // Classify exactly the directories that the cache button clears.
        visit_caches(dir, prefix, package, |root, components| {
            if let Ok(cache) = open_dir(root, components) {
                let meta = cache.metadata()?;
                self.cache_dirs.insert((meta.dev(), meta.ino()));
            }
            Ok(())
        })?;
        self.tree(dir, Kind::Data)?;
        self.tree(prefix, Kind::Data)
    }

    fn tree(&mut self, path: &Path, kind: Kind) -> io::Result<()> {
        match open_dir(path, &[]) {
            Ok(dir) => self.walk(dir, kind),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn walk(&mut self, dir: File, mut kind: Kind) -> io::Result<()> {
        let meta = dir.metadata()?;
        if self.cache_dirs.contains(&(meta.dev(), meta.ino())) {
            kind = Kind::Cache;
        }
        for entry in fs::read_dir(pinned(&dir))? {
            let entry = entry?;
            // Android can be creating and removing cache files during a scan.
            let meta = match entry.metadata() {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                result => result?,
            };
            if meta.is_dir() {
                self.tree(&entry.path(), kind)?;
            } else if meta.is_file() {
                self.file(&meta, kind);
            }
        }
        Ok(())
    }

    fn file(&mut self, meta: &Metadata, kind: Kind) {
        if meta.nlink() > 1 && !self.hard_links.insert((meta.dev(), meta.ino())) {
            return;
        }
        // Allocated bytes, not the logical length of sparse downloads.
        let bytes = meta.blocks() * 512;
        match kind {
            Kind::App => self.usage.app += bytes,
            Kind::Data => self.usage.data += bytes,
            Kind::Cache => self.usage.cache += bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn counts_installed_files_data_and_cleared_cache_once() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let apk = root.join("game.apk");
        let dir = root.join("data");
        let prefix = root.join("prefix");
        let files = [
            apk.clone(),
            root.join("game.splits/001.apk"),
            dir.join("files/save"),
            dir.join("external_storage/Android/data/org.game/cache/item"),
            prefix.join("code_cache/tmp"),
        ];
        for file in &files {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, [1; 8192]).unwrap();
        }
        let bytes = files.map(|file| fs::metadata(file).unwrap().blocks() * 512);
        fs::hard_link(dir.join("files/save"), dir.join("duplicate")).unwrap();
        symlink(root, dir.join("loop")).unwrap();
        let sizes = measure(&apk, &dir, &prefix, "org.game").unwrap();
        assert_eq!(sizes.app, bytes[0] + bytes[1]);
        assert_eq!(sizes.data, bytes[2]);
        assert_eq!(sizes.cache, bytes[3] + bytes[4]);
        super::super::clear_cache(&dir, &prefix, "org.game").unwrap();
        let sizes = measure(&apk, &dir, &prefix, "org.game").unwrap();
        assert_eq!(sizes.cache, 0);
        assert_eq!(sizes.data, bytes[2]);
    }
}
