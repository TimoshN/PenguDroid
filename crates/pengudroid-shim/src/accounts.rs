//! Android passwd/group lookups. Do not query host NSS: it describes other
//! accounts and glibc's passwd would overrun a Bionic LP32 output by one word.
//! These are name lookups, not changes to credentials or to getuid/getgid.
use std::cell::UnsafeCell;
use std::ffi::{c_char, c_int, CStr};
use std::ptr;

#[path = "android_ids.rs"]
mod ids;
use ids::PLATFORM_IDS;

const USER_RANGE: u32 = 100_000;

fn platform_name(id: u32) -> Option<&'static str> {
    PLATFORM_IDS.iter().find(|x| x.0 == id).map(|x| x.1)
}

// Bionic libc/bionic/grp_pwd.cpp: only selected platform IDs are valid
// for secondary users, and the shared GID range is global.
fn name_for(id: u32, group: bool) -> Option<String> {
    if let Some(name) = platform_name(id) {
        return Some(name.to_owned());
    }
    let user = id / USER_RANGE;
    let app = id % USER_RANGE;
    Some(match app {
        1000 | 1001 | 1002 | 1007 | 1027 | 1068 | 1073 | 2000 => {
            format!("u{user}_{}", platform_name(app)?)
        }
        10000..=19999 => format!("u{user}_a{}", app - 10000),
        20000..=29999 if group => format!("u{user}_a{}_cache", app - 20000),
        30000..=39999 if group => format!("u{user}_a{}_ext", app - 30000),
        40000..=49999 if group => format!("u{user}_a{}_ext_cache", app - 40000),
        50000..=59999 if group && user == 0 => format!("all_a{}", app - 50000),
        90000..=99999 => format!("u{user}_i{}", app - 90000),
        _ => return None,
    })
}

fn id_for(name: &str, group: bool) -> Option<u32> {
    let builtin = |s: &str| PLATFORM_IDS.iter().find(|x| x.1 == s).map(|x| x.0);
    if let Some(id) = builtin(name) {
        return Some(id);
    }
    let (prefix, suffix) = name.split_once('_')?;
    let user = if prefix == "all" { 0 } else { prefix.strip_prefix('u')?.parse::<u32>().ok()? };
    let app = if let Some(id) = builtin(suffix) {
        id
    } else {
        let (num, kind) = suffix.split_once('_').unwrap_or((suffix, ""));
        let start: u32 = match (prefix, num.as_bytes().first()?, kind) {
            ("all", b'a', "") => 50000,
            (_, b'a', "") => 10000,
            (_, b'a', "cache") => 20000,
            (_, b'a', "ext") => 30000,
            (_, b'a', "ext_cache") => 40000,
            (_, b'i', "") => 90000,
            _ => return None,
        };
        start.checked_add(num[1..].parse().ok()?)?
    };
    let id = user.checked_mul(USER_RANGE)?.checked_add(app)?;
    (name_for(id, group)?.as_str() == name).then_some(id)
}

#[repr(C)]
struct Passwd {
    name: *mut c_char,
    password: *mut c_char,
    uid: u32,
    gid: u32,
    #[cfg(target_pointer_width = "64")]
    gecos: *mut c_char,
    dir: *mut c_char,
    shell: *mut c_char,
}

trait Record: Sized {
    const GROUP: bool;
    unsafe fn fill(id: u32, name: &str, buf: *mut c_char, len: usize) -> Option<Self>;
}

impl Record for Passwd {
    const GROUP: bool = false;

    unsafe fn fill(id: u32, name: &str, buf: *mut c_char, len: usize) -> Option<Self> {
        let dir = if id % USER_RANGE < 10000 { "/" } else { "/data" };
        let strings = format!("{name}\0{dir}\0/bin/sh\0");
        if len < strings.len() {
            return None;
        }
        ptr::copy_nonoverlapping(strings.as_ptr().cast(), buf, strings.len());
        let home = buf.add(name.len() + 1);
        Some(Self {
            name: buf,
            password: ptr::null_mut(),
            uid: id,
            gid: id,
            #[cfg(target_pointer_width = "64")]
            gecos: ptr::null_mut(),
            dir: home,
            shell: home.add(dir.len() + 1),
        })
    }
}

impl Record for libc::group {
    const GROUP: bool = true;

