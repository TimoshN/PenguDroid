//! Host gralloc allocations for zero-copy YV12 video and HWUI RGBA bitmaps.
//! The upload and render contexts import the same backing storage through
//! `EGL_NATIVE_BUFFER_ANDROID`, even with no current GL context on the caller.
//!
//! The guest allocator (`libpengudroid_shim`) calls the exports below instead
//! of backing a decoder output buffer with a memfd. The software decoder then
//! writes through `hybris_gralloc_lock`, and the consumer's EGLImage is the
//! vendor driver's own import of the same buffer, sampled by the GPU with its
//! YUV→RGB conversion. No pixel is converted on the CPU.
//!
//! One process, two representations of every buffer: the host `native_handle_t`
//! owned by libgralloc (`cookie`, the handle's address) and the guest's copies
//! with duplicated descriptors. The vendor import accepts the allocating
//! process's original handle only; a copy makes the image unusable (verified
//! on the PowerVR GE8320: the image is created, sampling it fails). So images
//! are always created from `cookie`, and the guest resolves every copy to it
//! (see `gralloc_buffer.rs` in the shim).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use super::gralloc::{gralloc_api, host_client_buffer, GrallocApi, ProbeNativeWindowBuffer};
use super::{env_truthy, host, EGLDisplay};

/// What the guest needs to build its own `native_handle_t` for one buffer.
/// The layout is shared with `crates/pengudroid-shim/src/gralloc_buffer.rs`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct YuvBufferInfo {
    pub cookie: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: i32,
    pub usage: u32,
    pub num_fds: i32,
    pub num_ints: i32,
    pub fds: [i32; 8],
    pub ints: [i32; MAX_INTS],
}

const MAX_FDS: usize = 8;
// Private v2 ABI: never write this larger struct into a v1 caller's buffer.
// Some Mali gralloc implementations carry 76 opaque words per handle.
const MAX_INTS: usize = 128;
const VIDEO_MAX_INTS: usize = 48; // Qt HostLink transport limit

// Shared byte for byte with the shim's `GrallocInfo` (see the same asserts there).
const _: () = assert!(std::mem::size_of::<YuvBufferInfo>() == 584);
const _: () = assert!(std::mem::offset_of!(YuvBufferInfo, num_fds) == 28);
const _: () = assert!(std::mem::offset_of!(YuvBufferInfo, fds) == 36);
const _: () = assert!(std::mem::offset_of!(YuvBufferInfo, ints) == 68);

impl Default for YuvBufferInfo {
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
            fds: [0; MAX_FDS],
            ints: [0; MAX_INTS],
        }
    }
}

struct Allocation {
    /// The host `native_handle_t`, as an address so the table can be shared between threads.
    handle: usize,
    width: u32,
    height: u32,
    stride: u32,
    format: i32,
    usage: u32,
    /// The guest released it; the host buffer stays until the driver is done with its images.
    released: bool,
    /// Client-buffer records still alive, retired ones included.
    clients: usize,
}

impl Allocation {
    fn client_buffer(&self) -> ProbeNativeWindowBuffer {
        host_client_buffer(
            self.handle as *mut c_void,
            self.width,
            self.height,
            self.stride,
            self.format,
            u64::from(self.usage),
        )
    }
}

static STATE: Mutex<Option<HashMap<usize, Allocation>>> = Mutex::new(None);

fn allocations<F, T>(f: F) -> T
where
    F: FnOnce(&mut HashMap<usize, Allocation>) -> T,
{
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

fn api() -> Result<&'static GrallocApi, String> {
    static API: std::sync::OnceLock<Result<GrallocApi, String>> = std::sync::OnceLock::new();
    match API.get_or_init(|| {
        let host = host()?;
        // SAFETY: `host()` has loaded the driver; `gralloc_api` only resolves symbols.
        unsafe { gralloc_api(&host) }
    }) {
        Ok(api) => Ok(api),
        Err(error) => Err(error.clone()),
    }
}

pub(super) fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        (env_truthy("PENGUDROID_VIDEO_ZERO_COPY")
            || std::env::var("PENGUDROID_VIDEO_ZERO_COPY").as_deref() == Ok("window"))
            && api().is_ok()
    })
}

/// Whether the graphics shim can serve gralloc-backed buffers right now.
#[no_mangle]
pub extern "C" fn __pengudroid_gralloc_ready() -> i32 {
    i32::from(enabled())
}

fn trace(message: std::fmt::Arguments<'_>) {
    if env_truthy("PENGUDROID_TRACE_VIDEO") {
        eprintln!("[gleshim] gralloc YUV {message}");
    }
}

