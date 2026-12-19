//! Resolve host pthread entry points before any guest threads can be suspended.

use std::ffi::{c_int, c_void};
use std::sync::LazyLock;

use crate::dlsym_next;

type Attr = libc::pthread_attr_t;
type Mutex = libc::pthread_mutex_t;
type MutexAttr = libc::pthread_mutexattr_t;
type Cond = libc::pthread_cond_t;
type CondAttr = libc::pthread_condattr_t;
type Clock = libc::clockid_t;
type Time = libc::timespec;

unsafe fn host_cond_symbol<T: Copy>(name: &[u8]) -> Option<T> {
    // Older x86-64 glibc's unversioned RTLD_NEXT lookup can select the
    // GLIBC_2.2.5 compatibility ABI, which does not support a custom clock.
    #[cfg(all(target_arch = "x86_64", target_env = "gnu"))]
    {
        let symbol = libc::dlvsym(
            libc::RTLD_NEXT,
            name.as_ptr().cast(),
            c"GLIBC_2.3.2".as_ptr(),
        );
        (!symbol.is_null()).then(|| std::mem::transmute_copy(&symbol))
    }
    #[cfg(not(all(target_arch = "x86_64", target_env = "gnu")))]
    {
        dlsym_next(name)
    }
}

macro_rules! host_symbols {
    ($($name:ident = $resolve:ident($($arg:ty),*);)+) => {
        pub(super) struct HostSymbols {
            $(pub(super) $name: Option<unsafe extern "C" fn($($arg),*) -> c_int>,)+
        }

        pub(super) static HOST: LazyLock<HostSymbols> = LazyLock::new(|| unsafe {
            HostSymbols {
                $($name: $resolve(concat!(stringify!($name), "\0").as_bytes()),)+
            }
        });
    };
}

host_symbols! {
    pthread_attr_init = dlsym_next(*mut Attr);
    pthread_attr_destroy = dlsym_next(*mut Attr);
    pthread_attr_setdetachstate = dlsym_next(*mut Attr, c_int);
    pthread_attr_setguardsize = dlsym_next(*mut Attr, usize);
    pthread_attr_setschedpolicy = dlsym_next(*mut Attr, c_int);
    pthread_attr_setschedparam = dlsym_next(*mut Attr, *const libc::sched_param);
    pthread_attr_setstack = dlsym_next(*mut Attr, *mut c_void, usize);
    pthread_attr_setstacksize = dlsym_next(*mut Attr, usize);
    pthread_create = dlsym_next(
        *mut libc::pthread_t,
        *const Attr,
        Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
        *mut c_void
    );
    pthread_mutexattr_init = dlsym_next(*mut MutexAttr);
    pthread_mutexattr_gettype = dlsym_next(*const MutexAttr, *mut c_int);
    pthread_mutexattr_settype = dlsym_next(*mut MutexAttr, c_int);
    pthread_mutexattr_destroy = dlsym_next(*mut MutexAttr);
    pthread_mutex_init = dlsym_next(*mut Mutex, *const MutexAttr);
    pthread_mutex_destroy = dlsym_next(*mut Mutex);
    pthread_mutex_lock = dlsym_next(*mut Mutex);
    pthread_mutex_trylock = dlsym_next(*mut Mutex);
    pthread_mutex_unlock = dlsym_next(*mut Mutex);
    pthread_mutex_timedlock = dlsym_next(*mut Mutex, *const Time);
    pthread_mutex_clocklock = dlsym_next(*mut Mutex, Clock, *const Time);
    pthread_cond_init = host_cond_symbol(*mut Cond, *const CondAttr);
    pthread_cond_destroy = host_cond_symbol(*mut Cond);
    pthread_cond_signal = host_cond_symbol(*mut Cond);
    pthread_cond_broadcast = host_cond_symbol(*mut Cond);
    pthread_cond_wait = host_cond_symbol(*mut Cond, *mut Mutex);
    pthread_cond_timedwait = host_cond_symbol(*mut Cond, *mut Mutex, *const Time);
    pthread_cond_clockwait = dlsym_next(*mut Cond, *mut Mutex, Clock, *const Time);
}
