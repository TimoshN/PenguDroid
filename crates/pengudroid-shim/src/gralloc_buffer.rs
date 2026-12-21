//! Gralloc-backed decoder output buffers: the guest half of zero-copy video.
//!
//! With `PENGUDROID_VIDEO_ZERO_COPY=1`, `GraphicBufferAllocator::allocate` asks
//! the graphics shim (`__pengudroid_gralloc_*` in `video_gralloc.rs`) for a host
//! gralloc YV12 buffer instead of a memfd. The software decoder maps it through
//! the host gralloc lock (`lockYCbCr` here), and the GPU consumer imports the
//! very same buffer as its own EGLImage. Nothing converts pixels on the CPU.
//!
//! Every buffer exists twice in this one process: the host `native_handle_t`
//! libgralloc owns (the `cookie`) and any number of guest copies with
//! duplicated descriptors, as Binder unflattening and `importBuffer` produce.
//! The vendor EGL import only accepts the allocating handle, so each copy is
//! resolved back to its `cookie`: by address for the copies this module made,
//! and otherwise by comparing open file descriptions with `kcmp(2)`, which
//! tells two descriptors of the same dma-buf apart from two dma-bufs.
use std::collections::HashMap;
use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::ahardwarebuffer::NativeWindowBuffer;

/// One buffer as the graphics shim allocated it. The layout is shared with
/// `crates/pengudroid-gleshim/src/video_gralloc.rs`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GrallocView {
    pub cookie: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: i32,
    pub usage: u32,
}

/// Flat on purpose: a nested `GrallocView` would be padded to a multiple of
/// 8 and shift every field after it on ARM32, where the graphics shim writes
/// them without that padding.
#[repr(C)]
#[derive(Clone, Copy)]
struct GrallocInfo {
    cookie: u64,
    width: u32,
    height: u32,
    stride: u32,
    format: i32,
    usage: u32,
    num_fds: i32,
    num_ints: i32,
    fds: [i32; 8],
    ints: [i32; MAX_INTS],
}

impl Default for GrallocInfo {
    fn default() -> Self {
        Self {
            cookie: 0,
            width: 0,
            height: 0,
            stride: 0,
            format: 0,
            usage: 0,
            num_fds: 0,
            num_ints: 0,
            fds: [0; 8],
            ints: [0; MAX_INTS],
        }
    }
}

impl GrallocInfo {
    fn view(&self) -> GrallocView {
        GrallocView {
            cookie: self.cookie,
            width: self.width,
            height: self.height,
            stride: self.stride,
            format: self.format,
            usage: self.usage,
        }
    }
}

type Ready = unsafe extern "C" fn() -> i32;
type Allocate = unsafe extern "C" fn(u32, u32, i32, u32, *mut GrallocInfo) -> i32;
type Lock = unsafe extern "C" fn(u64, u32, *mut *mut u8) -> i32;
type Unlock = unsafe extern "C" fn(u64) -> i32;
type Release = unsafe extern "C" fn(u64) -> i32;

struct Api {
    ready: Ready,
    allocate: Allocate,
    lock: Lock,
    unlock: Unlock,
    release: Release,
}

/// Resolved once the graphics shim is mapped; before that nothing here is
/// available and the memfd allocator serves every request.
fn api() -> Option<&'static Api> {
    static API: OnceLock<Api> = OnceLock::new();
    if let Some(api) = API.get() {
        return Some(api);
    }
    // SAFETY: every symbol is a plain function of the already mapped graphics
    // shim; a missing one leaves the feature off.
    unsafe {
        let symbol = |name: &[u8]| {
            std::ffi::CStr::from_bytes_with_nul_unchecked(name)
                .to_bytes()
                .as_ptr()
                .cast()
        };
        let ready = libc::dlsym(libc::RTLD_DEFAULT, symbol(b"__pengudroid_gralloc_ready\0"));
        let allocate = libc::dlsym(
            libc::RTLD_DEFAULT,
            symbol(b"__pengudroid_gralloc_allocate_v2\0"),
        );
        let lock = libc::dlsym(libc::RTLD_DEFAULT, symbol(b"__pengudroid_gralloc_lock\0"));
        let unlock = libc::dlsym(libc::RTLD_DEFAULT, symbol(b"__pengudroid_gralloc_unlock\0"));
        let release = libc::dlsym(
            libc::RTLD_DEFAULT,
            symbol(b"__pengudroid_gralloc_release\0"),
        );
        if ready.is_null()
            || allocate.is_null()
            || lock.is_null()
            || unlock.is_null()
            || release.is_null()
        {
            return None;
        }
        let api = Api {
            ready: std::mem::transmute(ready),
            allocate: std::mem::transmute(allocate),
            lock: std::mem::transmute(lock),
            unlock: std::mem::transmute(unlock),
            release: std::mem::transmute(release),
        };
        let _ = API.set(api);
        API.get()
    }
}

