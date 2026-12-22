//! Bionic funopen streams use int byte counts and return the new seek position.
//! glibc fopencookie uses size_t/ssize_t and an in/out off64_t pointer instead.
use libc::{c_char, c_int, c_long, c_void, FILE};

type Read = unsafe extern "C" fn(*mut c_void, *mut c_char, c_int) -> c_int;
type Write = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int;
type Seek<T> = unsafe extern "C" fn(*mut c_void, T, c_int) -> T;
type Close = unsafe extern "C" fn(*mut c_void) -> c_int;

#[repr(C)]
struct HostCallbacks {
    read: Option<unsafe extern "C" fn(*mut c_void, *mut c_char, usize) -> isize>,
    write: Option<unsafe extern "C" fn(*mut c_void, *const c_char, usize) -> isize>,
    seek: Option<unsafe extern "C" fn(*mut c_void, *mut i64, c_int) -> c_int>,
    close: Close,
}

extern "C" {
    fn fopencookie(cookie: *mut c_void, mode: *const c_char, callbacks: HostCallbacks)
        -> *mut FILE;
}

enum Offset {
    Native(Seek<c_long>),
    Large(Seek<i64>),
}

struct Cookie {
    data: *mut c_void,
    read: Option<Read>,
    write: Option<Write>,
    seek: Option<Offset>,
    close: Option<Close>,
}

unsafe extern "C" fn read(ptr: *mut c_void, buf: *mut c_char, size: usize) -> isize {
    let c = &*ptr.cast::<Cookie>();
    (c.read.unwrap())(c.data, buf, size.min(c_int::MAX as usize) as c_int) as isize
}

unsafe extern "C" fn write(ptr: *mut c_void, buf: *const c_char, size: usize) -> isize {
    let c = &*ptr.cast::<Cookie>();
    let n = (c.write.unwrap())(c.data, buf, size.min(c_int::MAX as usize) as c_int);
    // glibc's cookie_write_function_t returns zero, not -1, on error.
    n.max(0) as isize
}

unsafe extern "C" fn seek(ptr: *mut c_void, pos: *mut i64, whence: c_int) -> c_int {
    let c = &*ptr.cast::<Cookie>();
    let result = match c.seek.as_ref().unwrap() {
        Offset::Large(f) => f(c.data, *pos, whence),
        Offset::Native(f) => {
            // Legacy armeabi-v7a funopen uses 32-bit off_t, unlike funopen64.
            let offset = *pos as c_long;
            if offset as i64 != *pos {
                *libc::__errno_location() = libc::EOVERFLOW;
                return -1;
            }
            f(c.data, offset, whence) as i64
        }
    };
    if result == -1 {
        return -1;
    }
    *pos = result;
    0
}

unsafe extern "C" fn close(ptr: *mut c_void) -> c_int {
    let c = Box::from_raw(ptr.cast::<Cookie>());
    c.close.map_or(0, |f| f(c.data))
}

impl Cookie {
    unsafe fn open(self) -> *mut FILE {
        let mode = match (self.read.is_some(), self.write.is_some()) {
            (true, true) => c"r+",
            (true, false) => c"r",
            (false, true) => c"w",
            (false, false) => {
                *libc::__errno_location() = libc::EINVAL;
                return std::ptr::null_mut();
            }
        };
        let callbacks = HostCallbacks {
            read: self.read.map(|_| read as _),
            write: self.write.map(|_| write as _),
            seek: self.seek.as_ref().map(|_| seek as _),
            close,
        };
        // On success fclose owns the adapter, never the caller's data.
        let ptr = Box::into_raw(Box::new(self));
        let file = fopencookie(ptr.cast(), mode.as_ptr(), callbacks);
        if file.is_null() {
            drop(Box::from_raw(ptr));
        }
        file
    }
}

#[no_mangle]
pub unsafe extern "C" fn funopen(
    data: *mut c_void,
    read: Option<Read>,
    write: Option<Write>,
    seek: Option<Seek<c_long>>,
    close: Option<Close>,
) -> *mut FILE {
    Cookie {
        data,
        read,
        write,
        seek: seek.map(Offset::Native),
        close,
    }
    .open()
}

#[no_mangle]
pub unsafe extern "C" fn funopen64(
    data: *mut c_void,
    read: Option<Read>,
    write: Option<Write>,
    seek: Option<Seek<i64>>,
    close: Option<Close>,
) -> *mut FILE {
    Cookie {
        data,
        read,
        write,
        seek: seek.map(Offset::Large),
        close,
    }
    .open()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn funopen_requires_io_and_forwards_buffered_output_and_close() {
        unsafe extern "C" fn put(data: *mut c_void, src: *const c_char, n: c_int) -> c_int {
            let bytes = &mut *data.cast::<Vec<u8>>();
            bytes.extend_from_slice(std::slice::from_raw_parts(src.cast(), n as usize));
            n
        }
        unsafe extern "C" fn finish(data: *mut c_void) -> c_int {
            (*data.cast::<Vec<u8>>()).push(b'!');
            0
        }
        unsafe {
            assert!(funopen(std::ptr::null_mut(), None, None, None, None).is_null());
            assert_eq!(*libc::__errno_location(), libc::EINVAL);
            let mut bytes = Vec::<u8>::new();
            let file = funopen(
                std::ptr::addr_of_mut!(bytes).cast(),
                None,
                Some(put),
                None,
                Some(finish),
            );
            assert!(!file.is_null());
            assert_eq!(libc::fwrite(b"hello".as_ptr().cast(), 1, 5, file), 5);
            assert_eq!(libc::fclose(file), 0);
            assert_eq!(bytes, b"hello!");
        }
    }

    #[test]
    fn funopen64_supports_large_offsets_and_read_callbacks() {
        unsafe extern "C" fn get(_: *mut c_void, dst: *mut c_char, n: c_int) -> c_int {
            if n == 0 {
                return 0;
            }
            *dst = 42;
            1
        }
        unsafe extern "C" fn reposition(data: *mut c_void, offset: i64, _: c_int) -> i64 {
            *data.cast::<i64>() = offset;
            offset
        }
        unsafe {
            let mut position = 0i64;
            let file = funopen64(
                std::ptr::addr_of_mut!(position).cast(),
                Some(get),
                None,
                Some(reposition),
                None,
            );
            assert!(!file.is_null());
            assert_eq!(libc::fseeko64(file, 1 << 33, libc::SEEK_SET), 0);
            assert_eq!(position, 1 << 33);
            assert_eq!(libc::fgetc(file), 42);
            assert_eq!(libc::fclose(file), 0);
        }
    }
}
