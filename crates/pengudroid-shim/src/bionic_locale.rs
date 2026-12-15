//! The Bionic and glibc locale interfaces agree on `setlocale`'s categories,
//! but not on supported locales or on the integer values of `nl_item`.
//! Their error-text APIs also have different `strerror_r` return types.
//! Use non-default Bionic symbol versions so host DSOs keep the glibc ABI.

use libc::{c_char, c_int, locale_t};
use std::ffi::CStr;

core::arch::global_asm!(
    ".symver __pengudroid_bionic_setlocale,setlocale@LIBC",
    ".symver __pengudroid_bionic_langinfo,nl_langinfo@LIBC_O",
    ".symver __pengudroid_bionic_langinfo_l,nl_langinfo_l@LIBC_O",
    ".symver __pengudroid_bionic_strerror_r,strerror_r@LIBC",
);

#[no_mangle]
unsafe extern "C" fn __pengudroid_bionic_setlocale(
    category: c_int,
    name: *const c_char,
) -> *mut c_char {
    let name = if name.is_null() {
        name
    } else {
        match CStr::from_ptr(name).to_bytes() {
            b"C" | b"POSIX" => c"C".as_ptr(),
            b"" | b"C.UTF-8" | b"en_US.UTF-8" => c"C.UTF-8".as_ptr(),
            _ => {
                *libc::__errno_location() = libc::ENOENT;
                return std::ptr::null_mut();
            }
        }
    };
    libc::setlocale(category, name)
}

/// Android `<langinfo.h>` numbers items consecutively; glibc encodes the
/// locale category and the index within that category.
fn glibc_item(item: c_int) -> Option<libc::nl_item> {
    Some(match item {
        1 => libc::CODESET,
        2 => libc::D_T_FMT,
        3 => libc::D_FMT,
        4 => libc::T_FMT,
        5 => libc::T_FMT_AMPM,
        6 => libc::AM_STR,
        7 => libc::PM_STR,
        8..=14 => libc::DAY_1 + item - 8,
        15..=21 => libc::ABDAY_1 + item - 15,
        22..=33 => libc::MON_1 + item - 22,
        34..=45 => libc::ABMON_1 + item - 34,
        46 => libc::ERA,
        47 => libc::ERA_D_FMT,
        48 => libc::ERA_D_T_FMT,
        49 => libc::ERA_T_FMT,
        50 => libc::ALT_DIGITS,
        51 => libc::RADIXCHAR,
        52 => libc::THOUSEP,
        53 => libc::YESEXPR,
        54 => libc::NOEXPR,
        55 => libc::CRNCYSTR,
        _ => return None,
    })
}

#[no_mangle]
unsafe extern "C" fn __pengudroid_bionic_langinfo(item: c_int) -> *mut c_char {
    match glibc_item(item) {
        Some(item) => libc::nl_langinfo(item),
        None => c"".as_ptr().cast_mut(),
    }
}

// Bionic libc++ expects a POSIX status code, not the GNU ABI's char *.
// Treating that pointer as a status can abort a normal std::error_code::message().
#[no_mangle]
unsafe extern "C" fn __pengudroid_bionic_strerror_r(
    error: c_int,
    buffer: *mut c_char,
    len: usize,
) -> c_int {
    if len == 0 {
        return libc::ERANGE;
    }
    let errno = libc::__errno_location();
    let saved = *errno;
    // The Rust libc declaration uses glibc's integer-returning XSI entry.
    let mut result = libc::strerror_r(error, buffer, len);
    if result == libc::EINVAL {
        let n = libc::snprintf(buffer, len, c"Unknown error %d".as_ptr(), error);
        result = if n >= 0 && (n as usize) < len {
            0
        } else {
            libc::ERANGE
        };
    }
    *errno = saved;
    result
}

#[no_mangle]
unsafe extern "C" fn __pengudroid_bionic_langinfo_l(item: c_int, locale: locale_t) -> *mut c_char {
    unsafe extern "C" {
        fn nl_langinfo_l(item: libc::nl_item, locale: locale_t) -> *mut c_char;
    }
    match glibc_item(item) {
        Some(item) => nl_langinfo_l(item, locale),
        None => c"".as_ptr().cast_mut(),
    }
}
