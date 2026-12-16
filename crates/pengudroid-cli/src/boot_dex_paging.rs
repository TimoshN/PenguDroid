//! Reclaim the verified, read-only framework DEX mappings by default. ART
//! still verifies every boot DEX at startup. After that, Linux can fault
//! clean file data back on demand without changing ART's mapped addresses.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::{Once, OnceLock};
use std::time::Duration;

static FRAMEWORK_JAR: OnceLock<PathBuf> = OnceLock::new();
static SCHEDULED: Once = Once::new();

pub(crate) fn configure(path: PathBuf) {
    if std::env::var_os("PENGUDROID_BOOT_DEX_ON_DEMAND").map_or(true, |v| v == "1") {
        let _ = FRAMEWORK_JAR.set(path);
    }
}

/// Start after the first visible activity layer. Don't add I/O to its draw
/// path, and give the app time to finish its initial layout before reclaim.
pub(crate) fn activity_layer_visible() {
    let Some(path) = FRAMEWORK_JAR.get() else {
        return;
    };
    SCHEDULED.call_once(|| {
        if let Err(error) = std::thread::Builder::new()
            .name("boot-dex-paging".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_secs(8));
                if let Err(error) = reclaim(path) {
                    eprintln!("boot-dex paging: {error}");
                }
            })
        {
            eprintln!("boot-dex paging: could not start worker: {error}");
        }
    });
}

#[derive(Clone, Copy)]
struct FileId {
    major: u32,
    minor: u32,
    inode: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range {
    start: usize,
    len: usize,
}

fn map_header(line: &str, file: FileId, page_size: usize) -> Option<Range> {
    let mut fields = line.split_ascii_whitespace();
    let (begin, end) = fields.next()?.split_once('-')?;
    if fields.next()? != "r--p" {
        return None;
    }
    let _offset = fields.next()?;
    let (major, minor) = fields.next()?.split_once(':')?;
    if u32::from_str_radix(major, 16).ok()? != file.major
        || u32::from_str_radix(minor, 16).ok()? != file.minor
        || fields.next()?.parse::<u64>().ok()? != file.inode
    {
        return None;
    }
    let start = usize::from_str_radix(begin, 16).ok()?;
    let len = usize::from_str_radix(end, 16).ok()?.checked_sub(start)?;
    (start != 0 && len != 0 && start % page_size == 0 && len % page_size == 0)
        .then_some(Range { start, len })
}

/// Require an exact inode and clean, file-backed, read-only private VMAs.
/// Don't discard dirty COW pages, anonymous mappings, or executable code.
fn clean_ranges(smaps: &str, file: FileId, page_size: usize) -> Vec<Range> {
    let mut ranges = Vec::new();
    let mut range = None;
    let mut clean = 0u8;
    for line in smaps.lines() {
        if line
            .split_ascii_whitespace()
            .next()
            .is_some_and(|first| first.contains('-'))
        {
            range = map_header(line, file, page_size);
            clean = 0;
        } else if let Some(selected) = range {
            if let Some((field, value)) = line.split_once(':') {
                let zero_kb = value.split_ascii_whitespace().eq(["0", "kB"]);
                clean |= match field {
                    "Private_Dirty" if zero_kb => 1,
                    "Shared_Dirty" if zero_kb => 2,
                    "Anonymous" if zero_kb => 4,
                    _ => 0,
                };
                if clean == 7 {
                    ranges.push(selected);
                    range = None;
                }
            }
        }
    }
    ranges
}

fn reclaim(path: &std::path::Path) -> io::Result<()> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.ino() == 0 {
        return Err(io::Error::other("framework DEX is not a regular file"));
    }
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if page_size <= 0 {
        return Err(io::Error::last_os_error());
    }
    let identity = FileId {
        major: libc::major(meta.dev()),
        minor: libc::minor(meta.dev()),
        inode: meta.ino(),
    };
    let page_size = page_size as usize;
    let smaps = std::fs::read("/proc/self/smaps")?;
    let ranges = clean_ranges(&String::from_utf8_lossy(&smaps), identity, page_size);
    let mut advised = 0;
    let mut bytes = 0;
    for range in ranges {
        // SAFETY: this is an advisory syscall on an existing, read-only file
        // mapping. No addresses are dereferenced and future faults remain
        // valid. Unlike munmap, this preserves ART's pointers into the DEX.
        if unsafe { libc::madvise(range.start as *mut _, range.len, libc::MADV_DONTNEED) } == 0 {
            advised += 1;
            bytes += range.len;
        }
    }
    if advised == 0 {
        println!("boot-dex paging: no clean framework DEX mappings reclaimed");
        return Ok(());
    }
    // Dropping just the PTEs can make PSS look smaller while leaving the file
    // in the system page cache. Ask Linux to discard the unmapped file pages
    // too; pages still in use by this or another process may remain resident.
    let rc = unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    if rc != 0 {
        eprintln!(
            "boot-dex paging: cache advice unavailable: {}",
            io::Error::from_raw_os_error(rc)
        );
    }
    println!(
        "boot-dex paging: discard advice for {advised} framework DEX mappings ({} KiB); file cache advice {}",
        bytes / 1024,
        if rc == 0 { "accepted" } else { "unavailable" },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reclaims_only_clean_read_only_private_mappings_of_the_exact_file() {
        let clean = "Shared_Dirty: 0 kB\nPrivate_Dirty: 0 kB\nAnonymous: 0 kB\n";
        let fixture = format!(
            "1000-3000 r--p 00001000 103:0a 55 /framework.jar\n{clean}\
             3000-4000 r--p 00003000 103:0a 56 /some/other/framework.jar\n{clean}\
             4000-5000 r--p 00004000 103:0b 55 /framework.jar\n{clean}\
             5000-6000 rw-p 00005000 103:0a 55 /framework.jar\n{clean}\
             6000-7000 r-xp 00006000 103:0a 55 /framework.jar\n{clean}\
             7000-8000 r--s 00007000 103:0a 55 /framework.jar\n{clean}\
             8000-9000 r--p 00008000 103:0a 55 /framework.jar\nShared_Dirty: 0 kB\nPrivate_Dirty: 4 kB\nAnonymous: 0 kB\n\
             9000-a000 r--p 00009000 103:0a 55 /framework.jar\nShared_Dirty: 0 kB\nPrivate_Dirty: 0 kB\nAnonymous: 4 kB\n\
             a000-b000 r--p 0000a000 103:0a 55 /framework.jar\nPrivate_Dirty: 0 kB\nAnonymous: 0 kB\n\
             b000-b001 r--p 0000b000 103:0a 55 /framework.jar\n{clean}"
        );
        let id = FileId {
            major: 0x103,
            minor: 0x0a,
            inode: 55,
        };
        assert_eq!(
            clean_ranges(&fixture, id, 4096),
            [Range {
                start: 0x1000,
                len: 8192
            }]
        );
    }
}
