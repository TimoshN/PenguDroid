//! Opt-in ARM32 CPU input allocation for API-37 Codec2 on old ION kernels.
//! C++ helpers own Codec2 shared_ptr construction; this boundary has no C++
//! aggregate returns. The normal profile forwards to the original VNDK.
use std::ffi::c_void;
use std::sync::OnceLock;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct MemoryUsage {
    expected: u64,
}

pub(crate) fn enabled() -> bool {
    cfg!(target_arch = "arm")
        && std::env::var("PENGUDROID_CODEC2_ARM32").as_deref() == Ok("1")
        && ["PENGUDROID_CODEC2_AVC", "PENGUDROID_STREAMCAMERA", "PENGUDROID_CODEC2_AAC"]
            .iter()
            .any(|key| std::env::var(key).as_deref() == Ok("1"))
}

unsafe fn resolve(library: &std::ffi::CStr, name: &std::ffi::CStr) -> Option<usize> {
    let handle = libc::dlopen(library.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
    if handle.is_null() {
        return None;
    }
    let symbol = libc::dlsym(handle, name.as_ptr());
    (!symbol.is_null()).then_some(symbol as usize)
}

#[cfg_attr(target_arch = "arm", no_mangle)]
pub unsafe extern "C" fn _ZN7android14C2AllocatorIon19newLinearAllocationEj13C2MemoryUsagePNSt3__110shared_ptrI18C2LinearAllocationEE(
    this: *mut c_void,
    capacity: u32,
    usage: MemoryUsage,
    output: *mut c_void,
) -> i32 {
    if enabled() {
        type Allocate = unsafe extern "C" fn(u32, MemoryUsage, *mut c_void) -> i32;
        static HELPER: OnceLock<Option<usize>> = OnceLock::new();
        return HELPER
            .get_or_init(|| {
                resolve(
                    c"libcodec2_hidl@1.0.so",
                    c"pengudroid_codec2_arm32_allocate",
                )
            })
            .map(|symbol| std::mem::transmute::<usize, Allocate>(symbol)(capacity, usage, output))
            .unwrap_or(19); // C2_NO_INIT; never claim an allocation on failure.
    }
    type Original = unsafe extern "C" fn(*mut c_void, u32, MemoryUsage, *mut c_void) -> i32;
    static ORIGINAL: OnceLock<Option<usize>> = OnceLock::new();
    ORIGINAL.get_or_init(|| resolve(c"libcodec2_vndk.so", c"_ZN7android14C2AllocatorIon19newLinearAllocationEj13C2MemoryUsagePNSt3__110shared_ptrI18C2LinearAllocationEE"))
        .map(|symbol| std::mem::transmute::<usize, Original>(symbol)(this, capacity, usage, output))
        .unwrap_or(19)
}

#[cfg_attr(target_arch = "arm", no_mangle)]
pub unsafe extern "C" fn _ZN7android14C2AllocatorIon21priorLinearAllocationEPK13native_handlePNSt3__110shared_ptrI18C2LinearAllocationEE(
    this: *mut c_void,
    handle: *const c_void,
    output: *mut c_void,
) -> i32 {
    if enabled() {
        type Import = unsafe extern "C" fn(*const c_void, *mut c_void) -> i32;
        static HELPER: OnceLock<Option<usize>> = OnceLock::new();
        return HELPER
            .get_or_init(|| resolve(c"libcodec2_hidl@1.0.so", c"pengudroid_codec2_arm32_import"))
            .map(|symbol| std::mem::transmute::<usize, Import>(symbol)(handle, output))
            .unwrap_or(19);
    }
    type Original = unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void) -> i32;
    static ORIGINAL: OnceLock<Option<usize>> = OnceLock::new();
    ORIGINAL.get_or_init(|| resolve(c"libcodec2_vndk.so", c"_ZN7android14C2AllocatorIon21priorLinearAllocationEPK13native_handlePNSt3__110shared_ptrI18C2LinearAllocationEE"))
        .map(|symbol| std::mem::transmute::<usize, Original>(symbol)(this, handle, output))
        .unwrap_or(19)
}

#[cfg(test)]
mod tests {
    #[test]
    fn memory_usage_matches_api37_not_two_words() {
        assert_eq!(std::mem::size_of::<super::MemoryUsage>(), 8);
        assert_eq!(std::mem::align_of::<super::MemoryUsage>(), 8);
    }
}