thread_local! {
    static WINDOW_LOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// GraphicBufferAllocator is called synchronously during Surface::lock.
/// Keep the CPU producer scope local to the thread performing that lock.
pub(crate) fn with_window_lock(f: impl FnOnce() -> i32) -> i32 {
    WINDOW_LOCK.with(|active| {
        let saved = active.replace(true);
        let rc = f();
        active.set(saved);
        rc
    })
}

fn flag_set() -> bool {
    std::env::var("PENGUDROID_VIDEO_ZERO_COPY").is_ok_and(|value| {
        let value = value.trim();
        value == "window" || value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
    })
}

/// Whether gralloc-backed buffers are to be used. A negative answer is never
/// cached: the graphics shim may be mapped after the first query.
pub fn enabled() -> bool {
    static ON: AtomicBool = AtomicBool::new(false);
    if ON.load(Ordering::Acquire) {
        return true;
    }
    if !flag_set() {
        return false;
    }
    let Some(api) = api() else {
        return false;
    };
    // SAFETY: the export only reports the graphics shim's own state.
    if unsafe { (api.ready)() } == 1 {
        ON.store(true, Ordering::Release);
        true
    } else {
        false
    }
}

/// `native_handle_t`: three header words, then `num_fds` descriptors, then
/// `num_ints` opaque words.
const NATIVE_HANDLE_VERSION: i32 = 12;
const MAX_FDS: usize = 8;
// v2 supports vendor handles larger than the Qt video transport limit.
const MAX_INTS: usize = 128;

unsafe fn header(handle: *const c_void) -> Option<(i32, i32)> {
    if handle.is_null() {
        return None;
    }
    let words = handle.cast::<i32>();
    let version = *words;
    let num_fds = *words.add(1);
    let num_ints = *words.add(2);
    (version == NATIVE_HANDLE_VERSION
        && (1..=MAX_FDS as i32).contains(&num_fds)
        && (0..=MAX_INTS as i32).contains(&num_ints))
    .then_some((num_fds, num_ints))
}

struct Allocation {
    width: u32,
    height: u32,
    stride: u32,
    format: i32,
    usage: u32,
    // A vendor handle address is reusable; it cannot identify Qt cache entries.
    id: u32,
    storage_width: u32,
    /// One duplicate of every descriptor, to recognise copies by `kcmp`.
    identity: Vec<OwnedFd>,
    copies: usize,
}

struct Copy {
    cookie: u64,
    /// Every descriptor, each owned by this copy.
    descriptors: Vec<OwnedFd>,
    words: usize,
}

#[derive(Default)]
struct State {
    allocations: HashMap<u64, Allocation>,
    copies: HashMap<usize, Copy>,
}

fn state<F, T>(f: F) -> T
where
    F: FnOnce(&mut State) -> T,
{
    static STATE: Mutex<Option<State>> = Mutex::new(None);
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(State::default))
}

/// Whether two descriptors of this process refer to the same open file, which
/// for a dma-buf means the same buffer even when its inode number is shared.
fn same_file(a: i32, b: i32) -> bool {
    // SAFETY: `kcmp` only compares; KCMP_FILE is 0; both descriptors are ours.
    unsafe { libc::syscall(libc::SYS_kcmp, libc::getpid(), libc::getpid(), 0, a, b) == 0 }
}

fn duplicate(fds: &[i32]) -> Option<Vec<OwnedFd>> {
    let mut owned = Vec::with_capacity(fds.len());
    for &fd in fds {
        // SAFETY: plain descriptor duplication.
        let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if copy < 0 {
            for fd in owned {
                drop(fd);
            }
            return None;
        }
        // SAFETY: `fcntl` returned a fresh descriptor.
        owned.push(unsafe { OwnedFd::from_raw_fd(copy) });
    }
    Some(owned)
}

unsafe fn build_handle(descriptors: &[OwnedFd], ints: &[i32]) -> (*mut c_void, usize) {
    let mut words = Vec::with_capacity(3 + descriptors.len() + ints.len());
    words.push(NATIVE_HANDLE_VERSION);
    words.push(descriptors.len() as i32);
    words.push(ints.len() as i32);
    words.extend(descriptors.iter().map(|fd| fd.as_raw_fd()));
    words.extend_from_slice(ints);
    let len = words.len();
    (Box::into_raw(words.into_boxed_slice()) as *mut c_void, len)
}

