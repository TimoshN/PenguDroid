//! Minimal ZIP reader for `AAssetManager`.
//!
//! An APK is a ZIP archive; `AAssetManager_open` reads entries straight out of
//! it. This module implements just enough of the format for that: the central
//! directory, stored and DEFLATE entries, and entry enumeration. It is
//! deliberately independent of the CLI's richer APK parser so the shim stays
//! self-contained (it is `LD_PRELOAD`ed into arbitrary guest processes).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt};

use memmap2::{Mmap, MmapOptions};
use miniz_oxide::inflate::decompress_to_vec;

/// One central-directory entry.
#[derive(Debug, Clone)]
pub struct Entry {
    pub method: u16,
    pub compressed_size: usize,
    pub local_offset: u64,
}

/// AAssetManager lives for the process lifetime. Keep the index, not an
/// anonymous copy of the APK. Both backends pin the opened inode, not its path.
enum Source {
    Mapped(Mmap),
    File { file: File, len: u64 },
}

impl Source {
    fn open(file: File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        let len = meta.len();
        // Only map immutable package payloads. A writable sideloaded APK
        // could be truncated underneath a live map (SIGBUS). Keep positional
        // reads for those, and for devices with limited address space.
        if meta.is_file()
            && meta.uid() == 0
            && meta.mode() & 0o222 == 0
            && len > 0
            && len <= isize::MAX as u64
        {
            // SAFETY: the installed read-only APK is managed by the package
            // manager. Updates replace the inode, never edit it in place.
            if let Ok(map) = unsafe { MmapOptions::new().map_copy_read_only(&file) } {
                return Ok(Self::Mapped(map));
            }
        }
        Ok(Self::File { file, len })
    }

    fn len(&self) -> u64 {
        match self {
            Self::Mapped(data) => data.len() as u64,
            Self::File { len, .. } => *len,
        }
    }

    fn region(&self, offset: u64, len: usize) -> Result<Cow<'_, [u8]>, String> {
        let end = offset.checked_add(len as u64).ok_or("ZIP range overflow")?;
        if end > self.len() || len > isize::MAX as usize {
            return Err("truncated ZIP range".into());
        }
        match self {
            Self::Mapped(data) => Ok(Cow::Borrowed(&data[offset as usize..end as usize])),
            Self::File { file, .. } => {
                let mut bytes = vec![0; len];
                file.read_exact_at(&mut bytes, offset)
                    .map_err(|e| e.to_string())?;
                Ok(Cow::Owned(bytes))
            }
        }
    }
}

pub struct Archive {
    data: Source,
    entries: BTreeMap<String, Entry>,
}

impl Archive {
    pub fn open(path: &str) -> Result<Archive, String> {
        let data = File::open(path)
            .and_then(Source::open)
            .map_err(|e| format!("cannot open {path}: {e}"))?;
        let entries = read_central_directory(&data)?;
        Ok(Archive { data, entries })
    }

    /// Names directly under `prefix` (one path component deep), as
    /// `AAssetDir_getNextFileName` expects.
    pub fn list_dir(&self, prefix: &str) -> Vec<String> {
        let mut out = Vec::new();
        let prefix = if prefix.is_empty() {
            String::new()
        } else if prefix.ends_with('/') {
            prefix.to_string()
        } else {
            format!("{prefix}/")
        };
        for name in self.entries.keys() {
            let Some(rest) = name.strip_prefix(&prefix) else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            let first = rest.split('/').next().unwrap_or(rest);
            if !out.iter().any(|n| n == first) {
                out.push(first.to_string());
            }
        }
        out.sort();
        out
    }

    /// Extract an entry's bytes (inflating DEFLATE entries).
    pub fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        let entry = self
            .entries
            .get(name)
            .ok_or_else(|| format!("no entry `{name}`"))?;
        let header = self.data.region(entry.local_offset, 30)?;
        if le_u32(&header, 0)? != 0x0403_4b50 {
            return Err(format!("bad local header for `{name}`"));
        }
        let start = entry.local_offset
            + 30
            + u64::from(le_u16(&header, 26)?)
            + u64::from(le_u16(&header, 28)?);
        let compressed = self.data.region(start, entry.compressed_size)?;
        match entry.method {
            0 => Ok(compressed.into_owned()),
            8 => decompress_to_vec(&compressed).map_err(|e| format!("inflate `{name}`: {e:?}")),
            m => Err(format!("unsupported compression method {m} for `{name}`")),
        }
    }
}