/// Allocate `width`×`height` of `format` through the host gralloc. The
/// descriptors in `info` belong to this process and must be duplicated by the
/// caller; `cookie` stays valid until `__pengudroid_gralloc_release`.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_gralloc_allocate_v2(
    width: u32,
    height: u32,
    format: i32,
    usage: u32,
    info: *mut YuvBufferInfo,
) -> i32 {
    if info.is_null() || width == 0 || height == 0 || width > 8192 || height > 8192 {
        return -22;
    }
    info.write(YuvBufferInfo::default());
    if format == 1 {
        let Some(Ok(host)) = super::HOST.get() else { return -19 };
        if usage != 0x100
            || !super::hybris_host()
            || std::env::var_os("PENGUDROID_FORCE_DMABUF").is_some()
            || host.create_image_khr.is_none()
            || host.destroy_image_khr.is_none()
            || host.gl_egl_image_target_texture_2d.is_none()
        {
            return -19;
        }
    }
    let Ok(api) = api() else {
        return -19;
    };
    let mut handle = std::ptr::null_mut();
    let mut stride = 0u32;
    (api.initialize)(0);
    let rc = (api.allocate)(width, height, format, usage, &mut handle, &mut stride);
    if rc != 0 || handle.is_null() {
        trace(format_args!(
            "allocate {width}x{height} format={format:#x} usage={usage:#x} failed rc={rc}"
        ));
        return if rc < 0 { rc } else { -12 };
    }
    let header = handle as *const i32;
    let num_fds = *header.add(1);
    let num_ints = *header.add(2);
    let limit = if format == 1 { MAX_INTS } else { VIDEO_MAX_INTS };
    if !(1..=MAX_FDS as i32).contains(&num_fds) || !(0..=limit as i32).contains(&num_ints) {
        trace(format_args!("unsupported handle format={format} fds={num_fds} ints={num_ints}"));
        (api.release)(handle, 1);
        return -5;
    }
    let cookie = handle as usize;
    // A handle address can only recur after its previous record was released;
    // a stale record at the same address would otherwise alias.
    let stored = allocations(|map| {
        if map.contains_key(&cookie) {
            false
        } else {
            map.insert(
                cookie,
                Allocation {
                    handle: handle as usize,
                    width,
                    height,
                    stride,
                    format,
                    usage,
                    released: false,
                    clients: 0,
                },
            );
            true
        }
    });
    if !stored {
        (api.release)(handle, 1);
        return -16;
    }
    (*info).cookie = cookie as u64;
    (*info).width = width;
    (*info).height = height;
    (*info).stride = stride;
    (*info).format = format;
    (*info).usage = usage;
    (*info).num_fds = num_fds;
    (*info).num_ints = num_ints;
    for index in 0..num_fds as usize {
        (*info).fds[index] = *header.add(3 + index);
    }
    for index in 0..num_ints as usize {
        (*info).ints[index] = *header.add(3 + num_fds as usize + index);
    }
    trace(format_args!(
        "allocate {width}x{height} format={format:#x} usage={usage:#x} stride={stride} cookie={cookie:#x} fds={num_fds} ints={num_ints}"
    ));
    0
}

/// Map the buffer for the CPU through the host gralloc: the mapping and the
/// cache maintenance belong to the vendor module, as on Android.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_gralloc_lock(
    cookie: u64,
    usage: u32,
    vaddr: *mut *mut u8,
) -> i32 {
    if vaddr.is_null() {
        return -22;
    }
    let start = super::video_profile::start();
    vaddr.write(std::ptr::null_mut());
    let Some((handle, width, height)) = allocations(|map| {
        map.get(&(cookie as usize))
            .filter(|a| !a.released)
            .map(|a| (a.handle as *mut c_void, a.width, a.height))
    }) else {
        return -22;
    };
    let Ok(api) = api() else {
        return -19;
    };
    let mut address = std::ptr::null_mut();
    let rc = (api.lock)(
        handle,
        usage as i32,
        0,
        0,
        width as i32,
        height as i32,
        &mut address,
    );
    if rc != 0 {
        trace(format_args!(
            "lock cookie={cookie:#x} usage={usage:#x} rc={rc}"
        ));
        return if rc < 0 { rc } else { -5 };
    }
    if address.is_null() {
        return -12;
    }
    vaddr.write(address as *mut u8);
    super::video_profile::record("yuv-lock", (width, height), start, None);
    0
}

/// End a CPU mapping; the vendor module flushes what the decoder wrote.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_gralloc_unlock(cookie: u64) -> i32 {
    let start = super::video_profile::start();
    let Some((handle, width, height)) = allocations(|map| {
        map.get(&(cookie as usize))
            .map(|a| (a.handle as *mut c_void, a.width, a.height))
    }) else {
        return -22;
    };
    let Ok(api) = api() else {
        return -19;
    };
    let rc = (api.unlock)(handle);
    if rc != 0 {
        trace(format_args!("unlock cookie={cookie:#x} rc={rc}"));
        if rc < 0 {
            return rc;
        }
        return -5;
    }
    super::video_profile::record("yuv-unlock", (width, height), start, None);
    0
}