/// Build one more guest handle for a live allocation.
unsafe fn copy_of(
    state: &mut State,
    cookie: u64,
    descriptors: &[OwnedFd],
    ints: &[i32],
) -> Option<*mut c_void> {
    let owned = duplicate(
        &descriptors
            .iter()
            .map(|fd| fd.as_raw_fd())
            .collect::<Vec<_>>(),
    )?;
    Some(insert_copy(state, cookie, owned, ints))
}

fn insert_copy(state: &mut State, cookie: u64, owned: Vec<OwnedFd>, ints: &[i32]) -> *mut c_void {
    let (handle, words) = unsafe { build_handle(&owned, ints) };
    state.copies.insert(
        handle as usize,
        Copy {
            cookie,
            descriptors: owned,
            words,
        },
    );
    state.allocations.get_mut(&cookie).unwrap().copies += 1;
    handle
}

/// The descriptors and opaque words of a guest handle, borrowed.
unsafe fn words_of(handle: *const c_void) -> Option<(Vec<i32>, Vec<i32>)> {
    let (num_fds, num_ints) = header(handle)?;
    let data = handle.cast::<i32>().add(3);
    let fds = (0..num_fds as usize)
        .map(|index| *data.add(index))
        .collect::<Vec<_>>();
    let ints = (0..num_ints as usize)
        .map(|index| *data.add(num_fds as usize + index))
        .collect();
    Some((fds, ints))
}

fn trace(message: std::fmt::Arguments<'_>) {
    if std::env::var_os("PENGUDROID_TRACE_AHB").is_some() {
        eprintln!("[ahb] gralloc {message}");
    }
}

/// Allocate a YV12 buffer through the host gralloc. `None` leaves the memfd
/// allocator in charge.
pub fn allocate(width: u32, height: u32, format: i32, usage: u64) -> Option<(*mut c_void, u32)> {
    if !enabled() || !(1..=8192).contains(&width) || !(1..=8192).contains(&height) {
        return None;
    }
    let api = api()?;
    // The host gralloc takes the classic 32-bit producer usage.
    let window = WINDOW_LOCK.with(|active| active.get())
        && std::env::var_os("PENGUDROID_QT_HOST").is_some();
    if !window && std::env::var("PENGUDROID_VIDEO_ZERO_COPY").as_deref() == Ok("window") {
        return None;
    }
    // Android YV12 CPU writers require 16-byte chroma pitch. Request a
    // 32-aligned backing width and retain the logical width for the crop.
    if window && height % 2 != 0 {
        return None;
    }
    let storage_width = if window { width.next_multiple_of(32) } else { width };
    let usage32 = if window { 0x133 } else { usage as u32 };
    let mut info = GrallocInfo::default();
    // SAFETY: `info` is writable for the call; the export duplicates nothing.
    let mut rc = unsafe { (api.allocate)(storage_width, height, format, usage32, &mut info) };
    if rc != 0 {
        trace(format_args!(
            "allocate {width}x{height} usage={usage32:#x} rc={rc}"
        ));
        if usage32 == 0x133 {
            return None;
        }
        // SW_WRITE_OFTEN | SW_READ_OFTEN | HW_TEXTURE: what a decoder output
        // buffer needs; verified to give a linear, CPU-writable YV12.
        info = GrallocInfo::default();
        rc = unsafe { (api.allocate)(width, height, format, 0x133, &mut info) };
        if rc != 0 {
            return None;
        }
    }
    register_allocation(api, info, width, storage_width, window)
}

/// HWUI uploads immutable RGBA bitmaps on a separate thread. Unlike decoder
/// output they need neither a video opt-in nor YV12 crop/pitch adjustments.
pub(crate) fn allocate_bitmap(width: u32, height: u32) -> Option<(*mut c_void, u32)> {
    let api = api()?;
    let mut info = GrallocInfo::default();
    // Only the Hybris host accepts the RGBA_8888 / GPU_SAMPLED_IMAGE pair.
    if unsafe { (api.allocate)(width, height, 1, 0x100, &mut info) } != 0 {
        return None;
    }
    register_allocation(api, info, width, width, false)
}