    unsafe fn fill(id: u32, name: &str, buf: *mut c_char, len: usize) -> Option<Self> {
        let pad = buf.align_offset(align_of::<*mut c_char>());
        let offset = pad.checked_add(2 * size_of::<*mut c_char>())?;
        if len.checked_sub(offset)? <= name.len() {
            return None;
        }
        let members = buf.add(pad).cast::<*mut c_char>();
        let text = buf.add(offset);
        ptr::copy_nonoverlapping(name.as_ptr().cast(), text, name.len());
        *text.add(name.len()) = 0;
        members.write(text);
        members.add(1).write(ptr::null_mut());
        Some(Self { gr_name: text, gr_passwd: ptr::null_mut(), gr_gid: id, gr_mem: members })
    }
}

unsafe fn lookup<T: Record>(
    id: Option<u32>, out: *mut T, buf: *mut c_char, len: usize, result: *mut *mut T,
) -> c_int {
    *result = ptr::null_mut();
    let Some(id) = id else { return libc::ENOENT };
    let Some(name) = name_for(id, T::GROUP) else { return libc::ENOENT };
    let Some(entry) = T::fill(id, &name, buf, len) else { return libc::ERANGE };
    out.write(entry);
    *result = out;
    0
}

unsafe fn by_name<T: Record>(name: *const c_char) -> Option<u32> {
    id_for(CStr::from_ptr(name).to_str().ok()?, T::GROUP)
}

// The non-reentrant APIs share storage per family and thread, never between
// passwd and group. The public aliases are versioned in the cdylib only.
macro_rules! accounts {
    ($record:ty, $by_id:ident, $by_name:ident, $id_r:ident, $name_r:ident, $tls:ident) => {
        thread_local! {
            static $tls: UnsafeCell<(std::mem::MaybeUninit<$record>, [c_char; 256])> =
                const { UnsafeCell::new((std::mem::MaybeUninit::uninit(), [0; 256])) };
        }

        #[export_name = concat!("__pengudroid_", stringify!($id_r))]
        unsafe extern "C" fn $id_r(
            id: u32, out: *mut $record, buf: *mut c_char, len: usize, result: *mut *mut $record,
        ) -> c_int {
            lookup(Some(id), out, buf, len, result)
        }

        #[export_name = concat!("__pengudroid_", stringify!($name_r))]
        unsafe extern "C" fn $name_r(
            name: *const c_char, out: *mut $record, buf: *mut c_char, len: usize, result: *mut *mut $record,
        ) -> c_int {
            lookup(by_name::<$record>(name), out, buf, len, result)
        }

        #[export_name = concat!("__pengudroid_", stringify!($by_id))]
        unsafe extern "C" fn $by_id(id: u32) -> *mut $record {
            $tls.with(|cell| {
                let (out, buf) = &mut *cell.get();
                let mut result = ptr::null_mut();
                let err = $id_r(id, out.as_mut_ptr(), buf.as_mut_ptr(), buf.len(), &mut result);
                if err != 0 {
                    *libc::__errno_location() = err;
                }
                result
            })
        }

        #[export_name = concat!("__pengudroid_", stringify!($by_name))]
        unsafe extern "C" fn $by_name(name: *const c_char) -> *mut $record {
            match by_name::<$record>(name) {
                Some(id) => $by_id(id),
                None => {
                    *libc::__errno_location() = libc::ENOENT;
                    ptr::null_mut()
                }
            }
        }
    };
}

accounts!(Passwd, getpwuid, getpwnam, getpwuid_r, getpwnam_r, PASSWD);
accounts!(libc::group, getgrgid, getgrnam, getgrgid_r, getgrnam_r, GROUP);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_names_round_trip_in_their_own_namespace() {
        for &(id, name) in PLATFORM_IDS {
            assert_eq!(id_for(name, false), Some(id));
            assert_eq!(name_for(id, true).as_deref(), Some(name));
        }
        for (id, name, group) in [
            (101000, "u1_system", false), (10001, "u0_a1", false),
            (299999, "u2_i9999", false), (120003, "u1_a3_cache", true),
            (130007, "u1_a7_ext", true), (140009, "u1_a9_ext_cache", true),
            (50017, "all_a17", true),
        ] {
            assert_eq!(name_for(id, group).as_deref(), Some(name));
            assert_eq!(id_for(name, group), Some(id));
        }
        assert_eq!(name_for(100000, false), None);
        assert_eq!(name_for(150001, true), None);
        assert_eq!(id_for("u1_a3_cache", false), None);
        assert_eq!(id_for("u4294967295_i0", true), None);
    }
}
