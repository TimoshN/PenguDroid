//! One-shot inherited Qt socketpairs. No public socket name or guest listener.
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::sync::Mutex;

pub const WEBVIEW: &str = "PENGUDROID_AURORA_WEBVIEW_FD";
pub const WINDOW: &str = "PENGUDROID_QT_WINDOW_FD";

/// A missing gate selects the original synchronous launch. Never mistake a
/// malformed or closed gate for permission to continue an early launch.
pub fn take_window() -> Result<Option<OwnedFd>, &'static str> {
    if std::env::var_os(WINDOW).is_none() {
        return Ok(None);
    }
    take(WINDOW).map(Some).ok_or("invalid Qt window transport")
}

pub static ART_WEBVIEW: Mutex<Option<OwnedFd>> = Mutex::new(None);

/// Single startup record from Qt. On phones the broker already supplies
/// the physical display size; these are the dimensions of the *item* which
/// presents that display (possibly inset). Never substitute one for the other.
/// After this record an explicitly granted channel speaks Camera2, so don't
/// buffer or consume a single byte past the record.
pub(crate) struct ReadyWindow {
    pub width: u16,
    pub height: u16,
    pub top: u16,
    pub camera: u8,
    pub modes: String,
}

pub(crate) fn read_window(
    socket: &mut std::os::unix::net::UnixStream,
) -> std::io::Result<ReadyWindow> {
    use std::io::{Error, ErrorKind, Read};
    let invalid = || Error::new(ErrorKind::InvalidData, "invalid Qt window record");
    let mut header = [0; 12];
    socket.set_read_timeout(Some(std::time::Duration::from_secs(20)))?;
    socket.read_exact(&mut header)?;
    let width = u16::from_le_bytes([header[4], header[5]]);
    let height = u16::from_le_bytes([header[6], header[7]]);
    let top = u16::from_le_bytes([header[8], header[9]]);
    let camera = header[10];
    let len = header[11] as usize;
    if &header[..4] != b"PDW1"
        || width == 0
        || height == 0
        || top > 4096
        || camera > 3
        || len > 80
        || (camera != 0 && len == 0)
    {
        return Err(invalid());
    }
    let mut modes = vec![0; len];
    socket.read_exact(&mut modes)?;
    if !modes
        .iter()
        .all(|b| b.is_ascii_digit() || matches!(b, b',' | b';'))
    {
        return Err(invalid());
    }
    socket.set_read_timeout(None)?;
    let modes = String::from_utf8(modes).map_err(|_| invalid())?;
    Ok(ReadyWindow {
        width,
        height,
        top,
        camera,
        modes,
    })
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    #[test]
    fn window_ready_is_framed_and_keeps_camera_socket_blocking() {
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        let modes = b"0,640,480,30,90";
        writer.write_all(b"PDW1\xd0\x02\xa0\x05\x32\0\x03").unwrap();
        writer.write_all(&[modes.len() as u8]).unwrap();
        writer.write_all(modes).unwrap();
        writer.write_all(b"next").unwrap();
        let ready = read_window(&mut reader).unwrap();
        assert_eq!(
            (ready.width, ready.height, ready.top, ready.camera),
            (720, 1440, 50, 3)
        );
        assert_eq!(ready.modes.as_bytes(), modes);
        assert!(reader.read_timeout().unwrap().is_none());
        let mut next = [0; 4];
        reader.read_exact(&mut next).unwrap();
        assert_eq!(&next, b"next");
    }

    #[test]
    fn window_ready_rejects_bad_headers_and_closed_host() {
        for data in [
            b"PDW1".as_slice(),
            b"PDW2\x01\0\x01\0\0\0\0\0",
            b"PDW1\x01\0\x01\0\0\0\x03\0",
            b"PDW1\x01\0\x01\0\0\0\0\xff",
            b"PDW1\x01\0\x01\0\0\0\x01\x05xx",
            b"PDW1\x01\0\x01\0\0\0\0\x01?",
        ] {
            let (mut reader, mut writer) = UnixStream::pair().unwrap();
            writer.write_all(data).unwrap();
            drop(writer);
            assert!(read_window(&mut reader).is_err());
        }
    }
}
