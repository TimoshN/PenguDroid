//! Some Qt application sandboxes expose /proc/cpuinfo but hide the sysfs
//! CPU lists. Older Android NDK cpu-features intersects `present` and
//! `possible` and reports one core if either list is empty. For plain reads
//! only, supply a snapshot of the IDs already visible in /proc/cpuinfo. This
//! is not a request for access to sysfs, nor a change to thread affinity.

use std::ffi::{c_char, c_int, CStr};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};

fn list_path(path: &[u8]) -> bool {
    matches!(
        path,
        b"/sys/devices/system/cpu/present" | b"/sys/devices/system/cpu/possible"
    )
}

fn cpu_list(info: &str) -> Option<String> {
    let mut ids = Vec::new();
    for (name, value) in info.lines().filter_map(|line| line.split_once(':')) {
        if name.trim() == "processor" {
            ids.push(value.trim().parse::<u32>().ok()?);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    let mut ids = ids.into_iter();
    let mut first = ids.next()?;
    let mut last = first;
    let mut out = String::new();
    for next in ids {
        if last.checked_add(1) != Some(next) {
            append_range(&mut out, first, last);
            out.push(',');
            first = next;
        }
        last = next;
    }
    append_range(&mut out, first, last);
    out.push('\n');
    Some(out)
}

fn append_range(out: &mut String, first: u32, last: u32) {
    out.push_str(&first.to_string());
    if first != last {
        out.push('-');
        out.push_str(&last.to_string());
    }
}

fn snapshot(data: &[u8], flags: c_int) -> Option<OwnedFd> {
    unsafe {
        let fd = libc::syscall(
            libc::SYS_memfd_create,
            c"pd-cpu-list".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        ) as c_int;
        if fd < 0 {
            return None;
        }
        let temp = OwnedFd::from_raw_fd(fd);
        if libc::write(fd, data.as_ptr().cast(), data.len()) != data.len() as isize {
            return None;
        }
        let seals =
            libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
        if libc::fcntl(fd, libc::F_ADD_SEALS, seals) < 0 {
            return None;
        }
        // Reopen read-only, with an independent offset and the requested CLOEXEC.
        let path = std::ffi::CString::new(format!("/proc/self/fd/{}", temp.as_raw_fd())).ok()?;
        let ro = libc::syscall(libc::SYS_openat, libc::AT_FDCWD, path.as_ptr(), flags, 0) as c_int;
        (ro >= 0).then(|| OwnedFd::from_raw_fd(ro))
    }
}

fn plain_read(flags: c_int) -> bool {
    flags & !(libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_LARGEFILE | libc::O_NOCTTY)
        == libc::O_RDONLY
}

/// Invoked by the open family after the real syscall. Keep both its FD and
/// errno intact unless the fallback succeeds. Never rewrite a readable list.
/// # Safety
/// `path` is the C string passed to openat; `fd` is its fresh result.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_cpu_list_open(
    path: *const c_char,
    flags: c_int,
    fd: c_int,
    error: c_int,
) -> c_int {
    if path.is_null() || !plain_read(flags) || !list_path(CStr::from_ptr(path).to_bytes()) {
        return fd;
    }
    if fd < 0
        && !matches!(
            error,
            libc::EACCES | libc::EPERM | libc::ENOENT | libc::ENOTDIR
        )
    {
        return fd;
    }
    let enabled = match std::env::var_os("PENGUDROID_CPU_TOPOLOGY").as_deref() {
        None => std::env::var_os("PENGUDROID_QT_HOST").is_some(),
        Some(value) => value == "1",
    };
    if !enabled {
        return fd;
    }
    if fd >= 0 {
        let mut b = 0u8;
        if libc::pread(fd, (&mut b as *mut u8).cast(), 1, 0) != 0 {
            return fd;
        }
    }
    let Some(list) = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| cpu_list(&s))
    else {
        return fd;
    };
    let Some(replacement) = snapshot(list.as_bytes(), flags) else {
        return fd;
    };
    if fd >= 0 {
        libc::close(fd);
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        eprintln!(
            "[cpu-topology] using visible /proc/cpuinfo IDs {} for unavailable sysfs CPU lists (errno={error})",
            list.trim()
        );
    });
    replacement.into_raw_fd()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cpu_ids_preserve_holes_and_reject_missing_or_invalid_ids() {
        let info = "processor\t: 0\nprocessor : 1\nProcessor : ARM\nprocessor : 3\nprocessor : 6\nprocessor : 4\nprocessor : 4\n";
        assert_eq!(cpu_list(info).as_deref(), Some("0-1,3-4,6\n"));
        assert_eq!(cpu_list("processor: 0").as_deref(), Some("0\n"));
        assert_eq!(cpu_list("model name: ARM"), None);
        assert_eq!(cpu_list("processor: 1\nprocessor: bad"), None);
    }
    #[test]
    fn only_plain_reads_of_two_exact_paths() {
        for p in ["present", "possible"] {
            assert!(list_path(format!("/sys/devices/system/cpu/{p}").as_bytes()))
        }
        assert!(!list_path(b"/sys/devices/system/cpu/online"));
        assert!(!list_path(b"/sys/devices/system/cpu/present/extra"));
        assert!(plain_read(libc::O_RDONLY | libc::O_CLOEXEC));
        for flag in [
            libc::O_WRONLY,
            libc::O_RDWR,
            libc::O_CREAT,
            libc::O_TRUNC,
            libc::O_PATH,
            libc::O_DIRECTORY,
        ] {
            assert!(!plain_read(flag));
        }
    }
    #[test]
    fn real_list_keeps_its_offset_and_non_topology_errors_are_preserved() {
        use std::io::{Read, Seek};
        let path = c"/sys/devices/system/cpu/present";
        let mut f = std::fs::File::from(snapshot(b"4-7\n", 0).unwrap());
        let mut first = [0; 1];
        f.read_exact(&mut first).unwrap();
        unsafe {
            assert_eq!(
                __pengudroid_cpu_list_open(path.as_ptr(), 0, f.as_raw_fd(), 0),
                f.as_raw_fd()
            );
            assert_eq!(
                __pengudroid_cpu_list_open(path.as_ptr(), 0, -1, libc::EMFILE),
                -1
            );
        }
        assert_eq!(f.stream_position().unwrap(), 1);
    }

    #[test]
    fn snapshot_is_read_only_seekable_and_honors_cloexec() {
        use std::io::{Read, Seek};
        for flags in [0, libc::O_CLOEXEC] {
            let ro = snapshot(b"0-7\n", flags).unwrap();
            unsafe {
                assert_eq!(
                    libc::fcntl(ro.as_raw_fd(), libc::F_GETFL) & libc::O_ACCMODE,
                    libc::O_RDONLY
                );
                assert_eq!(
                    libc::fcntl(ro.as_raw_fd(), libc::F_GETFD) & libc::FD_CLOEXEC != 0,
                    flags != 0
                );
            }
            let mut f = std::fs::File::from(ro);
            for _ in 0..2 {
                let mut s = String::new();
                f.read_to_string(&mut s).unwrap();
                assert_eq!(s, "0-7\n");
                f.rewind().unwrap();
            }
        }
    }
}