fn le_u16(d: &[u8], o: usize) -> Result<u16, String> {
    let b = d
        .get(o..o + 2)
        .ok_or_else(|| format!("truncated u16 at {o}"))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn le_u32(d: &[u8], o: usize) -> Result<u32, String> {
    let b = d
        .get(o..o + 4)
        .ok_or_else(|| format!("truncated u32 at {o}"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_central_directory(source: &Source) -> Result<BTreeMap<String, Entry>, String> {
    // EOCD header plus the longest possible ZIP comment.
    let window = source.len().min(65_557);
    let tail_start = source.len() - window;
    let tail = source.region(tail_start, window as usize)?;
    if tail.len() < 22 {
        return Err("file is too small to be a ZIP archive".into());
    }
    let eocd = (0..=tail.len() - 22)
        .rev()
        .find(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .ok_or("ZIP end-of-central-directory record not found")?;
    let total = le_u16(&tail, eocd + 10)? as usize;
    let size = le_u32(&tail, eocd + 12)? as usize;
    let offset = u64::from(le_u32(&tail, eocd + 16)?);
    if total > size / 46 || offset + size as u64 > tail_start + eocd as u64 {
        return Err("central directory outside ZIP".into());
    }
    // Same metadata read limit as the CLI's ApkFile, including on ARMv7.
    if size > 64 * 1024 * 1024 {
        return Err("ZIP central directory exceeds metadata read limit".into());
    }
    let directory = source.region(offset, size)?;
    let data = directory.as_ref();
    let mut out = BTreeMap::new();
    let mut off = 0;
    for n in 0..total {
        if le_u32(data, off)? != 0x0201_4b50 {
            return Err(format!("bad central directory signature for entry {n}"));
        }
        let method = le_u16(data, off + 10)?;
        let compressed_size = le_u32(data, off + 20)? as usize;
        let name_len = le_u16(data, off + 28)? as usize;
        let extra_len = le_u16(data, off + 30)? as usize;
        let comment_len = le_u16(data, off + 32)? as usize;
        let local_offset = u64::from(le_u32(data, off + 42)?);
        let name_start = off + 46;
        let name_bytes = data
            .get(name_start..name_start + name_len)
            .ok_or_else(|| format!("truncated filename for entry {n}"))?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        out.insert(
            name,
            Entry {
                method,
                compressed_size,
                local_offset,
            },
        );
        off = name_start + name_len + extra_len + comment_len;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a tiny ZIP in memory (stored entries only) so the reader can be
    /// tested without an APK on disk.
    fn tiny_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let offset = out.len();
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes()); // version
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
            out.extend_from_slice(&0u16.to_le_bytes()); // time
            out.extend_from_slice(&0u16.to_le_bytes()); // date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc (unchecked)
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&(offset as u32).to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len();
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&(cd_offset as u32).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn mapped_archive_borrows_ranges_and_inflates_entries() {
        let compressed = miniz_oxide::deflate::compress_to_vec(b"test data", 6);
        let mut zip = tiny_zip(&[("assets/test", &compressed)]);
        let cd = 30 + "assets/test".len() + compressed.len();
        zip[8..10].copy_from_slice(&8u16.to_le_bytes());
        zip[cd + 10..cd + 12].copy_from_slice(&8u16.to_le_bytes());
        zip[22..26].copy_from_slice(&9u32.to_le_bytes());
        zip[cd + 24..cd + 28].copy_from_slice(&9u32.to_le_bytes());
        let mut map = memmap2::MmapMut::map_anon(zip.len()).unwrap();
        map.copy_from_slice(&zip);
        let data = Source::Mapped(map.make_read_only().unwrap());
        assert!(matches!(data.region(0, 4), Ok(Cow::Borrowed(_))));
        assert!(data.region(u64::MAX, 1).is_err());
        assert!(data.region(data.len(), 1).is_err());
        let entries = read_central_directory(&data).unwrap();
        let archive = Archive { data, entries };
        assert_eq!(archive.read("assets/test").unwrap(), b"test data");
    }

    #[test]
    fn writable_archive_is_read_lazily_and_truncation_is_an_error() {
        let path = std::env::temp_dir().join(format!("pd-lazy-{}.zip", std::process::id()));
        std::fs::write(&path, tiny_zip(&[("assets/test", b"test")])).unwrap();
        let archive = Archive::open(path.to_str().unwrap()).unwrap();
        assert!(matches!(archive.data, Source::File { .. }));
        std::fs::write(&path, b"").unwrap();
        assert!(archive.read("assets/test").is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn reads_stored_entries_and_lists_directories() {
        let zip = tiny_zip(&[
            ("assets/a.txt", b"alpha"),
            ("assets/sub/b.bin", b"beta"),
            ("lib/x86_64/libmain.so", b"elf"),
        ]);
        let dir = std::env::temp_dir().join(format!("pd-zip-{}.zip", std::process::id()));
        std::fs::write(&dir, &zip).unwrap();
        let archive = Archive::open(dir.to_str().unwrap()).unwrap();
        // Replacing an installed APK must not redirect an existing manager.
        std::fs::remove_file(&dir).unwrap();
        assert_eq!(archive.read("assets/a.txt").unwrap(), b"alpha");
        assert_eq!(archive.read("assets/sub/b.bin").unwrap(), b"beta");
        assert!(archive.read("assets/missing").is_err());
        assert_eq!(archive.list_dir("assets"), vec!["a.txt", "sub"]);
        assert_eq!(archive.list_dir("assets/sub"), vec!["b.bin"]);
    }
}