fn register_allocation(
    api: &Api,
    info: GrallocInfo,
    width: u32,
    storage_width: u32,
    window: bool,
) -> Option<(*mut c_void, u32)> {
    let fds = &info.fds[..info.num_fds as usize];
    let ints = &info.ints[..info.num_ints as usize];
    let cookie = info.cookie;
    if info.stride < storage_width || (window && (info.stride % 32 != 0 || info.stride > 16384)) {
        unsafe { (api.release)(cookie) };
        return None;
    }
    let Some(identity) = duplicate(fds) else {
        unsafe { (api.release)(cookie) };
        return None;
    };
    static NEXT_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let result = state(|state| {
        if state.allocations.contains_key(&cookie) {
            return None;
        }
        state.allocations.insert(
            cookie,
            Allocation {
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                storage_width,
                width,
                height: info.height,
                stride: info.stride,
                format: info.format,
                usage: info.usage,
                identity,
                copies: 0,
            },
        );
        let Some(descriptors) = duplicate(fds) else {
            state.allocations.remove(&cookie);
            return None;
        };
        let handle = insert_copy(state, cookie, descriptors, ints);
        Some((handle, info.stride))
    });
    if result.is_none() {
        // SAFETY: the allocation was just made and has no user yet.
        unsafe { (api.release)(cookie) };
        return None;
    }
    trace(format_args!(
        "allocate {width}x{} format={:#x} usage={:#x} stride={} cookie={cookie:#x} fds={} ints={}",
        info.height,
        info.format,
        info.usage,
        info.stride,
        info.num_fds,
        info.num_ints
    ));
    result
}

/// The live allocation a guest handle belongs to, by address or by identity.
pub fn find(handle: *const c_void) -> Option<GrallocView> {
    // SAFETY: callers pass the address of a guest `native_handle_t`.
    let (num_fds, _) = unsafe { header(handle) }?;
    let registered = state(|state| !state.allocations.is_empty());
    if !registered {
        return None;
    }
    let key = handle as usize;
    state(|state| {
        if let Some(copy) = state.copies.get(&key) {
            return state
                .allocations
                .get(&copy.cookie)
                .map(|allocation| GrallocView {
                    cookie: copy.cookie,
                    width: allocation.width,
                    height: allocation.height,
                    stride: allocation.stride,
                    format: allocation.format,
                    usage: allocation.usage,
                });
        }
        // SAFETY: `num_fds` descriptors follow the header just read.
        let descriptors = (0..num_fds as usize)
            .map(|index| unsafe { *handle.cast::<i32>().add(3 + index) })
            .collect::<Vec<_>>();
        state
            .allocations
            .iter()
            .find(|(_, allocation)| {
                allocation.identity.iter().any(|owned| {
                    descriptors
                        .iter()
                        .any(|fd| same_file(owned.as_raw_fd(), *fd))
                })
            })
            .map(|(cookie, allocation)| GrallocView {
                cookie: *cookie,
                width: allocation.width,
                height: allocation.height,
                stride: allocation.stride,
                format: allocation.format,
                usage: allocation.usage,
            })
    })
}

/// Borrow the registered handle's wire words while BLAST holds the item.
/// Do not reinterpret a vendor's opaque ints as memfd metadata.
pub(crate) unsafe fn export(handle: *const c_void) -> Option<(u32, u32, Vec<i32>, Vec<i32>)> {
    let (id, width) = state(|s| {
        let copy = s.copies.get(&(handle as usize))?;
        let allocation = s.allocations.get(&copy.cookie)?;
        Some((allocation.id, allocation.storage_width))
    })?;
    let (fds, ints) = words_of(handle)?;
    Some((id, width, fds, ints))
}

/// A new guest handle for the buffer `handle` refers to, as `importBuffer`
/// needs. `None` when it is not one of ours.
pub fn import(handle: *const c_void) -> Option<*mut c_void> {
    // The caller already checked ownership or video support. Bitmap imports
    // must also work when video zero-copy is disabled.
    let (_, ints) = (unsafe { words_of(handle) })?;
    let view = find(handle)?;
    state(|state| {
        let descriptors: Vec<OwnedFd> = state
            .allocations
            .get(&view.cookie)?
            .identity
            .iter()
            .map(|fd| fd.try_clone().ok())
            .collect::<Option<_>>()?;
        // SAFETY: the descriptors are duplicated before the handle is built.
        unsafe { copy_of(state, view.cookie, &descriptors, &ints) }
    })
}