/// Free the host allocation once the guest has released every copy of it and
/// the driver no longer holds an image or client-buffer record over it.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_gralloc_release(cookie: u64) -> i32 {
    allocations(|map| {
        if let Some(allocation) = map.get_mut(&(cookie as usize)) {
            allocation.released = true;
        }
    });
    trace(format_args!("release requested cookie={cookie:#x}"));
    finish_releases()
}

/// Perform the releases that are no longer held up by images.
fn finish_releases() -> i32 {
    let done = allocations(|map| {
        let ready: Vec<usize> = map
            .iter()
            .filter(|(_, a)| a.released && a.clients == 0)
            .map(|(cookie, _)| *cookie)
            .collect();
        ready
            .into_iter()
            .filter_map(|cookie| map.remove(&cookie).map(|a| (cookie, a)))
            .collect::<Vec<_>>()
    });
    let Some(api) = api().ok() else {
        return -19;
    };
    for (cookie, allocation) in done {
        // SAFETY: nothing references the handle any more.
        let rc = unsafe { (api.release)(allocation.handle as *mut c_void, 1) };
        trace(format_args!("released cookie={cookie:#x} rc={rc}"));
    }
    0
}

/// The client-buffer record of one image. Dropping it is what may finally let
/// a released allocation go.
#[repr(C)]
pub(super) struct ClientRecord {
    // Must be first: android_native_base_t ref callbacks receive this address.
    buffer: ProbeNativeWindowBuffer,
    cookie: u64,
}

// Immutable after publication, with the original handle pinned by clients.
unsafe impl Sync for ClientRecord {}

// On Mali, the texture can retain the native buffer well past eglDestroyImage.
// Pair the vendor's incRef/decRef with the Arc retained by the EGLImage.
unsafe extern "C" fn acquire_client(ptr: *const c_void) {
    Arc::increment_strong_count(ptr.cast::<ClientRecord>());
}

unsafe extern "C" fn release_client(ptr: *const c_void) {
    Arc::decrement_strong_count(ptr.cast::<ClientRecord>());
}

impl Drop for ClientRecord {
    fn drop(&mut self) {
        allocations(|map| {
            if let Some(allocation) = map.get_mut(&(self.cookie as usize)) {
                allocation.clients = allocation.clients.saturating_sub(1);
            }
        });
        let _ = finish_releases();
    }
}

/// An imported image plus the client-buffer record the vendor driver keeps
/// reading. Both outlive the image and any deferred driver work.
pub(super) struct GrallocImage {
    /// The host EGLImage handle, as an integer so the tables can be shared between threads.
    pub(super) image: usize,
    pub(super) client: Arc<ClientRecord>,
}

/// Import a live gralloc buffer as an EGLImage on the guest's display.
///
/// SAFETY: `dpy` is the guest's initialized host display; the allocation stays
/// mapped until its last client record is dropped, whatever the guest does.
pub(super) unsafe fn create_image(dpy: EGLDisplay, cookie: u64) -> Option<GrallocImage> {
    let create = host().ok()?.create_image_khr?;
    let buffer = allocations(|map| {
        let allocation = map.get_mut(&(cookie as usize))?;
        if allocation.released {
            return None;
        }
        allocation.clients += 1;
        let mut buffer = allocation.client_buffer();
        if allocation.format == 1 {
            buffer.set_refs(acquire_client, release_client);
        }
        Some(buffer)
    })?;
    let client = Arc::new(ClientRecord { buffer, cookie });
    let image = create(
        dpy,
        std::ptr::null_mut(),
        0x3140, // EGL_NATIVE_BUFFER_ANDROID
        Arc::as_ptr(&client).cast_mut().cast(),
        std::ptr::null(),
    );
    if image.is_null() {
        trace(format_args!("image failed for cookie={cookie:#x}"));
        return None;
    }
    trace(format_args!("image {image:p} for cookie={cookie:#x}"));
    Some(GrallocImage {
        image: image as usize,
        client,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_client_record_outlives_image_until_vendor_release() {
        let mut buffer = host_client_buffer(std::ptr::null_mut(), 575, 431, 576, 1, 0x100);
        buffer.set_refs(acquire_client, release_client);
        let client = Arc::new(ClientRecord { buffer, cookie: 0 });
        let weak = Arc::downgrade(&client);
        let ptr = std::ptr::addr_of!(client.buffer).cast();
        assert_eq!(ptr, Arc::as_ptr(&client).cast());
        unsafe { acquire_client(ptr) };
        drop(client);
        assert!(weak.upgrade().is_some());
        unsafe { release_client(ptr) };
        assert!(weak.upgrade().is_none());
    }
}
