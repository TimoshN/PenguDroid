//! Real Android ashmem for kernels that predate `F_SEAL_FUTURE_WRITE`.
use std::io;
use std::os::fd::RawFd;
use std::sync::OnceLock;

// Linux UAPI ashmem.h. The size/protection ioctls use the calling userland's
// word size, including for ARMv7 processes on an ARM64 kernel.
const IO: libc::c_ulong = 0x7700;
const WRITE: libc::c_ulong = 0x4000_0000;
const WORD: libc::c_ulong = (size_of::<usize>() as libc::c_ulong) << 16;
const SET_NAME: libc::c_ulong = WRITE | (256 << 16) | IO | 1;
const SET_SIZE: libc::c_ulong = WRITE | WORD | IO | 3;
const GET_SIZE: libc::c_ulong = IO | 4;
const SET_PROT: libc::c_ulong = WRITE | WORD | IO | 5;
const PIN: libc::c_ulong = WRITE | (8 << 16) | IO | 7;
const UNPIN: libc::c_ulong = WRITE | (8 << 16) | IO | 8;

pub(crate) fn matches(fd: RawFd) -> bool {
    // Our guest stat/fstat symbols write a Bionic struct, which on ARM32
    // is larger than libc::stat. Resolve the host functions explicitly:
    // preloading this shim can route even libc::stat calls to the guest ABI.
    type HostStat = unsafe extern "C" fn(*const libc::c_char, *mut libc::stat) -> libc::c_int;
    type HostFstat = unsafe extern "C" fn(RawFd, *mut libc::stat) -> libc::c_int;
    static DEVICE: OnceLock<Option<libc::dev_t>> = OnceLock::new();
    static FSTAT: OnceLock<Option<HostFstat>> = OnceLock::new();
    let device = DEVICE.get_or_init(|| unsafe {
        let stat: HostStat = crate::dlsym_next(b"stat\0")?;
        let mut st = std::mem::zeroed::<libc::stat>();
        (stat(c"/dev/ashmem".as_ptr(), &mut st) == 0 && st.st_mode & libc::S_IFMT == libc::S_IFCHR)
            .then_some(st.st_rdev)
    });
    let Some(device) = device else { return false };
    let Some(fstat) = *FSTAT.get_or_init(|| unsafe { crate::dlsym_next(b"fstat\0") }) else {
        return false;
    };
    unsafe {
        let mut st = std::mem::zeroed::<libc::stat>();
        fstat(fd, &mut st) == 0
            && st.st_mode & libc::S_IFMT == libc::S_IFCHR
            && st.st_rdev == *device
    }
}

pub(crate) fn create(name: &str, size: usize) -> io::Result<RawFd> {
    if size == 0 {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let fd = unsafe { libc::open(c"/dev/ashmem".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    if set_name(fd, name.as_bytes()) < 0 || set_size(fd, size) < 0 {
        let err = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(err);
    }
    Ok(fd)
}

pub(crate) fn set_name(fd: RawFd, name: &[u8]) -> libc::c_int {
    let n = name
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(name.len())
        .min(255);
    let mut buffer = [0u8; 256];
    buffer[..n].copy_from_slice(&name[..n]);
    unsafe { libc::ioctl(fd, SET_NAME, buffer.as_ptr()) }
}

pub(crate) fn set_size(fd: RawFd, size: usize) -> libc::c_int {
    unsafe { libc::ioctl(fd, SET_SIZE, size) }
}

pub(crate) fn size(fd: RawFd) -> libc::c_int {
    unsafe { libc::ioctl(fd, GET_SIZE) }
}

pub(crate) fn set_prot(fd: RawFd, prot: libc::c_int) -> libc::c_int {
    unsafe { libc::ioctl(fd, SET_PROT, prot as libc::c_ulong) }
}

pub(crate) fn pin(fd: RawFd, offset: usize, len: usize, pin: bool) -> libc::c_int {
    let (Ok(offset), Ok(len)) = (u32::try_from(offset), u32::try_from(len)) else {
        unsafe { *libc::__errno_location() = libc::EINVAL };
        return -1;
    };
    let range = [offset, len];
    unsafe { libc::ioctl(fd, if pin { PIN } else { UNPIN }, range.as_ptr()) }
}
