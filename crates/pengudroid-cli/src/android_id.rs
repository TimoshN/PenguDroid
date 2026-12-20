//! Per-app identity for the hosted Android settings provider.

use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub(super) const FILE_NAME: &str = ".pengudroid-android-id";

pub(super) fn generate() -> io::Result<String> {
    Ok(format!("{:016x}", getrandom::u64()?))
}

pub(super) fn read(data_dir: &Path) -> io::Result<String> {
    read_id(&data_dir.join(FILE_NAME))
}

fn read_id(path: &Path) -> io::Result<String> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    let mut id = String::new();
    if metadata.is_file() && metadata.len() == 16 {
        file.take(17).read_to_string(&mut id)?;
    }
    if id.len() != 16 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "invalid Android ID file",
        ));
    }
    Ok(id)
}

/// The launcher creates this package's persistent data directory before binding.
/// Never replace an existing ID on a read error or expose an uncommitted value.
pub(super) fn load_or_create(data_dir: &Path) -> io::Result<String> {
    let path = data_dir.join(FILE_NAME);
    match read_id(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        result => return result,
    }

    let id = generate()?;
    // Publish a complete, private file. If another process won the first-launch
    // race, both processes must use its ID, not their own candidates.
    let mut pending = tempfile::NamedTempFile::new_in(data_dir)?;
    pending.write_all(id.as_bytes())?;
    pending.as_file().sync_all()?;
    match pending.persist_noclobber(&path) {
        Ok(_) => Ok(id),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => read_id(&path),
        Err(error) => Err(error.error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn identity_is_private_stable_and_scoped_to_app_data() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let path = first.path().join(FILE_NAME);
        let id = load_or_create(first.path()).unwrap();
        assert_eq!(id.len(), 16);
        assert!(u64::from_str_radix(&id, 16).is_ok());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(load_or_create(first.path()).unwrap(), id);
        assert_ne!(load_or_create(second.path()).unwrap(), id);
        fs::remove_file(path).unwrap();
        assert_ne!(load_or_create(first.path()).unwrap(), id);
    }

    #[test]
    fn existing_identity_is_not_silently_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        for value in [
            "000000000000001a",
            "",
            "short",
            "0123456789abcdef0",
            "z123456789abcdef",
        ] {
            fs::write(&path, value).unwrap();
            let result = load_or_create(dir.path());
            if value == "000000000000001a" {
                assert_eq!(result.unwrap(), value);
            } else {
                assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidData);
            }
            assert_eq!(fs::read_to_string(&path).unwrap(), value);
        }
        symlink(&path, dir.path().join("link")).unwrap();
        assert_eq!(
            read_id(&dir.path().join("link"))
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ELOOP)
        );
    }

    #[test]
    fn concurrent_first_launches_agree() {
        let dir = tempfile::tempdir().unwrap();
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        load_or_create(dir.path()).unwrap()
                    })
                })
                .collect();
            let ids: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
            assert!(ids.iter().all(|id| id == &ids[0]));
        });
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
