//! One-shot inherited Qt socketpairs. No public socket name or guest listener.
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::sync::Mutex;

pub const WEBVIEW: &str = "PENGUDROID_AURORA_WEBVIEW_FD";
pub static ART_WEBVIEW: Mutex<Option<OwnedFd>> = Mutex::new(None);

/// Called before launching any threads, once per command entry point.
pub fn take(key: &str) -> Option<OwnedFd> {
    let value = std::env::var_os(key)?;
    // SAFETY: before other threads, as for the other launch grants.
    unsafe { std::env::remove_var(key) };
    let raw = value.to_str()?.parse::<i32>().ok().filter(|fd| *fd >= 3)?;
    if std::env::var("PENGUDROID_QT_HOST").as_deref() != Ok("1") || !is_stream(raw) {
        return None;
    }
    // SAFETY: checked an inherited descriptor and atomically claimed it for
    // this launch by setting CLOEXEC; it is not owned by any other grant.
    Some(unsafe { OwnedFd::from_raw_fd(raw) })
}

pub fn is_stream(fd: i32) -> bool {
    unsafe {
        // Trust only an unnamed Unix stream on both ends; a numeric env var
        // alone cannot create a grant or substitute a listening/path socket.
        let mut ty = 0i32;
        let mut len = std::mem::size_of_val(&ty) as libc::socklen_t;
        if libc::fcntl(fd, libc::F_GETFD) != 0
            || libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&raw mut ty).cast(),
                &mut len,
            ) != 0
            || ty != libc::SOCK_STREAM
        {
            return false;
        }
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        let size = std::mem::size_of_val(&addr) as libc::socklen_t;
        let unnamed = std::mem::offset_of!(libc::sockaddr_un, sun_path) as libc::socklen_t;
        len = size;
        if libc::getsockname(fd, (&raw mut addr).cast(), &mut len) != 0
            || addr.sun_family != libc::AF_UNIX as libc::sa_family_t
            || len != unnamed
        {
            return false;
        }
        len = size;
        libc::getpeername(fd, (&raw mut addr).cast(), &mut len) == 0
            && addr.sun_family == libc::AF_UNIX as libc::sa_family_t
            && len == unnamed
            && libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == 0
    }
}

pub fn forward(cmd: &mut std::process::Command, key: &str, fd: Option<&OwnedFd>) {
    cmd.env_remove(key);
    if let Some(fd) = fd {
        let raw = fd.as_raw_fd();
        cmd.env(key, raw.to_string());
        // SAFETY: just fcntl in the child. Caller owns fd until cmd.spawn().
        unsafe {
            cmd.pre_exec(move || {
                if libc::fcntl(raw, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}