/// Map a buffer for the CPU, with the YV12 planes the decoder writes.
pub struct Mapped {
    pub y: *mut u8,
    pub cb: *mut u8,
    pub cr: *mut u8,
    pub ystride: usize,
    pub cstride: usize,
    pub chroma_step: usize,
    /// Luma bytes per row and rows, for callers that only need one plane.
    pub width: usize,
    pub height: usize,
    pub stride: usize,
}

pub fn lock(handle: *const c_void, usage: u32) -> Option<Mapped> {
    let view = find(handle)?;
    let api = api()?;
    let mut address = std::ptr::null_mut();
    // SAFETY: the export maps a live allocation and writes one pointer.
    if unsafe { (api.lock)(view.cookie, usage, &mut address) } != 0 || address.is_null() {
        trace(format_args!(
            "lock cookie={:#x} usage={usage:#x} failed",
            view.cookie
        ));
        return None;
    }
    let stride = view.stride.max(view.width).max(1) as usize;
    let height = view.height.max(1) as usize;
    let cstride = (stride / 2).max(1);
    let chroma_rows = height / 2;
    let y = address as *mut u8;
    // YV12: luma, then Cr, then Cb.
    Some(Mapped {
        y,
        cr: y.wrapping_add(stride * height),
        cb: y.wrapping_add(stride * height + cstride * chroma_rows),
        ystride: stride,
        cstride,
        chroma_step: 1,
        width: view.width as usize,
        height,
        stride,
    })
}

/// End a CPU mapping; the host gralloc performs the cache flush.
pub fn unlock(handle: *const c_void) -> Option<i32> {
    let view = find(handle)?;
    let api = api()?;
    // SAFETY: the export acts on a live allocation only.
    Some(unsafe { (api.unlock)(view.cookie) })
}

/// Release one guest handle. The host allocation is freed with its last copy.
///
/// SAFETY: `handle` came from `allocate` or `import` and is not used again.
pub unsafe fn free(handle: *const c_void) -> bool {
    let key = handle as usize;
    let released = state(|state| {
        let copy = state.copies.remove(&key)?;
        drop(copy.descriptors);
        let allocation = state.allocations.get_mut(&copy.cookie)?;
        allocation.copies -= 1;
        let last = allocation.copies == 0;
        if last {
            state.allocations.remove(&copy.cookie);
        }
        Some((copy.words, last, copy.cookie))
    });
    let Some((words, last, cookie)) = released else {
        return false;
    };
    drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
        handle.cast::<i32>().cast_mut(),
        words,
    )));
    if last {
        if let Some(api) = api() {
            // SAFETY: no copy is left, so nobody can lock or import it.
            (api.release)(cookie);
        }
        trace(format_args!("released cookie={cookie:#x}"));
    }
    true
}

/// Whether `handle` is one of this module's guest handles.
pub fn owns(handle: *const c_void) -> bool {
    // SAFETY: callers pass the address of a guest `native_handle_t`.
    unsafe { header(handle) }.is_some()
        && state(|state| state.copies.contains_key(&(handle as usize)))
}

/// `eglCreateImageKHR(EGL_NATIVE_BUFFER_ANDROID)`: tell the graphics shim
/// which host allocation an `ANativeWindowBuffer` shows, if any.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_native_buffer_gralloc(
    buffer: *const NativeWindowBuffer,
    out: *mut GrallocView,
) -> i32 {
    if buffer.is_null() || out.is_null() {
        return -1;
    }
    let handle = crate::ahardwarebuffer::client_buffer_handle(buffer.cast());
    match find(handle.cast()) {
        Some(view) => {
            out.write(view);
            0
        }
        None => -1,
    }
}

// Shared byte for byte with the graphics shim's `YuvBufferInfo`: any padding
// difference would read one field as another.
const _: () = assert!(std::mem::size_of::<GrallocInfo>() == 584);
const _: () = assert!(std::mem::offset_of!(GrallocInfo, num_fds) == 28);
const _: () = assert!(std::mem::offset_of!(GrallocInfo, fds) == 36);
const _: () = assert!(std::mem::offset_of!(GrallocInfo, ints) == 68);

#[cfg(test)]
mod tests {
    use super::*;

    /// A registered allocation whose descriptors are plain memfds: `kcmp`
    /// tells them apart exactly like dma-bufs, and the same inode sharing
    /// pitfalls apply.
    fn register(width: u32, height: u32) -> (u64, Vec<OwnedFd>, Vec<i32>) {
        let mut identity = Vec::new();
        for _ in 0..2 {
            // SAFETY: memfd creation and ownership transfer of a fresh descriptor.
            unsafe {
                let fd = libc::memfd_create(c"gralloc-buffer-test".as_ptr(), libc::MFD_CLOEXEC);
                assert!(fd >= 0);
                identity.push(OwnedFd::from_raw_fd(fd));
            }
        }
        static NEXT_COOKIE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x1000);
        let cookie = u64::from(NEXT_COOKIE.fetch_add(1, Ordering::Relaxed));
        let ints = vec![0x32315659, width as i32, height as i32, 0, 7, 39, 1];
        state(|state| {
            state.allocations.insert(
                cookie,
                Allocation {
                    id: 1,
                    storage_width: width,
                    width,
                    height,
                    stride: width,
                    format: 0x32315659,
                    usage: 0x133,
                    identity: identity.iter().map(|fd| fd.try_clone().unwrap()).collect(),
                    copies: 0,
                },
            );
        });
        (cookie, identity, ints)
    }

    #[test]
    fn bitmap_clone_preserves_host_identity_without_video_opt_in() {
        let (cookie, identity, mut ints) = register(575, 431);
        // The Dialog-S Mali handle has 76 vendor words, more than the old 48.
        ints.resize(76, 0x1234);
        ints[0] = 1;
        let handle = state(|state| {
            let allocation = state.allocations.get_mut(&cookie).unwrap();
            allocation.format = 1;
            allocation.usage = 0x100;
            allocation.stride = 576;
            unsafe { copy_of(state, cookie, &identity, &ints) }.unwrap()
        });
        let cloned = import(handle).unwrap();
        unsafe {
            assert!(free(handle));
            assert_eq!(words_of(cloned).unwrap().1, ints);
            let native = NativeWindowBuffer {
                handle: cloned.cast(),
                ..Default::default()
            };
            let mut view = GrallocView::default();
            assert_eq!(__pengudroid_native_buffer_gralloc(&native, &mut view), 0);
            assert_eq!((view.cookie, view.width, view.height), (cookie, 575, 431));
            assert_eq!((view.stride, view.format, view.usage), (576, 1, 0x100));
            assert!(free(cloned));
        }
        assert!(!state(|s| s.allocations.contains_key(&cookie)));
    }

    #[test]
    fn copies_resolve_to_their_allocation_and_release_in_order() {
        let (cookie, identity, ints) = register(1920, 810);
        let handle =
            state(|state| unsafe { copy_of(state, cookie, &identity, &ints) }).expect("copy");
        let second = state(|state| unsafe { copy_of(state, cookie, &identity, &ints) }).unwrap();
        assert!(find(handle).is_some_and(|view| view.cookie == cookie && view.stride == 1920));
        assert!(find(second).is_some_and(|view| view.cookie == cookie));
        let (id, width, fds, opaque) = unsafe { export(handle).unwrap() };
        assert_eq!((width, fds.len(), &opaque), (1920, identity.len(), &ints));
        assert_eq!(unsafe { export(second).unwrap() }.0, id);
        // A handle this module never made, with a duplicated descriptor of
        // the same buffer, is recognised by its open file description.
        let (foreign, foreign_fds) = unsafe {
            let (fds, copied) = words_of(handle).unwrap();
            let owned = duplicate(&fds).unwrap();
            (build_handle(&owned, &copied), owned)
        };
        assert!(find(foreign.0).is_some_and(|view| view.cookie == cookie));
        assert!(unsafe { export(foreign.0) }.is_none());
        // SAFETY: test handles.
        unsafe {
            assert!(free(second));
            assert!(state(|state| state.allocations.contains_key(&cookie)));
            assert!(free(handle));
            assert!(!state(|state| state.allocations.contains_key(&cookie)));
            assert!(!state(|state| state
                .copies
                .contains_key(&(foreign.0 as usize))));
            drop(foreign_fds);
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                foreign.0.cast::<i32>(),
                foreign.1,
            )));
        }
    }

    #[test]
    fn different_buffers_stay_apart() {
        let (first, identity, ints) = register(64, 64);
        let (second, _, _) = register(64, 64);
        assert_ne!(first, second);
        let handle = state(|state| unsafe { copy_of(state, first, &identity, &ints) }).unwrap();
        assert!(find(handle).is_some_and(|view| view.cookie == first));
        assert!(same_file(identity[0].as_raw_fd(), identity[0].as_raw_fd()));
        assert!(!same_file(identity[0].as_raw_fd(), identity[1].as_raw_fd()));
        // SAFETY: test handle.
        unsafe {
            assert!(free(handle));
        }
    }
}
