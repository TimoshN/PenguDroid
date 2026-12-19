//! `android.graphics.BLASTBufferQueue`, hosted on a `BufferQueue` we own.
//!
//! `SurfaceView` is the only way an app can put video on screen, and since
//! Android 12 it gets its surface from a `BLASTBufferQueue`: the queue is the
//! producer side of the video layer and SurfaceFlinger is the consumer. There is
//! no SurfaceFlinger here, so the class is hosted at the **JNI boundary**, the
//! same way [`crate::audiotrack`] hosts `AudioTrack`.
//!
//! `libandroid_runtime` publishes the natives with
//! `AndroidRuntime::registerNativeMethods(env, "android/graphics/BLASTBufferQueue", …)`;
//! that call is interposed and the table is patched entry by entry, so
//! `BLASTBufferQueue.java` is untouched.
//!
//! # What replaces the native object
//!
//! * `android::BufferQueue::createBufferQueue` (exported by `libgui`) makes a
//!   real producer/consumer pair — the same call the real class makes;
//! * a `BufferItemConsumer` wraps the consumer end, which is what lets us
//!   *pull* frames instead of dropping them;
//! * `android::Surface` wraps the producer, and the Java `Surface(long)`
//!   constructor wraps *that*, so the app gets a genuine `Surface` whose
//!   `queueBuffer` lands in a queue we hold the consumer end of;
//! * `update()` only records the geometry: `Surface::setBuffersFormat` and
//!   `Surface::setBuffersUserDimensions` are what `dequeueBuffer` passes down to
//!   the consumer, so no SurfaceControl transaction is needed.
//!
//! # Where the frames go
//!
//! A consumer thread acquires each queued CPU buffer and sends its memfd to the
//! daemon for a `wl_shm` snapshot on a **`wl_subsurface` of the app's window**. That is the
//! Wayland equivalent of the extra layer SurfaceFlinger would composite: the
//! video is a child surface positioned inside the parent, so the compositor
//! composites it without a GPU context in the daemon. CPU buffers are copied
//! before acknowledgement because the decoder may immediately reuse them.
//!
//! `android.view.Surface.nativeGetFromBlastBufferQueue` is hosted too: the
//! framework implementation casts the queue pointer back to a real
//! `BLASTBufferQueue*` and calls `getIGraphicBufferProducer()` on it, which
//! dereferences our struct as if it were one (measured: SIGSEGV in
//! `RefBase::incStrong`).

use std::ffi::CStr;
use std::os::raw::{c_char, c_void};
use std::sync::Mutex;

use pengudroid_proto::{BufferCrop, SurfaceViewLayout};

use crate::ahardwarebuffer::{GetNativeBuffer, GRAPHIC_BUFFER_GET_NATIVE_BUFFER};
use crate::audiotrack::{jni_find_class, jni_slot, NativeMethod};

// ---------------------------------------------------------------------------
// JNI plumbing
// ---------------------------------------------------------------------------

const SLOT_NEW_GLOBAL_REF: usize = 21;
const SLOT_DELETE_GLOBAL_REF: usize = 22;
const SLOT_NEW_OBJECT_A: usize = 30;
const SLOT_GET_METHOD_ID: usize = 33;
const SLOT_CALL_VOID_METHOD_A: usize = 63;
const SLOT_CALL_INT_METHOD_A: usize = 51;
const SLOT_GET_FIELD_ID: usize = 94;
const SLOT_GET_OBJECT_FIELD: usize = 95;
const SLOT_GET_BOOLEAN_FIELD: usize = 96;
const SLOT_GET_INT_FIELD: usize = 100;
const SLOT_GET_LONG_FIELD: usize = 101;
const SLOT_GET_STATIC_METHOD_ID: usize = 113;
const SLOT_CALL_STATIC_OBJECT_METHOD_A: usize = 116;
const SLOT_CALL_STATIC_INT_METHOD_A: usize = 131;
const SLOT_EXCEPTION_CLEAR: usize = 17;

/// `jvalue`: a union of every JNI argument type, 8 bytes wide.
#[repr(C)]
#[derive(Clone, Copy)]
union JValue {
    j: i64,
    i: i32,
    l: *mut c_void,
}

unsafe fn jni_new_global_ref(env: *mut c_void, obj: *mut c_void) -> *mut c_void {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
        std::mem::transmute(jni_slot(env, SLOT_NEW_GLOBAL_REF));
    f(env, obj)
}

unsafe fn jni_delete_global_ref(env: *mut c_void, obj: *mut c_void) {
    if env.is_null() || obj.is_null() {
        return;
    }
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) =
        std::mem::transmute(jni_slot(env, SLOT_DELETE_GLOBAL_REF));
    f(env, obj)
}

unsafe fn release_java_surface(env: *mut c_void, surface: *mut c_void) {
    if env.is_null() || surface.is_null() {
        return;
    }
    let class = jni_find_class(env, c"android/view/Surface");
    if class.is_null() {
        return;
    }
    let release = jni_get_method_id(env, class, c"release", c"()V");
    if release.is_null() {
        return;
    }
    let call: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *const JValue) =
        std::mem::transmute(jni_slot(env, SLOT_CALL_VOID_METHOD_A));
    call(env, surface, release, std::ptr::null());
}

unsafe fn jni_get_method_id(
    env: *mut c_void,
    class: *mut c_void,
    name: &CStr,
    signature: &CStr,
) -> *mut c_void {
    let f: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *const c_char,
        *const c_char,
    ) -> *mut c_void = std::mem::transmute(jni_slot(env, SLOT_GET_METHOD_ID));
    f(env, class, name.as_ptr(), signature.as_ptr())
}

unsafe fn jni_new_object(
    env: *mut c_void,
    class: *mut c_void,
    method: *mut c_void,
    args: &[JValue],
) -> *mut c_void {
    let f: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const JValue,
    ) -> *mut c_void = std::mem::transmute(jni_slot(env, SLOT_NEW_OBJECT_A));
    f(env, class, method, args.as_ptr())
}

unsafe fn jni_field_id(
    env: *mut c_void,
    class: *mut c_void,
    name: &CStr,
    signature: &CStr,
) -> *mut c_void {
    let f: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *const c_char,
        *const c_char,
    ) -> *mut c_void = std::mem::transmute(jni_slot(env, SLOT_GET_FIELD_ID));
    f(env, class, name.as_ptr(), signature.as_ptr())
}

unsafe fn jni_object_field(env: *mut c_void, obj: *mut c_void, field: *mut c_void) -> *mut c_void {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void =
        std::mem::transmute(jni_slot(env, SLOT_GET_OBJECT_FIELD));
    f(env, obj, field)
}

unsafe fn jni_long_field(env: *mut c_void, obj: *mut c_void, field: *mut c_void) -> i64 {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i64 =
        std::mem::transmute(jni_slot(env, SLOT_GET_LONG_FIELD));
    f(env, obj, field)
}

unsafe fn jni_int_field(env: *mut c_void, obj: *mut c_void, field: *mut c_void) -> i32 {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32 =
        std::mem::transmute(jni_slot(env, SLOT_GET_INT_FIELD));
    f(env, obj, field)
}

unsafe fn jni_bool_field(env: *mut c_void, obj: *mut c_void, field: *mut c_void) -> bool {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> u8 =
        std::mem::transmute(jni_slot(env, SLOT_GET_BOOLEAN_FIELD));
    f(env, obj, field) != 0
}

unsafe fn jni_call_int(env: *mut c_void, obj: *mut c_void, method: *mut c_void) -> i32 {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *const JValue) -> i32 =
        std::mem::transmute(jni_slot(env, SLOT_CALL_INT_METHOD_A));
    f(env, obj, method, std::ptr::null())
}

unsafe fn jni_static_object(
    env: *mut c_void,
    class: *mut c_void,
    name: &CStr,
    signature: &CStr,
) -> *mut c_void {
    let get: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *const c_char,
        *const c_char,
    ) -> *mut c_void = std::mem::transmute(jni_slot(env, SLOT_GET_STATIC_METHOD_ID));
    let method = get(env, class, name.as_ptr(), signature.as_ptr());
    if method.is_null() {
        return std::ptr::null_mut();
    }
    let f: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const JValue,
    ) -> *mut c_void = std::mem::transmute(jni_slot(env, SLOT_CALL_STATIC_OBJECT_METHOD_A));
    f(env, class, method, std::ptr::null())
}

unsafe fn jni_static_int(
    env: *mut c_void,
    class: *mut c_void,
    name: &CStr,
    signature: &CStr,
    obj: *mut c_void,
) -> i32 {
    let get: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *const c_char,
        *const c_char,
    ) -> *mut c_void = std::mem::transmute(jni_slot(env, SLOT_GET_STATIC_METHOD_ID));
    let method = get(env, class, name.as_ptr(), signature.as_ptr());
    if method.is_null() {
        return 0;
    }
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *const JValue) -> i32 =
        std::mem::transmute(jni_slot(env, SLOT_CALL_STATIC_INT_METHOD_A));
    f(env, class, method, &JValue { l: obj })
}

unsafe fn jni_clear_exception(env: *mut c_void) {
    let f: unsafe extern "C" fn(*mut c_void) =
        std::mem::transmute(jni_slot(env, SLOT_EXCEPTION_CLEAR));
    f(env);
}

// ---------------------------------------------------------------------------
// libgui / libui entry points
// ---------------------------------------------------------------------------

/// `android::BufferQueue::createBufferQueue(sp<IGraphicBufferProducer>*,
/// sp<IGraphicBufferConsumer>*, bool consumerIsSurfaceFlinger)`.
type CreateBufferQueue = unsafe extern "C" fn(*mut [usize; 2], *mut [usize; 2], bool);
/// `BufferItemConsumer(const sp<IGraphicBufferConsumer>&, uint64_t usage,
/// int bufferCount, bool controlledByApp)`.
type ItemConsumerCtor = unsafe extern "C" fn(*mut c_void, *const [usize; 2], u64, i32, bool);
type BufferItemCtor = unsafe extern "C" fn(*mut c_void);
type BufferItemDtor = unsafe extern "C" fn(*mut c_void);
/// `BufferItemConsumer::acquireBuffer(BufferItem*, nsecs_t, bool,
/// std::optional<std::function<void(const sp<GraphicBuffer>&)>>)`.
///
/// Android 17 added the trailing libc++ `optional<function<...>>`. A class with
/// a non-trivial copy constructor/destructor is passed by *invisible reference*
/// (the Itanium ABI), so the last argument is a pointer to the caller's
/// temporary. A zeroed 32-byte block is a valid disengaged libc++
/// `optional<function>`: `__engaged_` lives at byte 24 and stays 0, and the
/// destructor then does nothing.
type AcquireBuffer =
    unsafe extern "C" fn(*mut c_void, *mut c_void, i64, bool, *mut UnusedOptional) -> i32;
/// `BufferItemConsumer::releaseBuffer(const BufferItem&, const sp<Fence>&,
/// std::optional<std::function<void(const sp<GraphicBuffer>&)>>)`.
type ReleaseBuffer =
    unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut UnusedOptional) -> i32;

/// Borrowed LP64 prefix, not an owning Rust representation of the C++ object.
/// frameworks/native@ae266dcb706d083868578cfedce381ef44488a07
/// libs/gui/include/gui/BufferItem.h (blob 2f85c62a549388f4c1df38f56a593e42296bd3f2)
/// orders sp<GraphicBuffer>, sp<Fence>, shared_ptr<FenceTime>, then Rect.
/// system/core@545d2487e38192a2ce25040897ced877cf6b4f53's StrongPointer.h
/// has one pointer; Flattenable and Rect's LightFlattenablePod bases are empty.
/// The pinned platform libc++ __memory/shared_ptr.h has two pointer members.
/// Rect derives from ARect (four int32s), giving mCrop offset 32 on LP64.
#[repr(C)]
struct BufferItemPrefix {
    graphic_buffer: *mut c_void,
    _fence: *mut c_void,
    _fence_time: [usize; 2],
    crop: BufferCrop,
}

const _: () = {
    assert!(std::mem::size_of::<BufferCrop>() == 16);
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<BufferItemPrefix>() == 48);
    #[cfg(target_pointer_width = "32")]
    assert!(std::mem::size_of::<BufferItemPrefix>() == 32);
};

/// `item` must be a live, acquired API-37 BufferItem. Copy metadata only; the
/// caller still owns the acquired item and must release it after the snapshot.
unsafe fn buffer_item_metadata(item: *const c_void) -> (*mut c_void, BufferCrop) {
    let prefix = &*item.cast::<BufferItemPrefix>();
    (prefix.graphic_buffer, prefix.crop)
}

// Surface::unlockAndPost can queue Rect::EMPTY_RECT when no producer
// crop was set. Resolve that sentinel to visible buffer dimensions (never
// the padded stride or View bounds). Keep malformed explicit crops invalid.
fn producer_crop(crop: BufferCrop, width: u32, height: u32) -> BufferCrop {
    if crop == BufferCrop::full(0, 0) {
        BufferCrop::full(width as i32, height as i32)
    } else {
        crop
    }
}

/// One disengaged libc++ `optional<std::function<void(const sp<GraphicBuffer>&)>>`.
///
/// Measured from the API-37 `libgui.so` `BufferItemConsumer::releaseBuffer`
/// prologue: `cmpb $0x0, 0x30(%r12)` is the engaged check, so the engaged byte
/// is at offset 48 and the object is larger than 48 bytes. A previous 32-byte
/// all-zero block put that read past the end of the Rust object; adjacent stack
/// bytes were non-zero, the callee treated the optional as engaged and called a
/// garbage `std::function` vtable (SIGSEGV in `releaseBuffer+0x2e5`).
#[repr(C, align(8))]
pub struct UnusedOptional(pub [u64; 8]);

impl UnusedOptional {
    fn empty() -> Self {
        UnusedOptional([0; 8])
    }
}
type SetDefaultSize = unsafe extern "C" fn(*mut c_void, u32, u32) -> i32;
type SetDefaultFormat = unsafe extern "C" fn(*mut c_void, i32) -> i32;
type SetConsumerUsage = unsafe extern "C" fn(*mut c_void, u64) -> i32;
type SetMaxAcquired = unsafe extern "C" fn(*mut c_void, i32) -> i32;
/// `Surface(const sp<IGraphicBufferProducer>&, bool, const sp<IBinder>&)`.
type SurfaceCtor = unsafe extern "C" fn(*mut c_void, *const [usize; 2], bool, *const [usize; 2]);
type SurfaceIntSetter = unsafe extern "C" fn(*mut c_void, i32) -> i32;
type SurfaceDimsSetter = unsafe extern "C" fn(*mut c_void, u32, u32) -> i32;

#[cfg(target_pointer_width = "64")]
const ITEM_CONSUMER_CTOR_SYMBOL: &[u8] =
    b"_ZN7android18BufferItemConsumerC1ERKNS_2spINS_22IGraphicBufferConsumerEEEmib\0";
#[cfg(target_pointer_width = "32")]
const ITEM_CONSUMER_CTOR_SYMBOL: &[u8] =
    b"_ZN7android18BufferItemConsumerC1ERKNS_2spINS_22IGraphicBufferConsumerEEEyib\0";
#[cfg(target_pointer_width = "64")]
const ACQUIRE_BUFFER_SYMBOL: &[u8] = b"_ZN7android18BufferItemConsumer13acquireBufferEPNS_10BufferItemElbNSt3__18optionalINS3_8functionIFvRKNS_2spINS_13GraphicBufferEEEEEEEE\0";
#[cfg(target_pointer_width = "32")]
const ACQUIRE_BUFFER_SYMBOL: &[u8] = b"_ZN7android18BufferItemConsumer13acquireBufferEPNS_10BufferItemExbNSt3__18optionalINS3_8functionIFvRKNS_2spINS_13GraphicBufferEEEEEEEE\0";
#[cfg(target_pointer_width = "64")]
const CONSUMER_USAGE_SYMBOL: &[u8] = b"_ZN7android12ConsumerBase20setConsumerUsageBitsEm\0";
#[cfg(target_pointer_width = "32")]
const CONSUMER_USAGE_SYMBOL: &[u8] = b"_ZN7android12ConsumerBase20setConsumerUsageBitsEy\0";
/// `BLASTBufferQueue::update(const sp<SurfaceControl>&, uint32_t width,
/// uint32_t height, int32_t format)`.
type BbqUpdate = unsafe extern "C" fn(*mut c_void, *const *mut c_void, u32, u32, i32);
/// `BLASTBufferQueue::BLASTBufferQueue(const std::string& name,
/// bool updateDestinationFrame)`.
///
/// A libc++ `std::string` is 24 bytes in both the old and the new ABI layouts,
/// and an all-zero short-string is a valid empty string, so the name is passed
/// as 24 zeroed bytes.
type BbqCtor = unsafe extern "C" fn(*mut c_void, *const [u8; 24], bool);
/// `RefBase::incStrong/decStrong(const void*) const`.
type IncStrong = unsafe extern "C" fn(*mut c_void, *const c_void);
type DecStrong = unsafe extern "C" fn(*mut c_void, *const c_void);
type GetStrongCount = unsafe extern "C" fn(*mut c_void) -> i32;
/// `BufferQueueConsumer::disconnect()` drops every queued/free slot buffer.
type ConsumerDisconnect = unsafe extern "C" fn(*mut c_void) -> i32;
/// Producer-side disconnect also clears buffers when HWUI still owns Surface.
type ProducerDisconnect = unsafe extern "C" fn(*mut c_void, i32, i32) -> i32;

/// Resolve a symbol from a guest library (bypassing our own interpositions).
unsafe fn guest_sym(soname: &[u8], name: &[u8]) -> *mut c_void {
    let handle = libc::dlopen(
        soname.as_ptr() as *const c_char,
        libc::RTLD_NOW | libc::RTLD_GLOBAL,
    );
    if handle.is_null() {
        return std::ptr::null_mut();
    }
    libc::dlsym(handle, name.as_ptr() as *const c_char)
}

struct Gui {
    create_buffer_queue: CreateBufferQueue,
    item_consumer_ctor: ItemConsumerCtor,
    item_ctor: BufferItemCtor,
    item_dtor: BufferItemDtor,
    get_native_buffer: GetNativeBuffer,
    get_layer_id: Option<unsafe extern "C" fn(*const c_void) -> i32>,
    acquire: AcquireBuffer,
    release: ReleaseBuffer,
    set_default_size: SetDefaultSize,
    set_default_format: SetDefaultFormat,
    set_consumer_usage: SetConsumerUsage,
    set_max_acquired: SetMaxAcquired,
    surface_ctor: SurfaceCtor,
    set_buffers_format: SurfaceIntSetter,
    set_user_dimensions: SurfaceDimsSetter,
    inc_strong: IncStrong,
    dec_strong: DecStrong,
    get_strong_count: GetStrongCount,
    consumer_disconnect: ConsumerDisconnect,
    producer_disconnect: ProducerDisconnect,
    bbq_ctor: BbqCtor,
    bbq_update: BbqUpdate,
    /// `android::Fence::NO_FENCE` — the `sp<Fence>` `releaseBuffer` expects.
    /// Held as an address: raw pointers would make `Gui` neither `Send` nor
    /// `Sync`, and the value never changes after load.
    no_fence: usize,
}

static GUI: std::sync::OnceLock<Option<Gui>> = std::sync::OnceLock::new();

fn gui() -> Option<&'static Gui> {
    GUI.get_or_init(|| unsafe {
        let create_buffer_queue = guest_sym(
            b"libgui.so\0",
            b"_ZN7android11BufferQueue17createBufferQueueEPNS_2spINS_22IGraphicBufferProducerEEEPNS1_INS_22IGraphicBufferConsumerEEEb\0",
        );
        let item_consumer_ctor = guest_sym(b"libgui.so\0", ITEM_CONSUMER_CTOR_SYMBOL);
        let item_ctor = guest_sym(b"libgui.so\0", b"_ZN7android10BufferItemC1Ev\0");
        let item_dtor = guest_sym(b"libgui.so\0", b"_ZN7android10BufferItemD1Ev\0");
        let get_native_buffer = guest_sym(b"libui.so\0", GRAPHIC_BUFFER_GET_NATIVE_BUFFER);
        if get_native_buffer.is_null() {
            eprintln!("[blast] libui.so is missing Android 17 GraphicBuffer::getNativeBuffer() const; private-layout fallback is unsupported");
            return None;
        }
        let acquire = guest_sym(b"libgui.so\0", ACQUIRE_BUFFER_SYMBOL);
        let release = guest_sym(
            b"libgui.so\0",
            b"_ZN7android18BufferItemConsumer13releaseBufferERKNS_10BufferItemERKNS_2spINS_5FenceEEENSt3__18optionalINS9_8functionIFvRKNS4_INS_13GraphicBufferEEEEEEEE\0",
        );
        let set_default_size = guest_sym(
            b"libgui.so\0",
            b"_ZN7android12ConsumerBase20setDefaultBufferSizeEjj\0",
        );
        let set_default_format = guest_sym(
            b"libgui.so\0",
            b"_ZN7android12ConsumerBase22setDefaultBufferFormatEi\0",
        );
        let set_consumer_usage = guest_sym(b"libgui.so\0", CONSUMER_USAGE_SYMBOL);
        let set_max_acquired = guest_sym(
            b"libgui.so\0",
            b"_ZN7android12ConsumerBase25setMaxAcquiredBufferCountEi\0",
        );
        let surface_ctor = guest_sym(
            b"libgui.so\0",
            b"_ZN7android7SurfaceC1ERKNS_2spINS_22IGraphicBufferProducerEEEbRKNS1_INS_7IBinderEEE\0",
        );
        let set_buffers_format = guest_sym(
            b"libgui.so\0",
            b"_ZN7android7Surface16setBuffersFormatEi\0",
        );
        let set_user_dimensions = guest_sym(
            b"libgui.so\0",
            b"_ZN7android7Surface24setBuffersUserDimensionsEjj\0",
        );
        let inc_strong = guest_sym(b"libutils.so\0", b"_ZNK7android7RefBase9incStrongEPKv\0");
        let dec_strong = guest_sym(b"libutils.so\0", b"_ZNK7android7RefBase9decStrongEPKv\0");
        let get_strong_count = guest_sym(b"libutils.so\0", b"_ZNK7android7RefBase14getStrongCountEv\0");
        let consumer_disconnect = guest_sym(
            b"libgui.so\0",
            b"_ZN7android19BufferQueueConsumer10disconnectEv\0",
        );
        let producer_disconnect = guest_sym(
            b"libgui.so\0",
            b"_ZN7android19BufferQueueProducer10disconnectEiNS_22IGraphicBufferProducer14DisconnectModeE\0",
        );
        let bbq_ctor = guest_sym(
            b"libgui.so\0",
            b"_ZN7android16BLASTBufferQueueC1ERKNSt3__112basic_stringIcNS1_11char_traitsIcEENS1_9allocatorIcEEEEb\0",
        );
        let bbq_update = guest_sym(
            b"libgui.so\0",
            b"_ZN7android16BLASTBufferQueue6updateERKNS_2spINS_14SurfaceControlEEEjji\0",
        );
        if create_buffer_queue.is_null()
            || item_consumer_ctor.is_null()
            || item_ctor.is_null()
            || item_dtor.is_null()
            || acquire.is_null()
            || release.is_null()
            || set_default_size.is_null()
            || set_default_format.is_null()
            || set_consumer_usage.is_null()
            || set_max_acquired.is_null()
            || surface_ctor.is_null()
            || set_buffers_format.is_null()
            || set_user_dimensions.is_null()
            || inc_strong.is_null()
            || dec_strong.is_null()
            || get_strong_count.is_null()
            || consumer_disconnect.is_null()
            || producer_disconnect.is_null()
            || bbq_ctor.is_null()
            || bbq_update.is_null()
        {
            eprintln!("[blast] libgui/libutils is missing a required entry point");
            return None;
        }
        Some(Gui {
            create_buffer_queue: std::mem::transmute(create_buffer_queue),
            item_consumer_ctor: std::mem::transmute(item_consumer_ctor),
            item_ctor: std::mem::transmute(item_ctor),
            item_dtor: std::mem::transmute(item_dtor),
            get_native_buffer: std::mem::transmute(get_native_buffer),
            get_layer_id: {
                let ptr = guest_sym(b"libgui.so\0", b"_ZNK7android14SurfaceControl10getLayerIdEv\0");
                (!ptr.is_null()).then(|| std::mem::transmute(ptr))
            },
            acquire: std::mem::transmute(acquire),
            release: std::mem::transmute(release),
            set_default_size: std::mem::transmute(set_default_size),
            set_default_format: std::mem::transmute(set_default_format),
            set_consumer_usage: std::mem::transmute(set_consumer_usage),
            set_max_acquired: std::mem::transmute(set_max_acquired),
            surface_ctor: std::mem::transmute(surface_ctor),
            set_buffers_format: std::mem::transmute(set_buffers_format),
            set_user_dimensions: std::mem::transmute(set_user_dimensions),
            inc_strong: std::mem::transmute(inc_strong),
            dec_strong: std::mem::transmute(dec_strong),
            get_strong_count: std::mem::transmute(get_strong_count),
            consumer_disconnect: std::mem::transmute(consumer_disconnect),
            producer_disconnect: std::mem::transmute(producer_disconnect),
            bbq_ctor: std::mem::transmute(bbq_ctor),
            bbq_update: std::mem::transmute(bbq_update),
            no_fence: guest_sym(b"libui.so\0", b"_ZN7android5Fence8NO_FENCEE\0") as usize,
        })
    })
    .as_ref()
}

// ---------------------------------------------------------------------------
// The hosted object
// ---------------------------------------------------------------------------

/// Bytes reserved for a `libgui` object we construct ourselves.
///
/// `Surface`, `BufferItemConsumer` and `BLASTBufferQueue` have no exported
/// `sizeof`. This existing reservation still needs target-build size/alignment
/// validation; the native-buffer accessor fixture does not validate it.
const OBJECT_SIZE: usize = 8192;

/// One hosted `BLASTBufferQueue`.
///
/// android17-release StrongPointer.h stores one object pointer in `sp<T>`;
/// `producer`/`consumer` reserve an extra, unused word, not a control block.
struct Blast {
    producer: [usize; 2],
    consumer: [usize; 2],
    /// `android::BufferItemConsumer*` — the consumer end, owned by us.
    item_consumer: *mut c_void,
    /// `android::Surface*` — the native half of the Java `Surface` we hand out.
    surface: *mut c_void,
    /// A **real** `android::BLASTBufferQueue*`.
    ///
    /// Android 17's hwui calls `syncNextTransaction`, `applyPendingTransactions`,
    /// `mergeWithNextTransaction`, `gatherPendingTransactions` and the two
    /// callback setters on whatever `BLASTBufferQueue.nativeCreate` returned, so
    /// that value has to be a genuine object with those methods' state. Its own
    /// buffer queue stays idle: the frames are still produced and consumed
    /// through `surface`/`item_consumer` above, because there is no
    /// SurfaceFlinger to release them.
    bbq: *mut c_void,
    /// Global reference to that Java `Surface`, created on first request.
    java_state: Mutex<JavaState>,
    stopped: std::sync::atomic::AtomicBool,
    /// Set on every consumer exit, including connection/setup failures.
    consumer_done: std::sync::atomic::AtomicBool,
    /// References taken by keep_alive in native_create (bits below).
    owned_refs: u8,
    /// Outstanding Java/native Surface handouts, separate from our owner ref.
    surface_refs: std::sync::atomic::AtomicUsize,
    /// The daemon surface the consumer thread presents frames on (0 until the
    /// first frame).
    video_surface: std::sync::atomic::AtomicU32,
    /// Android's SurfaceControl identity, not the daemon subsurface id.
    layer_id: std::sync::atomic::AtomicU32,
    /// SurfaceView layout size, independent of the decoder's buffer dimensions.
    display_size: std::sync::atomic::AtomicU64,
    /// Gralloc fds already open when this queue was created. fds from this set
    /// that still exist at teardown belong to older screens and mark the leak.
    fds_at_create: std::sync::Mutex<Vec<i32>>,
}

// JNI metadata is serialized; the consumer reads only immutable native
// pointers and atomics. Native BufferQueue methods provide their own locking.
struct JavaState {
    java_surface: usize,
    width: u32,
    height: u32,
    format: i32,
}

/// Hosted objects, kept alive for the life of the process.
///
/// Java and hwui hold the real `BLASTBufferQueue*`; this table maps that native
/// handle to the separately allocated Rust state used by the consumer thread.
static BLASTS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

const REF_ITEM_CONSUMER: u8 = 1;
const REF_SURFACE: u8 = 2;
const REF_BBQ: u8 = 4;

/// Find the queue for a Java-held pointer, newest first. Freed `calloc`
/// blocks are address-reused by later queues (measured: surface/bbq/producer
/// recycled after a teardown), and retired entries leave the registry only
/// when the reaper frees them, so the newest matching entry is the live one.
/// A stale stopped entry answering instead made `nativeGetSurface` return
/// null — ViewRootImpl then failed with `Surface.transferFrom(null)`.
unsafe fn blast_at(ptr: i64) -> Option<&'static Blast> {
    if ptr == 0 {
        return None;
    }
    let state = BLASTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .rev()
        .find_map(|&(native, state)| (native == ptr as usize).then_some(state))?;
    Some(&*(state as *const Blast))
}

unsafe fn blast_at_surface(surface: i64) -> Option<&'static Blast> {
    let state = BLASTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .rev()
        .find_map(|&(_, state)| {
            let blast = &*(state as *const Blast);
            (blast.surface as i64 == surface).then_some(state)
        })?;
    Some(&*(state as *const Blast))
}

/// `BLASTBufferQueue.nativeCreate(String name, boolean updateDestinationFrame)`
/// → `long`.
///
/// The signature is read back from the class at registration time (see
/// [`__pengudroid_register_blast_buffer_queue`]); this release passes only the
/// name and the flag, and the geometry arrives later through `nativeUpdate`.
unsafe extern "C" fn native_create(
    _env: *mut c_void,
    _class: *mut c_void,
    _name: *mut c_void,
    _update_destination_frame: u8,
) -> i64 {
    // A 1x1 default keeps `dequeueBuffer` legal until `update` arrives.
    let (width, height, format) = (1u32, 1u32, 0i32);
    let Some(gui) = gui() else {
        return 0;
    };

    // A real producer/consumer pair. `consumerIsSurfaceFlinger = false` keeps
    // the queue in "app" mode (no SurfaceFlinger-only buffer accounting).
    let mut producer = [0usize; 2];
    let mut consumer = [0usize; 2];
    (gui.create_buffer_queue)(&mut producer, &mut consumer, false);
    if producer[0] == 0 || consumer[0] == 0 {
        eprintln!("[blast] BufferQueue::createBufferQueue returned nothing");
        return 0;
    }

    // The consumer end is what we pull frames from. `USAGE_HW_TEXTURE |
    // USAGE_HW_COMPOSER` is what SurfaceFlinger would ask for; the allocator
    // ignores it, but the decoder reads it back.
    let usage: u64 = 0x100 | 0x200; // GRALLOC_USAGE_HW_TEXTURE | HW_COMPOSER
                                    // These are C++ objects whose real sizes are not exported. Over-allocating
                                    // is the only safe option: an undersized block corrupts the heap when the
                                    // constructor writes past it (measured: `sysmalloc: assertion failed`).
    let item_consumer = libc::calloc(1, OBJECT_SIZE);
    if item_consumer.is_null() {
        return 0;
    }
    (gui.item_consumer_ctor)(item_consumer, &consumer, usage, 4, false);
    // `ConsumerBase` is a `RefBase`, and `decStrong` on the last reference runs
    // `delete this` — which would `free()` a block we got from `calloc` and
    // leave `Blast::item_consumer` dangling (measured: SIGSEGV inside
    // `BufferItemConsumer::acquireBuffer`, jumping into `main_arena`). Take a
    // reference of our own so the object outlives every consumer of it.
    let mut owned_refs = 0;
    if keep_alive(gui, "item_consumer", item_consumer, None) {
        owned_refs |= REF_ITEM_CONSUMER;
    }
    if std::env::var_os("PENGUDROID_TRACE_VIDEO").is_some() {
        // The vtable pointer is the cheapest proof that the constructor really
        // ran: `BufferItemConsumer::acquireBuffer` calls through it, and a
        // garbage value there is a SIGSEGV inside libgui.
        let vtable = *(item_consumer as *const usize);
        eprintln!(
            "[blast] item_consumer={:#x} vtable={vtable:#x} consumer={:#x}",
            item_consumer as usize, consumer[0] as usize
        );
    }
    (gui.set_default_size)(item_consumer, width, height);
    (gui.set_default_format)(item_consumer, format);
    (gui.set_consumer_usage)(item_consumer, usage);
    (gui.set_max_acquired)(item_consumer, 2);

    // The producer side, wrapped in a real `Surface`.
    let surface = libc::calloc(1, OBJECT_SIZE);
    if surface.is_null() {
        return 0;
    }
    (gui.surface_ctor)(surface, &producer, true, &EMPTY_SP);
    // Same reason as `item_consumer`: `Surface` is a `RefBase`, so the last
    // `decStrong` would `delete this` on a `calloc` block. The reference we take
    // here is the one `Blast::surface` relies on.
    if keep_alive(gui, "surface", surface, Some(0)) {
        owned_refs |= REF_SURFACE;
    }
    (gui.set_buffers_format)(surface, format);
    (gui.set_user_dimensions)(surface, width, height);

    // A real `BLASTBufferQueue`. The constructor only records its name; the
    // queue is created from `onFirstRef()` → `initialize()`, which `incStrong`
    // triggers. `initialize()` asks SurfaceFlinger for the maximum acquired
    // buffer count over binder, so the broker answers that call.
    let bbq = libc::calloc(1, OBJECT_SIZE);
    if bbq.is_null() {
        return 0;
    }
    let empty_name = [0u8; 24];
    (gui.bbq_ctor)(bbq, &empty_name, false);
    // `BLASTBufferQueue : public ConsumerBase::FrameAvailableListener`, and that
    // listener derives from `virtual RefBase`, so `RefBase` is *not* at offset 0.
    // `keep_alive` reads the vtable's vbase entry, and its `incStrong` is also
    // what triggers `onFirstRef()` → `initialize()` (which creates the queue and
    // asks the broker for the max acquired buffer count).
    if !keep_alive(gui, "bbq", bbq, None) {
        eprintln!("[blast] BLASTBufferQueue is not refcounted as expected");
        return 0;
    }
    owned_refs |= REF_BBQ;

    let blast = Box::new(Blast {
        producer,
        consumer,
        item_consumer,
        surface,
        bbq,
        java_state: Mutex::new(JavaState {
            java_surface: 0,
            width,
            height,
            format,
        }),
        stopped: std::sync::atomic::AtomicBool::new(false),
        consumer_done: std::sync::atomic::AtomicBool::new(false),
        owned_refs,
        surface_refs: std::sync::atomic::AtomicUsize::new(0),
        video_surface: std::sync::atomic::AtomicU32::new(0),
        layer_id: std::sync::atomic::AtomicU32::new(0),
        display_size: std::sync::atomic::AtomicU64::new(((width as u64) << 32) | height as u64),
        fds_at_create: std::sync::Mutex::new(
            if std::env::var_os("PENGUDROID_TRACE_BLAST_LEAKS").is_some() {
                gralloc_fd_list()
            } else {
                Vec::new()
            },
        ),
    });
    let ptr = Box::into_raw(blast);
    // Keyed by the value Java (and therefore hwui) holds: the real queue.
    BLASTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((bbq as usize, ptr as usize));
    eprintln!(
        "[blast] created {width}x{height} fmt={format:#x} producer={:#x} surface={:#x} bbq={:#x}",
        producer[0] as usize, surface as usize, bbq as usize
    );
    start_consumer(ptr);
    bbq as i64
}

/// Compute the dialog's real window frame from LayoutParams and the measured
/// DecorView. The hosted window session keeps the display container, while the
/// compositor positions the resulting popup surface at this frame.
unsafe fn dialog_frame(
    env: *mut c_void,
    view: *mut c_void,
    params: *mut c_void,
    view_class: *mut c_void,
    params_class: *mut c_void,
) -> [i32; 4] {
    let dimension = |name: &CStr| {
        std::env::var(name.to_str().unwrap_or_default())
            .ok()
            .and_then(|value| value.trim().parse::<i32>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(720)
    };
    let display_w = dimension(c"PENGUDROID_SURFACE_W");
    let display_h = dimension(c"PENGUDROID_SURFACE_H");
    let get_width = jni_get_method_id(env, view_class, c"getWidth", c"()I");
    let get_height = jni_get_method_id(env, view_class, c"getHeight", c"()I");
    let measured_w = if get_width.is_null() {
        display_w
    } else {
        jni_call_int(env, view, get_width)
    };
    let measured_h = if get_height.is_null() {
        display_h
    } else {
        jni_call_int(env, view, get_height)
    };
    let width_field = jni_field_id(env, params_class, c"width", c"I");
    let height_field = jni_field_id(env, params_class, c"height", c"I");
    let gravity_field = jni_field_id(env, params_class, c"gravity", c"I");
    let x_field = jni_field_id(env, params_class, c"x", c"I");
    let y_field = jni_field_id(env, params_class, c"y", c"I");
    let param_w = jni_int_field(env, params, width_field);
    let param_h = jni_int_field(env, params, height_field);
    let width = if param_w >= 0 {
        param_w
    } else if param_w == -1 {
        display_w
    } else {
        measured_w
    }
    .max(1);
    let height = if param_h >= 0 {
        param_h
    } else if param_h == -1 {
        display_h
    } else {
        measured_h
    }
    .max(1);
    let gravity = jni_int_field(env, params, gravity_field);
    let mut left = jni_int_field(env, params, x_field);
    let mut top = jni_int_field(env, params, y_field);
    if gravity & 0x7 == 0x1 {
        left += (display_w - width) / 2;
    } else if gravity & 0x7 == 0x5 {
        left += display_w - width;
    }
    if gravity & 0x70 == 0x10 {
        top += (display_h - height) / 2;
    } else if gravity & 0x70 == 0x50 {
        top += display_h - height;
    }
    [left, top, left + width, top + height]
}

type PopupFrameResolver = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut [i32; 4]) -> bool;
static POPUP_FRAME_RESOLVER: Mutex<Option<PopupFrameResolver>> = Mutex::new(None);

#[no_mangle]
pub extern "C" fn __pengudroid_set_popup_frame_resolver(resolver: PopupFrameResolver) {
    *POPUP_FRAME_RESOLVER.lock().unwrap_or_else(|e| e.into_inner()) = Some(resolver);
}

/// Publish ViewRoot metadata at the exact point where Android has assigned
/// mBlastBufferQueue but has not created HWUI's EGLSurface yet. Waiting for the
/// next main-Looper pass lets the first transparent popup frame go to main.
unsafe fn publish_window_layer(env: *mut c_void, queue_ptr: i64, native_surface: *mut c_void) {
    use pengudroid_proto::{default_socket_path, Message, Role, PROTO_VERSION};
    use pengudroid_socket::Connection;

    let _ = (|| -> Option<()> {
        let wmg = jni_find_class(env, c"android/view/WindowManagerGlobal");
        let roots = {
            let instance = jni_static_object(
                env,
                wmg,
                c"getInstance",
                c"()Landroid/view/WindowManagerGlobal;",
            );
            if instance.is_null() {
                return None;
            }
            let field = jni_field_id(env, wmg, c"mRoots", c"Ljava/util/ArrayList;");
            (!field.is_null()).then(|| jni_object_field(env, instance, field))?
        };
        let list = jni_find_class(env, c"java/util/ArrayList");
        let size = jni_get_method_id(env, list, c"size", c"()I");
        let get = jni_get_method_id(env, list, c"get", c"(I)Ljava/lang/Object;");
        if size.is_null() || get.is_null() {
            return None;
        }
        let root_class = jni_find_class(env, c"android/view/ViewRootImpl");
        let queue_field = jni_field_id(
            env,
            root_class,
            c"mBlastBufferQueue",
            c"Landroid/graphics/BLASTBufferQueue;",
        );
        let params_field = jni_field_id(
            env,
            root_class,
            c"mWindowAttributes",
            c"Landroid/view/WindowManager$LayoutParams;",
        );
        let added_field = jni_field_id(env, root_class, c"mAdded", c"Z");
        let stopped_field = jni_field_id(env, root_class, c"mStopped", c"Z");
        let view_field = jni_field_id(env, root_class, c"mView", c"Landroid/view/View;");
        if queue_field.is_null() || params_field.is_null() {
            jni_clear_exception(env);
            return None;
        }
        let queue_class = jni_find_class(env, c"android/graphics/BLASTBufferQueue");
        let native_field = jni_field_id(env, queue_class, c"mNativeObject", c"J");
        let params_class = jni_find_class(env, c"android/view/WindowManager$LayoutParams");
        let type_field = jni_field_id(env, params_class, c"type", c"I");
        let view_class = jni_find_class(env, c"android/view/View");
        let visibility = jni_get_method_id(env, view_class, c"getVisibility", c"()I");
        let system = jni_find_class(env, c"java/lang/System");
        let frame_field = jni_field_id(env, root_class, c"mWinFrame", c"Landroid/graphics/Rect;");
        let insets_field = jni_field_id(
            env,
            params_class,
            c"surfaceInsets",
            c"Landroid/graphics/Rect;",
        );
        let rect_class = jni_find_class(env, c"android/graphics/Rect");
        let rect_left = jni_field_id(env, rect_class, c"left", c"I");
        let rect_top = jni_field_id(env, rect_class, c"top", c"I");
        let rect_right = jni_field_id(env, rect_class, c"right", c"I");
        let rect_bottom = jni_field_id(env, rect_class, c"bottom", c"I");
        let read_rect = |rect: *mut c_void| -> [i32; 4] {
            if rect.is_null()
                || rect_left.is_null()
                || rect_top.is_null()
                || rect_right.is_null()
                || rect_bottom.is_null()
            {
                return [0; 4];
            }
            [
                jni_int_field(env, rect, rect_left),
                jni_int_field(env, rect, rect_top),
                jni_int_field(env, rect, rect_right),
                jni_int_field(env, rect, rect_bottom),
            ]
        };
        let count = jni_call_int(env, roots, size);
        for index in 0..count {
            let root = jni_call_object(env, roots, get, &[JValue { i: index }]);
            if root.is_null() {
                continue;
            }
            let queue = jni_object_field(env, root, queue_field);
            if queue.is_null() || jni_long_field(env, queue, native_field) != queue_ptr {
                continue;
            }
            let params = jni_object_field(env, root, params_field);
            if params.is_null() {
                return None;
            }
            let window_type = jni_int_field(env, params, type_field);
            let view = jni_object_field(env, root, view_field);
            let visible = jni_bool_field(env, root, added_field)
                && !jni_bool_field(env, root, stopped_field)
                && !view.is_null()
                && (visibility.is_null() || jni_call_int(env, view, visibility) == 0);
            let root_id = jni_static_int(
                env,
                system,
                c"identityHashCode",
                c"(Ljava/lang/Object;)I",
                root,
            ) as u32 as u64;
            let mut frame = if frame_field.is_null() {
                [0; 4]
            } else {
                read_rect(jni_object_field(env, root, frame_field))
            };
            if visible && (1000..=1999).contains(&window_type) {
                let resolver = *POPUP_FRAME_RESOLVER.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(resolve) = resolver {
                    // The emulated full-display mWinFrame still has origin
                    // (0,0). Position the popup before EGL can show it, using
                    // the very same anchor as later apphost registrations.
                    resolve(env, params, view, &mut frame);
                }
            }
            let surface_insets = if insets_field.is_null() {
                [0; 4]
            } else {
                read_rect(jni_object_field(env, params, insets_field))
            };
            let message = Message::RegisterWindowLayer {
                native_window: native_surface as u64,
                root_id,
                window_type,
                visible,
                // This runs on the Android main thread immediately after the
                // BLAST queue is assigned, before RenderThread can ask for the
                // geometry. Publishing real values here avoids a circular wait
                // between RenderThread and the later apphost Looper observer.
                frame,
                surface_insets,
            };
            static CLIENT: Mutex<Option<Connection>> = Mutex::new(None);
            let mut slot = CLIENT.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                let conn = Connection::connect_endpoint(&default_socket_path()).ok()?;
                let _ = conn.set_read_timeout(Some(std::time::Duration::from_millis(2000)));
                conn.send_message(
                    &Message::Hello {
                        version: PROTO_VERSION,
                        role: Role::Guest,
                        pid: std::process::id() as i32,
                    },
                    &[],
                )
                .ok()?;
                let (reply, fds) = conn.recv_message().ok()?;
                for fd in fds {
                    libc::close(fd);
                }
                if !matches!(reply, Message::Welcome { version, .. } if version == PROTO_VERSION) {
                    return None;
                }
                *slot = Some(conn);
            }
            let result = (|| -> Result<(), String> {
                let conn = slot.as_ref().unwrap();
                conn.send_message(&message, &[])
                    .map_err(|e| e.to_string())?;
                let (reply, fds) = conn.recv_message().map_err(|e| e.to_string())?;
                for fd in fds {
                    libc::close(fd);
                }
                if matches!(reply, Message::Ack) {
                    Ok(())
                } else {
                    Err(format!("register layer reply: {reply:?}"))
                }
            })();
            if result.is_err() {
                *slot = None;
                return None;
            }
            eprintln!("[blast] published layer native={:#x} root={root_id} type={window_type} visible={visible} frame={frame:?}", native_surface as usize);
            return Some(());
        }
        None
    })();
}

/// `BLASTBufferQueue.nativeGetSurface(long ptr, boolean includeHandle)` →
/// `android.view.Surface`.
///
/// The Java object is built once with `Surface(long)`, which is exactly how the
/// framework wraps a native `Surface*`.
unsafe extern "C" fn native_get_surface(
    env: *mut c_void,
    _class: *mut c_void,
    ptr: i64,
    _include_handle: u8,
) -> *mut c_void {
    let Some(blast) = blast_at(ptr) else {
        return std::ptr::null_mut();
    };
    let mut state = blast.java_state.lock().unwrap_or_else(|e| e.into_inner());
    if blast.stopped.load(std::sync::atomic::Ordering::Acquire) {
        return std::ptr::null_mut();
    }
    if state.java_surface != 0 {
        return state.java_surface as *mut c_void;
    }
    let surface_class = jni_find_class(env, c"android/view/Surface");
    if surface_class.is_null() {
        eprintln!("[blast] android/view/Surface not found");
        return std::ptr::null_mut();
    }
    let ctor = jni_get_method_id(env, surface_class, c"<init>", c"(J)V");
    if ctor.is_null() {
        eprintln!("[blast] Surface(long) constructor missing");
        return std::ptr::null_mut();
    }
    // `Surface(long)` does not take a reference; the Java object owns one.
    if let Some(gui) = gui() {
        if keep_alive(gui, "surface(handout)", blast.surface, Some(0)) {
            blast
                .surface_refs
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
    let args = [JValue {
        j: blast.surface as i64,
    }];
    let local = jni_new_object(env, surface_class, ctor, &args);
    if local.is_null() {
        eprintln!("[blast] new Surface(long) threw");
        return std::ptr::null_mut();
    }
    state.java_surface = jni_new_global_ref(env, local) as usize;
    publish_window_layer(env, ptr, blast.surface);
    eprintln!(
        "[blast] handed out a Surface for {:#x}",
        blast.surface as usize
    );
    state.java_surface as *mut c_void
}

/// `BLASTBufferQueue.nativeUpdate(long ptr, long surfaceControl, long width,
/// long height, int format)`.
///
/// The real implementation also queues a SurfaceControl transaction; there is no
/// SurfaceFlinger to receive it. The geometry is what the producer needs, and
/// `Surface` carries it into `dequeueBuffer` itself.
unsafe extern "C" fn native_update(
    env: *mut c_void,
    _class: *mut c_void,
    ptr: i64,
    surface_control: i64,
    width: i64,
    height: i64,
    format: i32,
) {
    let Some(gui) = gui() else {
        return;
    };
    let Some(blast) = blast_at(ptr) else {
        eprintln!("[blast] update: unknown queue {ptr:#x}");
        return;
    };
    eprintln!("[blast] update: enter ptr={ptr:#x} sc={surface_control:#x} {width}x{height} fmt={format:#x}");
    // Canvas also reads GraphicBuffer::format, not just the native handle.
    // Supply the concrete layout before either producer records the format.
    let format = crate::ahardwarebuffer::concrete_window_format(format);
    let mut state = blast.java_state.lock().unwrap_or_else(|e| e.into_inner());
    if blast.stopped.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let (w, h) = (width.max(1) as u32, height.max(1) as u32);

    // Drive the real queue too: hwui reads its geometry back and uses it for the
    // sync-transaction path. `update` takes `const sp<SurfaceControl>&`, so the
    // argument is a pointer to one pointer (an `sp` is a single word here) and
    // the assignment inside the callee takes the reference.
    if !blast.bbq.is_null() && surface_control != 0 {
        let sc = surface_control as *mut c_void;
        eprintln!("[blast] update: calling real BLASTBufferQueue::update");
        (gui.bbq_update)(blast.bbq, &sc, w, h, format);
        eprintln!("[blast] update: real update returned");
        if let Some(get_layer_id) = gui.get_layer_id {
            let layer_id = get_layer_id(sc).max(0) as u32;
            let previous = blast.layer_id.swap(layer_id, std::sync::atomic::Ordering::AcqRel);
            if previous != layer_id {
                crate::binder::surface_control::detach_surface(blast.surface as usize, previous);
                crate::binder::surface_control::attach_surface(blast.surface as usize, layer_id);
                if std::env::var_os("PENGUDROID_TRACE_SURFACE_GRAPH").is_some() {
                    let info = crate::binder::surface_control::lookup(layer_id);
                    eprintln!("[blast] surface={:#x} attached to layer={layer_id} {info:?}", blast.surface as usize);
                }
            }
        }
    }

    if format != state.format {
        (gui.set_buffers_format)(blast.surface, format);
        (gui.set_default_format)(blast.item_consumer, format);
        state.format = format;
    }
    let resized = w != state.width || h != state.height;
    if resized {
        (gui.set_user_dimensions)(blast.surface, w, h);
        (gui.set_default_size)(blast.item_consumer, w, h);
        state.width = w;
        state.height = h;
    }
    blast.display_size.store(
        ((w as u64) << 32) | h as u64,
        std::sync::atomic::Ordering::Release,
    );
    drop(state);
    // SurfaceView.setBufferSize can update an existing queue without
    // Surface.copyFrom. API 37 has already set mScreenRect here. Refresh the
    // destination before the client recreates EGL, outside the queue lock.
    if !env.is_null() && SURFACE_VIEW_LOOKUP.get().is_some()
        && (crate::binder::surface_control::view_layout(blast.surface as usize).is_some()
            || (resized && std::env::var_os("PENGUDROID_QT_ROTATE").is_some()))
    {
        update_view_layout(env, ptr, blast.surface as usize);
    }
    eprintln!("[blast] update {w}x{h} fmt={format:#x}");
}

/// `BLASTBufferQueue.nativeDestroy(long ptr)`.
///
/// Keep the small native wrappers alive while Java may still hold a Surface,
/// but disconnect the real queue: that is what releases its gralloc slots.
/// `BufferQueueConsumer::disconnect` is internally locked and wakes the
/// consumer, so it is safe to pair with the atomic stop without joining the
/// consumer on Android's UI thread.
unsafe extern "C" fn native_destroy(env: *mut c_void, _class: *mut c_void, ptr: i64) {
    let Some(blast) = blast_at(ptr) else { return };
    if blast
        .stopped
        .swap(true, std::sync::atomic::Ordering::AcqRel)
    {
        return;
    }
    let java_surface = {
        let mut state = blast.java_state.lock().unwrap_or_else(|e| e.into_inner());
        let layer_id = blast.layer_id.swap(0, std::sync::atomic::Ordering::AcqRel);
        crate::binder::surface_control::detach_surface(blast.surface as usize, layer_id);
        std::mem::take(&mut state.java_surface)
    };
    // DeleteGlobalRef alone waits for GC and leaves native handout references
    // alive indefinitely while an old ViewRoot is reachable. The queue is
    // stopped now, so release its Java Surface explicitly before dropping it.
    release_java_surface(env, java_surface as *mut c_void);
    jni_delete_global_ref(env, java_surface as *mut c_void);
    let before_disconnect = gralloc_fd_count();
    let disconnected = if blast.consumer[0] == 0 {
        false
    } else if let Some(gui) = gui() {
        let rc = (gui.consumer_disconnect)(blast.consumer[0] as *mut c_void);
        if rc != 0 {
            eprintln!("[blast] queue disconnect failed: {rc}");
        }
        rc == 0
    } else {
        false
    };
    if blast.producer[0] != 0 {
        if let Some(gui) = gui() {
            // CURRENTLY_CONNECTED_API / DisconnectMode::All. Consumer disconnect
            // alone cannot release core while HWUI retains its native Surface.
            let rc = (gui.producer_disconnect)(blast.producer[0] as *mut c_void, -1, 0);
            if rc != 0 {
                eprintln!("[blast] producer disconnect failed: {rc}");
            }
        }
    }
    // The real BLASTBufferQueue destructor applies pending transactions and
    // calls back into Java. Do it on this attached thread, not on the reaper.
    if blast.owned_refs & REF_BBQ != 0 {
        if let Some(gui) = gui() {
            release_strong(gui, blast.bbq, None);
        }
    }
    eprintln!("[blast] destroyed queue={ptr:#x} disconnected={disconnected}; gralloc_fds={before_disconnect}->{}", gralloc_fd_count());
    let addr = blast as *const Blast as usize;
    let reaped = std::thread::Builder::new()
        .name("pengudroid-blast-gc".into())
        .spawn(move || {
            for _ in 0..400 {
                let blast = unsafe { &*(addr as *const Blast) };
                if blast
                    .consumer_done
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    // nativeDestroy runs before the RenderThread's final EGL
                    // surface/Surface release. Let that asynchronous teardown
                    // finish before balancing our permanent native references.
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    unsafe { release_native(blast) };
                    // Heap-wide pointer/fd scans are expensive diagnostics and
                    // perturb both ART timing and the native allocator. Never
                    // run them in a normal launch.
                    if std::env::var_os("PENGUDROID_TRACE_BLAST_LEAKS").is_some() {
                        scan_for_pointer(
                            blast.surface as usize,
                            blast as *const Blast as usize,
                            "surface",
                        );
                        scan_for_pointer(
                            blast.producer[0],
                            blast as *const Blast as usize,
                            "producer",
                        );
                        let now = gralloc_fd_list();
                        let old: Vec<i32> = blast
                            .fds_at_create
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .iter()
                            .copied()
                            .filter(|fd| now.contains(fd))
                            .collect();
                        if !old.is_empty() {
                            eprintln!(
                                "[blast] {} pre-existing gralloc fd(s) survived: {:?}",
                                old.len(),
                                old
                            );
                            for fd in old.iter().take(3) {
                                scan_for_fd_value(*fd);
                            }
                        }
                    }
                    // The registry entry stays: a late Surface.nativeRelease for
                    // this pointer must still find the zeroed handout count
                    // instead of decStrong-ing freed storage.
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            eprintln!("[blast] consumer did not stop; retaining native queue {addr:#x}");
        })
        .is_ok();
    if !reaped {
        eprintln!("[blast] reaper spawn failed; releasing inline");
        if blast
            .consumer_done
            .load(std::sync::atomic::Ordering::Acquire)
        {
            unsafe { release_native(blast) };
        }
    }
}

/// The remaining natives are pure SurfaceFlinger bookkeeping.
unsafe extern "C" fn native_noop(
    _env: *mut c_void,
    _class: *mut c_void,
    _a: i64,
    _b: i64,
    _c: i64,
    _d: i64,
) {
}

unsafe extern "C" fn native_zero(
    _env: *mut c_void,
    _class: *mut c_void,
    _a: i64,
    _b: i64,
    _c: i64,
    _d: i64,
) -> i64 {
    0
}

/// `android.view.Surface.nativeRelease(long)` balances the native handout.
/// Surface.nativeRelease is a plain RefBase::decStrong for every native
/// Surface; hosted instances additionally update their outstanding-ref count.
unsafe extern "C" fn surface_native_release(_env: *mut c_void, _class: *mut c_void, surface: i64) {
    if surface == 0 {
        return;
    }
    if let Some(blast) = blast_at_surface(surface) {
        let previous = blast
            .surface_refs
            .fetch_update(
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
                |count| count.checked_sub(1),
            )
            .unwrap_or(0);
        // native_destroy may already have bulk-released the handouts. A stale
        // Java finalizer after that point must not decStrong freed storage.
        if previous == 0 {
            return;
        }
    }
    if let Some(gui) = gui() {
        release_strong(gui, surface as *mut c_void, Some(0));
    }
}

type SurfaceViewLookup = unsafe extern "C" fn(*mut c_void, i64, u32, *mut SurfaceViewLayout) -> bool;
static SURFACE_VIEW_LOOKUP: std::sync::OnceLock<SurfaceViewLookup> = std::sync::OnceLock::new();

#[no_mangle]
pub extern "C" fn __pengudroid_set_surface_view_lookup_v3(lookup: SurfaceViewLookup) {
    let _ = SURFACE_VIEW_LOOKUP.set(lookup);
}

unsafe fn update_view_layout(env: *mut c_void, queue_ptr: i64, surface: usize) {
    if let Some(lookup) = SURFACE_VIEW_LOOKUP.get() {
        let mut layout = SurfaceViewLayout::default();
        let control = crate::binder::surface_control::__pengudroid_blast_surface_layer(surface);
        let found = lookup(env, queue_ptr, control, &mut layout);
        if found {
            crate::binder::surface_control::set_view_layout(surface, layout);
        }
        if std::env::var_os("PENGUDROID_TRACE_SURFACE_GRAPH").is_some() {
            eprintln!("[blast] SurfaceView {:#x} matched={found} layout={layout:?}", surface);
        }
    }
}

/// `android.view.Surface.nativeGetFromBlastBufferQueue(long surfacePtr, long
/// queuePtr)` → `long`.
///
/// `Surface.copyFrom(BLASTBufferQueue)` calls this and stores the result in
/// `mNativeObject`. The framework implementation casts `queuePtr` to a real
/// `BLASTBufferQueue*` and calls `getIGraphicBufferProducer()` on it; our
/// object is not one, so the call is hosted and answers with the `Surface` we
/// already built.
unsafe extern "C" fn surface_from_blast(
    env: *mut c_void,
    _class: *mut c_void,
    _surface_ptr: i64,
    queue_ptr: i64,
) -> i64 {
    let Some(blast) = blast_at(queue_ptr) else {
        eprintln!("[blast] nativeGetFromBlastBufferQueue: unknown queue {queue_ptr:#x}");
        return 0;
    };
    if blast.stopped.load(std::sync::atomic::Ordering::Acquire) {
        return 0;
    }
    // Resolve the owning View while still on its thread, before handing
    // the Surface to a renderer. Ordinary ViewRoots use nativeGetSurface.
    update_view_layout(env, queue_ptr, blast.surface as usize);
    // The Java `Surface` takes ownership of this reference and releases it in
    // `nativeRelease`, so hand out a new one.
    if let Some(gui) = gui() {
        if keep_alive(gui, "surface(copyFrom)", blast.surface, Some(0)) {
            blast
                .surface_refs
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
    eprintln!(
        "[blast] Surface.copyFrom(queue) -> {:#x}",
        blast.surface as usize
    );
    blast.surface as i64
}

/// Identity used for every `incStrong`/`decStrong` pair we make.
static OWNER_ID: u8 = 0;

/// The `RefBase` subobject of a `libgui` object.
///
/// android17-release declares ConsumerBase's RefBase virtual and Surface's
/// RefBase non-virtual. The v[-3] lookup below is still private C++ ABI coupling,
/// not an ANativeWindowBuffer offset, and needs target-build validation.
unsafe fn refbase_of(obj: *mut c_void) -> *mut c_void {
    if obj.is_null() {
        return obj;
    }
    let vptr = *(obj as *const *const u8);
    if vptr.is_null() {
        return obj;
    }
    let off = *(vptr.sub(3 * std::mem::size_of::<usize>()) as *const i32);
    (obj as *mut u8).offset(off as isize) as *mut c_void
}

/// Take a strong reference on a `libgui` object we constructed ourselves.
///
/// Without it the last `decStrong` (Java's `nativeRelease`) runs `delete this`
/// on a block that came from `calloc` and leaves our raw pointer dangling —
/// measured as `Surface::hook_perform` aborting inside `lock_shared()` on freed
/// memory. Returns false (and logs) when the object has no `mRefs`, which means
/// the constructor did not run and calling `incStrong` would fault.
unsafe fn keep_alive(gui: &Gui, what: &str, obj: *mut c_void, fixed_offset: Option<i32>) -> bool {
    let vptr = *(obj as *const *const u8);
    // Remaining private C++ ABI dependencies: Surface's RefBase at +0, the
    // virtual-base entry at v[-3], and RefBase::mRefs immediately after the
    // vptr. The Android 17 inheritance declarations are source-confirmed, but
    // the native-buffer fixture does not establish these target-build offsets.
    let off = match fixed_offset {
        Some(off) => off,
        None if vptr.is_null() => 0,
        None => *(vptr.sub(3 * std::mem::size_of::<usize>()) as *const i32),
    };
    // A vbase offset outside the object we allocated is not a `RefBase` at all;
    // calling `incStrong` there faults. Bail instead of guessing.
    let trace = std::env::var_os("PENGUDROID_TRACE_VIDEO").is_some();
    if off < 0 || off as usize >= OBJECT_SIZE - 16 {
        if trace {
            eprintln!("[blast] {what}: implausible RefBase offset {off}; skipping");
        }
        return false;
    }
    let rb = (obj as *mut u8).offset(off as isize) as *mut c_void;
    let refs = *(rb.add(std::mem::size_of::<usize>()) as *const usize);
    if refs == 0 {
        eprintln!("[blast] {what}: no mRefs at {rb:p}; not taking a reference");
        return false;
    }
    if trace {
        eprintln!("[blast] {what}: RefBase at +{off} ({rb:p}) mRefs={refs:#x}");
    }
    (gui.inc_strong)(rb, &OWNER_ID as *const u8 as *const c_void);
    true
}

/// Drop one reference previously taken by `keep_alive`. The last decStrong may
/// destroy the C++ object; that is safe here because native_destroy has already
/// rejected new users and the consumer has exited.
unsafe fn release_strong(gui: &Gui, obj: *mut c_void, fixed_offset: Option<i32>) {
    if obj.is_null() {
        return;
    }
    let rb = match fixed_offset {
        Some(offset) => (obj as *mut u8).offset(offset as isize) as *mut c_void,
        None => refbase_of(obj),
    };
    let before = (gui.get_strong_count)(rb);
    (gui.dec_strong)(rb, &OWNER_ID as *const u8 as *const c_void);
    let after = if before > 1 {
        (gui.get_strong_count)(rb)
    } else {
        0
    };
    eprintln!("[blast] decStrong refbase={rb:p} strong={before}->{after}");
}

fn gralloc_fd_count() -> usize {
    gralloc_fd_list().len()
}

fn gralloc_fd_list() -> Vec<i32> {
    std::fs::read_dir("/proc/self/fd")
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            std::fs::read_link(entry.path())
                .is_ok_and(|target| target.to_string_lossy().contains("Gralloc"))
        })
        .filter_map(|entry| entry.file_name().to_string_lossy().parse::<i32>().ok())
        .collect()
}

/// Diagnostic: log every writable mapping that still stores the 4-byte value
/// `value`. Gralloc `native_handle_t` blocks hold their descriptors as inline
/// i32 words, so a surviving fd value inside the heap identifies the holder of
/// an unreleased gralloc allocation.
fn scan_for_fd_value(value: i32) {
    use std::os::unix::fs::FileExt;
    eprintln!("[blast] fd scan begin for {value}");
    let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
        eprintln!("[blast] fd scan: cannot read maps");
        return;
    };
    let Ok(mem) = std::fs::File::open("/proc/self/mem") else {
        eprintln!("[blast] fd scan: cannot open /proc/self/mem");
        return;
    };
    let needle = (value as u32).to_le_bytes();
    let mut hits = 0usize;
    let chunk_size = 512 * 1024;
    let mut buf = vec![0u8; chunk_size];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    for line in maps.lines() {
        if std::time::Instant::now() > deadline {
            break;
        }
        let mut parts = line.split_whitespace();
        let Some(range) = parts.next() else { continue };
        let Some(perms) = parts.next() else { continue };
        if !perms.starts_with("rw") || perms.as_bytes().get(3) == Some(&b's') {
            continue;
        }
        let path = line.rsplit_once(' ').map(|(_, p)| p).unwrap_or("");
        if path.starts_with("/dev/") || path.starts_with("/dmabuf") || path.contains("memfd") {
            continue;
        }
        if !path.is_empty() && !path.starts_with('[') && !path.ends_with(".so") {
            continue;
        }
        let Some((start, end)) = range.split_once('-') else {
            continue;
        };
        let (Ok(mut start), Ok(end)) = (
            usize::from_str_radix(start, 16),
            usize::from_str_radix(end, 16),
        ) else {
            continue;
        };
        let size = end.wrapping_sub(start);
        if size > 96 * 1024 * 1024 {
            continue;
        }
        let mut offset = 0usize;
        while start + offset < end {
            let len = chunk_size.min(end - start - offset).max(8);
            let read = mem
                .read_at(&mut buf[..len], (start + offset) as u64)
                .unwrap_or(0);
            if read < 4 {
                break;
            }
            let mut i = 0;
            while i + 4 <= read {
                if buf[i..i + 4] == needle {
                    let addr = start + offset + i;
                    if hits < 10 {
                        let base = addr.saturating_sub(56) & !7;
                        let mut ctx = [0u8; 168];
                        let n = mem.read_at(&mut ctx, base as u64).unwrap_or(0);
                        let words: Vec<String> = (0..n / 8)
                            .map(|k| {
                                format!(
                                    "{:#x}",
                                    u64::from_le_bytes(ctx[k * 8..k * 8 + 8].try_into().unwrap())
                                )
                            })
                            .collect();
                        eprintln!(
                            "[blast] fd {value} retained at {addr:#x} [{path}] near {words:?}"
                        );
                    }
                    hits += 1;
                }
                i += 4;
            }
            if read < len {
                break;
            }
            offset += read;
        }
    }
    eprintln!("[blast] fd {value}: {hits} occurrence(s)");
}

/// Diagnostic: log every writable mapping that still stores the 8-byte pointer
/// `ptr`. The last holder of a retired Surface's strong reference can be
/// identified by which live object still contains its address. Pointers are
/// 8-aligned, so the scan walks each mapping with an 8-byte stride.
fn scan_for_pointer(ptr: usize, skip: usize, label: &str) {
    use std::os::unix::fs::FileExt;
    if ptr == 0 {
        eprintln!("[blast] {label} scan: nothing to scan");
        return;
    }
    eprintln!("[blast] {label} scan begin");
    let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
        eprintln!("[blast] {label} scan: cannot read maps");
        return;
    };
    eprintln!(
        "[blast] {label} scan: maps has {} lines",
        maps.lines().count()
    );
    let Ok(mem) = std::fs::File::open("/proc/self/mem") else {
        eprintln!(
            "[blast] {label} scan: cannot open /proc/self/mem: {}",
            std::io::Error::last_os_error()
        );
        return;
    };
    eprintln!("[blast] {label} scan: mem fd opened");
    let needle = (ptr as u64).to_le_bytes();
    let skip_start = skip & !7;
    let skip_end = skip_start + std::mem::size_of::<Blast>();
    let mut hits = 0usize;
    let chunk_size = 512 * 1024;
    let mut buf = vec![0u8; chunk_size];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut regions = 0usize;
    for line in maps.lines() {
        if std::time::Instant::now() > deadline {
            break;
        }
        let mut parts = line.split_whitespace();
        let Some(range) = parts.next() else { continue };
        let Some(perms) = parts.next() else { continue };
        if !perms.starts_with("rw") || perms.as_bytes().get(3) == Some(&b's') {
            continue;
        }
        // Anonymous memory, [heap] and library .data/.bss segments. Device
        // mappings such as /dev/mali0 are rw-p too, and reading them through
        // /proc/self/mem can block forever inside the GPU driver.
        let path = line.rsplit_once(' ').map(|(_, p)| p).unwrap_or("");
        if path.starts_with("/dev/") || path.starts_with("/dmabuf") || path.contains("memfd") {
            continue;
        }
        if !path.is_empty() && !path.starts_with('[') && !path.ends_with(".so") {
            continue;
        }
        let Some((start, end)) = range.split_once('-') else {
            continue;
        };
        let (Ok(mut start), Ok(end)) = (
            usize::from_str_radix(start, 16),
            usize::from_str_radix(end, 16),
        ) else {
            continue;
        };
        let size = end.wrapping_sub(start);
        if size > 96 * 1024 * 1024 {
            continue;
        }
        regions += 1;
        if regions <= 3 {
            eprintln!("[blast] {label} scan: region {start:#x}-{end:#x} {path}");
        }
        let mut offset = 0usize;
        while start + offset < end {
            let len = chunk_size.min(end - start - offset).max(8);
            let read = mem
                .read_at(&mut buf[..len], (start + offset) as u64)
                .unwrap_or(0);
            if read < 8 {
                break;
            }
            let mut i = 0;
            while i + 8 <= read {
                if buf[i..i + 8] == needle {
                    let addr = start + offset + i;
                    if !(skip_start..skip_end).contains(&addr) {
                        hits += 1;
                        if hits <= 12 {
                            let base = addr.saturating_sub(192) & !7;
                            let mut ctx = [0u8; 248];
                            let n = mem.read_at(&mut ctx, base as u64).unwrap_or(0);
                            let words: Vec<String> = (0..n / 8)
                                .map(|k| {
                                    format!(
                                        "{:#x}",
                                        u64::from_le_bytes(
                                            ctx[k * 8..k * 8 + 8].try_into().unwrap()
                                        )
                                    )
                                })
                                .collect();
                            eprintln!("[blast] {label} {ptr:#x} retained at {addr:#x} [{path}] near {words:?}");
                        }
                    }
                }
                i += 8;
            }
            if read < len {
                break;
            }
            // Pointers are 8-aligned and region starts are page-aligned, so
            // full chunk advances never straddle an aligned needle.
            offset += read;
        }
    }
    eprintln!("[blast] {label} {ptr:#x}: {hits} retained pointer(s)");
}

/// Real `ANativeWindow` refcounting for the interposed NDK entry points.
///
/// `ANativeWindow*` handles from `android_view_Surface_getNativeWindow` point
/// at the `ANativeWindow` base subobject, which libgui's `Surface` layout
/// places one `RefBase` (vtable pointer plus `mRefs`) into the object: 0x10
/// bytes on LP64 and 8 bytes on ARM32, verified against the pinned GSI's
/// libandroid.so `ANativeWindow_toSurface` (`sub x0, x1, #0x10` resp.
/// `sub.w r0, r1, #8`). The `RefBase` — vtable at +0, `mRefs` at
/// `size_of::<usize>()` — therefore sits at `window + ANW_SURFACE_OFFSET`.
/// With the LP64 value on a 32-bit build the "RefBase" landed on the malloc
/// chunk header and `incStrong` faulted (SIGBUS at the chunk size word). The
/// mRefs guard matches [`keep_alive`]: a zero slot means this is not a
/// Surface window.
const ANW_SURFACE_OFFSET: isize = if cfg!(target_pointer_width = "64") {
    -0x10
} else {
    -0x8
};

pub(crate) unsafe fn anw_acquire(window: *mut c_void) {
    let Some(gui) = gui() else { return };
    let surface = (window as *mut u8).offset(ANW_SURFACE_OFFSET) as *mut c_void;
    let refs = *(surface.add(std::mem::size_of::<usize>()) as *const usize);
    if refs == 0 {
        eprintln!("[anw] acquire: no mRefs behind {window:p}; skipping");
        return;
    }
    (gui.inc_strong)(surface, &OWNER_ID as *const u8 as *const c_void);
}

/// Drop one strong reference previously taken by [`anw_acquire`] (or by the
/// real `ANativeWindow_fromSurface`). The last release runs the real Surface
/// destructor on the thread that drops it — the same pattern the queue's own
/// teardown already uses for the item consumer.
pub(crate) unsafe fn anw_release(window: *mut c_void) {
    let Some(gui) = gui() else { return };
    let surface = (window as *mut u8).offset(ANW_SURFACE_OFFSET) as *mut c_void;
    let refs = *(surface.add(std::mem::size_of::<usize>()) as *const usize);
    if refs == 0 {
        eprintln!("[anw] release: no mRefs behind {window:p}; skipping");
        return;
    }
    let before = (gui.get_strong_count)(surface);
    (gui.dec_strong)(surface, &OWNER_ID as *const u8 as *const c_void);
    let after = if before > 1 {
        (gui.get_strong_count)(surface)
    } else {
        0
    };
    eprintln!("[anw] release {surface:p} strong={before}->{after}");
}

unsafe fn release_native(blast: &Blast) {
    let Some(gui) = gui() else { return };
    let handouts = blast
        .surface_refs
        .swap(0, std::sync::atomic::Ordering::AcqRel);
    for _ in 0..handouts {
        release_strong(gui, blast.surface, Some(0));
    }
    eprintln!("[blast] released {handouts} outstanding Surface handouts");
    if blast.owned_refs & REF_SURFACE != 0 {
        eprintln!("[blast] release surface={:#x}", blast.surface as usize);
        release_strong(gui, blast.surface, Some(0));
    }
    if blast.owned_refs & REF_ITEM_CONSUMER != 0 {
        eprintln!(
            "[blast] release item_consumer={:#x}",
            blast.item_consumer as usize
        );
        release_strong(gui, blast.item_consumer, None);
    }
    // Match BufferQueue::createBufferQueue in the target libgui: producer's
    // RefBase is virtual (v[-3]); BufferQueueConsumer's is at offset zero.
    // These are the owning sp<> references returned to native_create.
    if blast.producer[0] != 0 {
        release_strong(gui, blast.producer[0] as *mut c_void, None);
    }
    if blast.consumer[0] != 0 {
        release_strong(gui, blast.consumer[0] as *mut c_void, Some(0));
    }
    eprintln!(
        "[blast] native references released for queue={:#x}; gralloc_fds={}",
        blast.bbq as usize,
        gralloc_fd_count()
    );
}

// ---------------------------------------------------------------------------
// Frame consumer → daemon
// ---------------------------------------------------------------------------

/// `DRM_FORMAT_*` fourcc for an Android `HAL_PIXEL_FORMAT_*`, plus bytes per
/// pixel. The daemon imports the buffer as a linear dma-buf, so the fourcc has
/// to describe the byte order the decoder actually wrote.
fn fourcc_for(format: i32) -> (u32, u32) {
    match format {
        4 => (0x3631_4752, 2),    // RGB_565  -> DRM_FORMAT_RGB565
        1 => (0x3432_4241, 4),    // RGBA_8888 -> DRM_FORMAT_ABGR8888
        0x22 => (0x3432_4258, 4), // RGBX_8888 -> DRM_FORMAT_XBGR8888
        0x16 => (0x4834_4241, 8), // RGBA_F16 -> DRM_FORMAT_ABGR16161616F
        // Software decoders write YUV 4:2:0 into this buffer. The stride in
        // `PresentShm` is a *byte* stride, so these formats must not be scaled
        // by an RGB bytes-per-pixel value.
        0x3231_5659 => (0x3231_5659, 1), // YV12 -> DRM_FORMAT_YVU420
        0x23 => (0x3231_564e, 1),        // YCbCr_420_888 -> NV12
        0x11 | 0x21 => (0x3231_564e, 1), // NV21 / YCrCb_420_SP
        _ => (0x3432_4241, 4),
    }
}

fn video_origin() -> (i32, i32) {
    let read = |name: &str| -> i32 {
        std::env::var(name)
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
    };
    (read("PENGUDROID_VIDEO_X"), read("PENGUDROID_VIDEO_Y"))
}

/// Layer IPC stays on the consumer thread, including layout replacement and
/// final destruction. Decoder buffer size is independent of this layout.
#[derive(Default)]
struct VideoLayer {
    id: u32,
    placement: Option<VideoPlacement>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VideoPlacement {
    Legacy { x: i32, y: i32, width: u32, height: u32 },
    View { parent: u32, control: u32, layout: SurfaceViewLayout },
}

impl VideoPlacement {
    fn resolve(parent: Option<u32>, view: Option<(u32, SurfaceViewLayout)>,
               size: (u32, u32), origin: (i32, i32)) -> Self {
        if let (Some(parent), Some((control, layout))) = (parent, view) {
            let [x, y, right, bottom] = layout.rect;
            if right > x && bottom > y {
                return Self::View { parent, control, layout };
            }
        }
        Self::Legacy { x: origin.0, y: origin.1, width: size.0, height: size.1 }
    }

    fn request(self) -> pengudroid_proto::Message {
        use pengudroid_proto::Message;
        match self {
            Self::View { parent, control, layout } => Message::CreateSurfaceView {
                parent, control, layout,
            },
            Self::Legacy { x, y, width, height } => Message::CreateSubsurface {
                parent_pid: std::process::id() as i32,
                x, y, width, height, native_window: 0,
            },
        }
    }
}

impl VideoLayer {
    fn retire(&mut self, conn: &pengudroid_socket::Connection) -> Result<(), String> {
        use pengudroid_proto::Message;
        if self.id == 0 {
            return Ok(());
        }
        conn.send_message(
            &Message::DestroySurface {
                surface_id: self.id,
            },
            &[],
        )
        .map_err(|e| e.to_string())?;
        match conn.recv_message().map_err(|e| e.to_string())?.0 {
            Message::Ack => {
                self.id = 0;
                Ok(())
            }
            reply => Err(format!("DestroySurface: {reply:?}")),
        }
    }

    /// A drag can move a paused video: drive geometry independently of
    /// decoder frames. Keep the same layer and texture across each update.
    fn sync_rect(&mut self, conn: &pengudroid_socket::Connection, surface: usize) -> Result<(), String> {
        use pengudroid_proto::Message;
        let Some(VideoPlacement::View { control, ref mut layout, .. }) = self.placement else {
            return Ok(());
        };
        let Some(rect) = crate::binder::surface_control::video_rect(surface, control) else {
            return Ok(());
        };
        if self.id == 0 || rect == layout.rect {
            return Ok(());
        }
        let [x, y, right, bottom] = rect;
        if rect != [0; 4] && (!(1..=32768).contains(&right.saturating_sub(x))
            || !(1..=32768).contains(&bottom.saturating_sub(y))) {
            return Ok(());
        }
        conn.send_message(&Message::SetSurfaceViewRect { surface_id: self.id, rect }, &[])
            .map_err(|e| e.to_string())?;
        match conn.recv_message().map_err(|e| e.to_string())?.0 {
            Message::Ack => {
                layout.rect = rect;
                if std::env::var_os("PENGUDROID_TRACE_SURFACE_GRAPH").is_some() {
                    eprintln!("[blast] video move surface={} control={control} rect={rect:?}", self.id);
                }
                Ok(())
            }
            reply => Err(format!("SetSurfaceViewRect: {reply:?}")),
        }
    }

    fn ensure(
        &mut self,
        conn: &pengudroid_socket::Connection,
        placement: VideoPlacement,
    ) -> Result<(), String> {
        use pengudroid_proto::Message;
        if self.id != 0 {
            // sync_rect owns the live destination. The initial layout can
            // differ for every single frame of an animation.
            if let (Some(VideoPlacement::View { parent, control, layout }),
                    VideoPlacement::View { parent: p, control: c, layout: l }) =
                (self.placement, placement)
            {
                if parent == p && control == c && layout.window_root == l.window_root
                    && layout.sub_layer == l.sub_layer {
                    return Ok(());
                }
            } else if self.placement == Some(placement) {
                return Ok(());
            }
        }
        self.retire(conn)?;
        conn.send_message(&placement.request(), &[])
            .map_err(|e| e.to_string())?;
        match conn.recv_message().map_err(|e| e.to_string())?.0 {
            Message::SubsurfaceCreated { surface_id } => {
                self.id = surface_id;
                self.placement = Some(placement);
                eprintln!("[blast] video surface {surface_id} {placement:?}");
                Ok(())
            }
            reply => Err(format!("CreateSubsurface: {reply:?}")),
        }
    }
}

struct ConsumerDoneGuard(*const Blast);
impl Drop for ConsumerDoneGuard {
    fn drop(&mut self) {
        unsafe { &*self.0 }
            .consumer_done
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

/// Start the thread that drains the queue and presents to the daemon.
unsafe fn start_consumer(blast: *mut Blast) {
    let addr = blast as usize;
    if std::thread::Builder::new()
        .name("pengudroid-video".into())
        .spawn(move || consumer_loop(addr))
        .is_err()
    {
        (*blast)
            .consumer_done
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

mod yv12;

fn new_item(gui: &Gui) -> Vec<u64> {
    let mut item = vec![0u64; 512];
    unsafe { (gui.item_ctor)(item.as_mut_ptr().cast()) };
    item
}

fn release_item(gui: &Gui, blast: &Blast, item: &mut [u64]) {
    let item_ptr = item.as_mut_ptr().cast();
    // Let libgui read mSlot from its own BufferItem; there is no Rust slot
    // offset to maintain. Call after the snapshot ACK or after the renderer
    // has finished sampling a gralloc lease. An empty sp<Fence> is
    // not Fence::NO_FENCE: pass the real static to addReleaseFenceLocked.
    // sp<Fence> is one pointer in Android 17. Pass its address opaquely;
    // do not form a two-word Rust reference over the guest's static.
    let no_fence = if gui.no_fence == 0 {
        EMPTY_SP.as_ptr() as *const c_void
    } else {
        gui.no_fence as *const c_void
    };
    unsafe {
        let mut unused = UnusedOptional::empty();
        (gui.release)(blast.item_consumer, item_ptr, no_fence, &mut unused)
    };
}

fn consumer_loop(addr: usize) {
    use pengudroid_proto::{default_socket_path, Message, Role, PROTO_VERSION};
    use pengudroid_socket::Connection;

    let trace = std::env::var_os("PENGUDROID_TRACE_VIDEO").is_some();
    let blast = unsafe { &*(addr as *const Blast) };
    let _done = ConsumerDoneGuard(blast);
    let Some(gui) = gui() else { return };

    // The daemon may not be up yet when the first `SurfaceView` appears; retry
    // for a while rather than giving up on the first refusal.
    let mut conn = None;
    for _ in 0..50 {
        if blast.stopped.load(std::sync::atomic::Ordering::Acquire) {
            if trace {
                eprintln!("[blast] video: consumer stopped");
            }
            return;
        }
        if let Ok(c) = Connection::connect_endpoint(&default_socket_path()) {
            let hello = Message::Hello {
                version: PROTO_VERSION,
                role: Role::Guest,
                pid: std::process::id() as i32,
            };
            if c.send_message(&hello, &[]).is_ok() {
                if let Ok((Message::Welcome { version, .. }, _)) = c.recv_message() {
                    if version != PROTO_VERSION {
                        eprintln!("[blast] video: daemon protocol v{version} != v{PROTO_VERSION}; restart matching daemon before presenting crops");
                        return;
                    }
                    conn = Some(c);
                    break;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let Some(conn) = conn else {
        eprintln!("[blast] video: daemon unavailable; frames will be dropped");
        return;
    };

    // Opaque BufferItem storage, constructed once and assigned by libgui.
    // This existing 4 KiB capacity also needs target-build sizeof validation.
    let mut item = new_item(gui);
    let mut videos = yv12::Queue::default();
    if trace {
        let vtable = unsafe { *(blast.item_consumer as *const usize) };
        eprintln!(
            "[blast] video: consumer thread sees item_consumer={:#x} vtable={vtable:#x}",
            blast.item_consumer as usize
        );
    }

    let origin = video_origin();
    // Only the Qt host can compose a SurfaceView relative to a ViewRoot.
    // Keep explicit diagnostic coordinates and the direct Wayland path.
    let parent = if std::env::var_os("PENGUDROID_QT_HOST").is_some()
        && std::env::var_os("PENGUDROID_VIDEO_X").is_none()
        && std::env::var_os("PENGUDROID_VIDEO_Y").is_none()
    {
        std::env::var("PENGUDROID_SURFACE_ID").ok()
            .and_then(|s| s.parse::<u32>().ok()).filter(|&id| id != 0)
    } else {
        None
    };
    let mut layer = VideoLayer::default();
    let mut announced = false;
    let mut presented = 0u64;
    let mut reported_rejection = false;

    while !blast.stopped.load(std::sync::atomic::Ordering::Acquire) {
        if let Err(e) = layer.sync_rect(&conn, blast.surface as usize) {
            eprintln!("[blast] video: position update failed: {e}");
            break;
        }
        if !videos.ready(gui, blast, &conn) {
            std::thread::sleep(std::time::Duration::from_millis(2));
            continue;
        }
        let item_ptr = item.as_mut_ptr().cast();
        let rc = unsafe {
            let mut unused = UnusedOptional::empty();
            (gui.acquire)(blast.item_consumer, item_ptr, 0, true, &mut unused)
        };
        if rc != 0 {
            // `NO_BUFFER_AVAILABLE`/`TIMED_OUT` — nothing queued yet.
            std::thread::sleep(std::time::Duration::from_millis(5));
            continue;
        }
        // Crop belongs to this submission, not to the allocation/slot. Copy it
        // anew after every acquire, even when GraphicBuffer storage is reused.
        let (gb, crop) = unsafe { buffer_item_metadata(item_ptr) };
        let mut transport_failed = false;

        if !gb.is_null() {
            let handle =
                unsafe { crate::ahardwarebuffer::graphicbuffer_handle(gb, gui.get_native_buffer) };
            let gralloc = if handle.is_null() {
                unsafe { (gui.get_native_buffer)(gb).as_ref() }
                    .filter(|b| b.common.magic == crate::ahardwarebuffer::NATIVE_BUFFER_MAGIC
                        && b.format == 0x3231_5659 && crate::gralloc_buffer::owns(b.handle.cast()))
                    .map(|b| b.handle.cast())
            } else {
                None
            };
            if handle.is_null() && gralloc.is_none() {
                release_item(gui, blast, &mut item);
                continue;
            }
            let display = blast
                .display_size
                .load(std::sync::atomic::Ordering::Acquire);
            let layout = (((display >> 32) as u32).max(1), (display as u32).max(1));
            let view = parent.and_then(|_| {
                crate::binder::surface_control::view_layout(blast.surface as usize)
            });
            let placement = VideoPlacement::resolve(parent, view, layout, origin);
            let surface_id = match layer.ensure(&conn, placement) {
                Ok(()) => layer.id,
                Err(e) => {
                    eprintln!("[blast] video: layer setup failed: {e}");
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    0
                }
            };
            blast
                .video_surface
                .store(surface_id, std::sync::atomic::Ordering::Release);

            if let Some(native) = gralloc {
                if surface_id != 0 {
                    match videos.present(gui, &mut item, &conn, &layer, native, crop) {
                        Ok(true) => continue, // Retained until Qt releases the lease.
                        Ok(false) => {}
                        Err(e) => eprintln!("[blast] video: gralloc frame failed: {e}"),
                    }
                }
            } else {
                let h = unsafe { &*handle };
                if h.num_fds >= 1 {
                    let fd = h.data[0];
                    let stride = h.data[1].max(1) as u32;
                    let format = h.data[2];
                    let width = h.data[3].max(1) as u32;
                    let height = h.data[4].max(1) as u32;
                    let crop = producer_crop(crop, width, height);
                    let (_fourcc, bpp) = fourcc_for(format);

                    // A block the hooked AVC component tagged holds no pixels:
                    // it names a frame the daemon decoded on the GPU.
                    let hardware = if surface_id != 0 {
                        crate::avc_hw::present_tagged(fd, surface_id)
                    } else {
                        None
                    };
                    if let Some(result) = hardware {
                        match result {
                            Ok(()) => {
                                presented += 1;
                                if !announced {
                                    announced = true;
                                    eprintln!("[blast] video: first hardware frame submitted (layer {surface_id})");
                                } else if trace && presented % 30 == 0 {
                                    eprintln!("[blast] video: {presented} frames");
                                }
                            }
                            Err(e) => {
                                if trace {
                                    eprintln!("[blast] video: hardware frame not shown: {e}");
                                }
                            }
                        }
                    } else if surface_id != 0 && crop.dimensions(width, height).is_err() {
                        if !reported_rejection || trace {
                            eprintln!("[blast] rejecting invalid software buffer crop {crop:?} for allocation {width}x{height}");
                        }
                        reported_rejection = true;
                    } else if surface_id != 0 {
                        // Our GraphicBuffer allocator returns a CPU memfd, not
                        // a DMA_BUF fd. Importing it through linux-dmabuf kills
                        // the compositor connection. Snapshot via wl_shm instead.
                        let msg = Message::PresentShm {
                            surface_id,
                            width,
                            height,
                            stride: stride * bpp,
                            format: format as u32,
                            native_window: 0,
                            alloc_id: 0,
                            presenter_serial: 0,
                            crop,
                        };
                        match conn
                            .send_message(&msg, &[fd])
                            .and_then(|_| conn.recv_message())
                        {
                            Ok((Message::Ack, _)) => {
                                presented += 1;
                                reported_rejection = false;
                                if let Ok(prefix) = std::env::var("PENGUDROID_DUMP_VIDEO") {
                                    let every: u64 = std::env::var("PENGUDROID_DUMP_VIDEO_EVERY")
                                        .ok()
                                        .and_then(|v| v.trim().parse().ok())
                                        .unwrap_or(30);
                                    if presented % every == 0 || presented == 1 {
                                        unsafe {
                                            dump_rgb565(
                                                &prefix, fd, width, height, stride, format,
                                                presented,
                                            )
                                        };
                                    }
                                }
                                if !announced {
                                    announced = true;
                                    eprintln!(
                                        "[blast] video: first software frame submitted ({width}x{height} format={format} crop={crop:?})"
                                    );
                                } else if trace && presented % 30 == 0 {
                                    eprintln!("[blast] video: {presented} frames");
                                }
                            }
                            Ok((Message::Error { message, .. }, _)) => {
                                // A rejected frame has not destroyed its layer.
                                // Losing the id here leaked a new subsurface on
                                // every bad buffer until the app was stopped.
                                if !reported_rejection || trace {
                                    eprintln!("[blast] video: present rejected: {message}");
                                }
                                reported_rejection = true;
                            }
                            Err(e) => {
                                eprintln!("[blast] video: present failed: {e}");
                                transport_failed = true;
                            }
                            Ok(_) => {}
                        }
                    }
                }
            }
        }

        release_item(gui, blast, &mut item);
        if transport_failed {
            break;
        }
    }
    if let Err(e) = layer.retire(&conn) {
        eprintln!("[blast] video: layer cleanup failed: {e}");
    }
    blast
        .video_surface
        .store(0, std::sync::atomic::Ordering::Release);
    videos.finish(gui, blast);
    unsafe { (gui.item_dtor)(item.as_mut_ptr().cast()) };
    if trace {
        eprintln!("[blast] video: consumer stopped");
    }
}

/// Write one queued video buffer as a binary PPM (P6).
///
/// This is the honest check that the frames are real: the daemon composites the
/// subsurface, but a screenshot needs a compositor-specific tool, while the
/// buffer itself is a plain memfd we can read.
unsafe fn dump_rgb565(
    prefix: &str,
    fd: i32,
    width: u32,
    height: u32,
    stride: u32,
    format: i32,
    index: u64,
) {
    let bpp: usize = match format {
        4 => 2,
        1 | 2 | 5 | 0x22 => 4,
        // The compositor converts YUV for display; this debug dump writes RGB
        // PPMs and must not interpret a planar frame as packed pixels.
        0x3231_5659 | 0x23 | 0x11 | 0x21 => {
            eprintln!("[blast] video: skipping RGB dump of YUV format {format:#x}");
            return;
        }
        _ => 4,
    };
    let size = stride as usize * height as usize * bpp;
    let mut raw = vec![0u8; size];
    let dup = libc::dup(fd);
    if dup < 0 {
        return;
    }
    let mut got = 0usize;
    while got < size {
        let n = libc::pread(
            dup,
            raw[got..].as_mut_ptr() as *mut c_void,
            size - got,
            got as libc::off_t,
        );
        if n <= 0 {
            break;
        }
        got += n as usize;
    }
    libc::close(dup);
    if got < size {
        return;
    }
    let mut out = Vec::with_capacity(size / bpp * 3 + 32);
    out.extend_from_slice(format!("P6\n{width} {height}\n255\n").as_bytes());
    for y in 0..height as usize {
        for x in 0..width as usize {
            let o = y * stride as usize * bpp + x * bpp;
            if format == 4 {
                let v = u16::from_le_bytes([raw[o], raw[o + 1]]);
                let r = ((v >> 11) & 0x1f) as u8;
                let g = ((v >> 5) & 0x3f) as u8;
                let b = (v & 0x1f) as u8;
                out.push((r << 3) | (r >> 2));
                out.push((g << 2) | (g >> 4));
                out.push((b << 3) | (b >> 2));
            } else {
                out.push(raw[o]);
                out.push(raw[o + 1]);
                out.push(raw[o + 2]);
            }
        }
    }
    let path = format!("{prefix}-{index}.ppm");
    if std::fs::write(&path, out).is_ok() {
        eprintln!("[blast] video: wrote {path}");
    }
}

/// An empty `sp<Fence>`: `releaseBuffer` accepts it and treats it as "no fence".
static EMPTY_SP: [usize; 2] = [0, 0];

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

/// The `class → method → implementation` entries this module owns.
pub(crate) fn override_for(class: &str, method: &str) -> Option<*mut c_void> {
    if class != "android/graphics/BLASTBufferQueue" {
        return None;
    }
    let f: *mut c_void = match method {
        "nativeCreate" => native_create as *mut _,
        "nativeGetSurface" => native_get_surface as *mut _,
        "nativeUpdate" => native_update as *mut _,
        "nativeDestroy" => native_destroy as *mut _,
        "nativeGetLastAcquiredFrameNum" => native_zero as *mut _,
        "nativeIsSameSurfaceControl" => native_zero as *mut _,
        _ => native_noop as *mut _,
    };
    Some(f)
}

/// Whether this module hosts `class`.
pub(crate) fn hosts(class: &str) -> bool {
    class == "android/graphics/BLASTBufferQueue"
}

// `register_android_graphics_BLASTBufferQueue` lives *inside*
// `libandroid_runtime`, and `RegisterMethodsOrDie` is statically linked into it,
// so neither call goes through the PLT and the `registerNativeMethods` hook in
// [`crate::audiotrack`] never sees this class. The host therefore registers it
// itself: the CLI skips the real `register_android_graphics_BLASTBufferQueue`
// and calls this instead.
//
// The signatures are read back from the class with reflection rather than
// hard-coded, because `RegisterNatives` rejects the whole table on a single
// mismatch and the exact strings differ between releases.

const SLOT_CALL_OBJECT_METHOD_A: usize = 36;
const SLOT_GET_ARRAY_LENGTH: usize = 171;
const SLOT_GET_OBJECT_ARRAY_ELEMENT: usize = 173;
const SLOT_GET_STRING_UTF_CHARS: usize = 169;
const SLOT_RELEASE_STRING_UTF_CHARS: usize = 170;
const SLOT_REGISTER_NATIVES: usize = 215;

unsafe fn jni_call_object(
    env: *mut c_void,
    obj: *mut c_void,
    method: *mut c_void,
    args: &[JValue],
) -> *mut c_void {
    let f: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const JValue,
    ) -> *mut c_void = std::mem::transmute(jni_slot(env, SLOT_CALL_OBJECT_METHOD_A));
    f(env, obj, method, args.as_ptr())
}

unsafe fn jni_array_length(env: *mut c_void, array: *mut c_void) -> i32 {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32 =
        std::mem::transmute(jni_slot(env, SLOT_GET_ARRAY_LENGTH));
    f(env, array)
}

unsafe fn jni_array_get(env: *mut c_void, array: *mut c_void, index: i32) -> *mut c_void {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, i32) -> *mut c_void =
        std::mem::transmute(jni_slot(env, SLOT_GET_OBJECT_ARRAY_ELEMENT));
    f(env, array, index)
}

unsafe fn jni_string(env: *mut c_void, s: *mut c_void) -> String {
    if s.is_null() {
        return String::new();
    }
    let get: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut u8) -> *const c_char =
        std::mem::transmute(jni_slot(env, SLOT_GET_STRING_UTF_CHARS));
    let release: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char) =
        std::mem::transmute(jni_slot(env, SLOT_RELEASE_STRING_UTF_CHARS));
    let mut is_copy: u8 = 0;
    let p = get(env, s, &mut is_copy);
    if p.is_null() {
        return String::new();
    }
    let out = CStr::from_ptr(p).to_string_lossy().into_owned();
    release(env, s, p);
    out
}

/// JNI type descriptor for a `java.lang.Class` name.
fn descriptor(name: &str) -> String {
    match name {
        "void" => "V".into(),
        "boolean" => "Z".into(),
        "byte" => "B".into(),
        "char" => "C".into(),
        "short" => "S".into(),
        "int" => "I".into(),
        "long" => "J".into(),
        "float" => "F".into(),
        "double" => "D".into(),
        other if other.starts_with('[') => other.replace('.', "/"),
        other => format!("L{};", other.replace('.', "/")),
    }
}

/// Register this module's natives for `android.graphics.BLASTBufferQueue`.
///
/// # Safety
/// `env` must be a valid `JNIEnv*` for the current thread.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_register_blast_buffer_queue(env: *mut c_void) -> i32 {
    let class = jni_find_class(env, c"android/graphics/BLASTBufferQueue");
    if class.is_null() {
        eprintln!("[blast] android/graphics/BLASTBufferQueue not found");
        return -1;
    }
    let class_cls = jni_find_class(env, c"java/lang/Class");
    let method_cls = jni_find_class(env, c"java/lang/reflect/Method");
    if class_cls.is_null() || method_cls.is_null() {
        return -1;
    }
    let get_declared = jni_get_method_id(
        env,
        class_cls,
        c"getDeclaredMethods",
        c"()[Ljava/lang/reflect/Method;",
    );
    let get_name = jni_get_method_id(env, method_cls, c"getName", c"()Ljava/lang/String;");
    let get_params = jni_get_method_id(
        env,
        method_cls,
        c"getParameterTypes",
        c"()[Ljava/lang/Class;",
    );
    let get_return = jni_get_method_id(env, method_cls, c"getReturnType", c"()Ljava/lang/Class;");
    let class_get_name = jni_get_method_id(env, class_cls, c"getName", c"()Ljava/lang/String;");
    if get_declared.is_null()
        || get_name.is_null()
        || get_params.is_null()
        || get_return.is_null()
        || class_get_name.is_null()
    {
        return -1;
    }
    let methods = jni_call_object(env, class, get_declared, &[]);
    if methods.is_null() {
        return -1;
    }

    // `RegisterNatives` keeps the pointers, so the strings must outlive the call.
    let mut names: Vec<std::ffi::CString> = Vec::new();
    let mut sigs: Vec<std::ffi::CString> = Vec::new();
    let mut table: Vec<NativeMethod> = Vec::new();
    for i in 0..jni_array_length(env, methods) {
        let m = jni_array_get(env, methods, i);
        if m.is_null() {
            continue;
        }
        let name = jni_string(env, jni_call_object(env, m, get_name, &[]));
        if !name.starts_with("native") {
            continue;
        }
        let Some(fn_ptr) = override_for("android/graphics/BLASTBufferQueue", &name) else {
            continue;
        };
        let mut sig = String::from("(");
        let params = jni_call_object(env, m, get_params, &[]);
        if !params.is_null() {
            for j in 0..jni_array_length(env, params) {
                let p = jni_array_get(env, params, j);
                let pname = jni_string(env, jni_call_object(env, p, class_get_name, &[]));
                sig.push_str(&descriptor(&pname));
            }
        }
        sig.push(')');
        let ret = jni_call_object(env, m, get_return, &[]);
        let rname = jni_string(env, jni_call_object(env, ret, class_get_name, &[]));
        sig.push_str(&descriptor(&rname));

        let Ok(cname) = std::ffi::CString::new(name.clone()) else {
            continue;
        };
        let Ok(csig) = std::ffi::CString::new(sig.clone()) else {
            continue;
        };
        names.push(cname);
        sigs.push(csig);
        table.push(NativeMethod {
            name: names.last().unwrap().as_ptr(),
            signature: sigs.last().unwrap().as_ptr(),
            fn_ptr,
        });
        eprintln!("[blast] hosting {name}{sig}");
    }
    if table.is_empty() {
        eprintln!("[blast] no natives to host");
        return -1;
    }
    let register: unsafe extern "C" fn(*mut c_void, *mut c_void, *const NativeMethod, i32) -> i32 =
        std::mem::transmute(jni_slot(env, SLOT_REGISTER_NATIVES));
    let rc = register(env, class, table.as_ptr(), table.len() as i32);
    eprintln!("[blast] registered {} native(s) (rc={rc})", table.len());
    rc
}

/// Override `android.view.Surface.nativeGetFromBlastBufferQueue`.
///
/// The real table is registered by `register_android_view_Surface` (which the
/// CLI still calls, because every other `Surface` native is needed); this runs
/// afterwards and replaces the single entry. `RegisterNatives` accepts a
/// partial table and overwrites existing entries, so nothing else is touched.
///
/// # Safety
/// `env` must be a valid `JNIEnv*` for the current thread.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_register_surface_overrides(env: *mut c_void) -> i32 {
    let class = jni_find_class(env, c"android/view/Surface");
    if class.is_null() {
        eprintln!("[blast] android/view/Surface not found");
        return -1;
    }
    let table = [
        NativeMethod {
            name: c"nativeGetFromBlastBufferQueue".as_ptr(),
            signature: c"(JJ)J".as_ptr(),
            fn_ptr: surface_from_blast as *mut c_void,
        },
        NativeMethod {
            name: c"nativeRelease".as_ptr(),
            signature: c"(J)V".as_ptr(),
            fn_ptr: surface_native_release as *mut c_void,
        },
    ];
    let register: unsafe extern "C" fn(*mut c_void, *mut c_void, *const NativeMethod, i32) -> i32 =
        std::mem::transmute(jni_slot(env, SLOT_REGISTER_NATIVES));
    let rc = register(env, class, table.as_ptr(), table.len() as i32);
    eprintln!("[blast] hosted Surface.nativeGetFromBlastBufferQueue (rc={rc})");
    rc
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengudroid_proto::Message;
    use pengudroid_socket::Connection;
    use std::os::unix::net::UnixStream;

    fn pair() -> (Connection, Connection) {
        let (a, b) = UnixStream::pair().unwrap();
        let (a, b) = (Connection::from_stream(a), Connection::from_stream(b));
        a.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        b.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        (a, b)
    }

    #[test]
    fn buffer_item_prefix_matches_the_pinned_lp64_metadata_contract() {
        use std::mem::{align_of, offset_of, size_of};
        assert_eq!(offset_of!(BufferItemPrefix, graphic_buffer), 0);
        assert_eq!(offset_of!(BufferItemPrefix, _fence), 8);
        assert_eq!(offset_of!(BufferItemPrefix, _fence_time), 16);
        assert_eq!(offset_of!(BufferItemPrefix, crop), 32);
        assert_eq!(size_of::<BufferItemPrefix>(), 48);
        assert_eq!(align_of::<BufferItemPrefix>(), 8);
        assert_eq!(
            [
                offset_of!(BufferCrop, left),
                offset_of!(BufferCrop, top),
                offset_of!(BufferCrop, right),
                offset_of!(BufferCrop, bottom)
            ],
            [0, 4, 8, 12]
        );
    }

    #[test]
    fn no_producer_crop_uses_buffer_width_but_not_stride_or_view_width() {
        let full = BufferCrop::full(720, 1280);
        assert_eq!(producer_crop(BufferCrop::full(0, 0), 720, 1280), full);
        for crop in [BufferCrop::full(426, 240), BufferCrop::full(0, 240), BufferCrop::full(-1, -1)] {
            assert_eq!(producer_crop(crop, 512, 240), crop);
        }
    }

    #[test]
    fn acquired_metadata_copies_each_frames_crop_without_caching_or_clamping() {
        let mut item = BufferItemPrefix {
            graphic_buffer: 0x1234usize as *mut c_void,
            _fence: std::ptr::null_mut(),
            _fence_time: [0; 2],
            crop: BufferCrop::full(426, 240),
        };
        let (gb, crop) = unsafe { buffer_item_metadata((&item as *const BufferItemPrefix).cast()) };
        assert_eq!(gb, item.graphic_buffer);
        assert_eq!(crop, BufferCrop::full(426, 240));
        item.crop = BufferCrop {
            left: 3,
            top: 5,
            right: 129,
            bottom: 117,
        };
        let (next_gb, next_crop) =
            unsafe { buffer_item_metadata((&item as *const BufferItemPrefix).cast()) };
        assert_eq!(next_gb, gb);
        assert_eq!(next_crop, item.crop);
        assert_ne!(next_crop, crop);
        item.crop.left = -1;
        let (_, invalid) =
            unsafe { buffer_item_metadata((&item as *const BufferItemPrefix).cast()) };
        assert_eq!(
            invalid.left, -1,
            "invalid crops must reach validation, not become full-frame"
        );
    }

    /// API-37 `libgui` reads the engaged flag of
    /// `optional<function<void(const sp<GraphicBuffer>&)>>` at byte 0x30. The
    /// struct must be at least that large, all-zero, and 8-byte aligned.
    #[test]
    fn unused_optional_covers_the_api37_engaged_flag() {
        assert!(std::mem::size_of::<UnusedOptional>() >= 0x31);
        assert_eq!(std::mem::align_of::<UnusedOptional>(), 8);
        let empty = UnusedOptional::empty();
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &empty as *const UnusedOptional as *const u8,
                std::mem::size_of::<UnusedOptional>(),
            )
        };
        assert!(bytes.iter().all(|&b| b == 0));
    }

    #[test]
    fn video_uses_owning_windows_rect_not_buffer_size_or_first_swap_order() {
        let layout = SurfaceViewLayout {
            sub_layer: -2,
            rect: [0, 270, 1080, 2190],
            window_root: 73,
        };
        let view = Some((74, layout));
        let resolve = |size| VideoPlacement::resolve(Some(1), view, size, (0, 0));
        assert_eq!(resolve((720, 1280)), resolve((1080, 1920)));
        assert_eq!(
            resolve((720, 1280)).request(),
            Message::CreateSurfaceView { parent: 1, control: 74, layout }
        );
        let moved = SurfaceViewLayout { rect: [0, 0, 1080, 1920], ..layout };
        assert_ne!(
            resolve((720, 1280)),
            VideoPlacement::resolve(Some(1), Some((74, moved)), (720, 1280), (0, 0))
        );
        assert_eq!(
            VideoPlacement::resolve(None, view, (720, 1280), (1, 2)),
            VideoPlacement::Legacy { x: 1, y: 2, width: 720, height: 1280 }
        );
    }

    #[test]
    fn paused_video_moves_and_scales_without_replacing_its_texture() {
        use crate::binder::surface_control as scene;
        let (client, server) = pair();
        let surface = 0x34aa_6700;
        let control = 9003;
        let layout = SurfaceViewLayout {
            sub_layer: -2,
            rect: [0, 270, 1080, 2190],
            window_root: 73,
        };
        scene::attach_surface(surface, control);
        scene::set_view_layout(surface, layout);
        let placement = VideoPlacement::View { parent: 1, control, layout };
        let rects = [[80, 650, 1000, 2285], [0; 4], layout.rect];
        let peer = std::thread::spawn(move || {
            for rect in rects {
                assert_eq!(
                    server.recv_message().unwrap().0,
                    Message::SetSurfaceViewRect { surface_id: 7, rect }
                );
                server.send_message(&Message::Ack, &[]).unwrap();
            }
        });
        let mut layer = VideoLayer { id: 7, placement: Some(placement) };
        for [l, t, r, b] in rects {
            scene::__pengudroid_report_surface_position(
                std::ptr::null_mut(), std::ptr::null_mut(), control, l, t, r, b,
            );
            layer.sync_rect(&client, surface).unwrap();
            // The decoder may be idle, or submit the next frame using the
            // original layout. Neither may undo the render transform.
            layer.sync_rect(&client, surface).unwrap();
            layer.ensure(&client, placement).unwrap();
            assert_eq!(layer.id, 7);
        }
        scene::detach_surface(surface, control);
        peer.join().unwrap();
    }

    #[test]
    fn layout_change_retires_old_layer_before_creating_replacement() {
        let (client, server) = pair();
        let peer = std::thread::spawn(move || {
            for (expected, response) in [
                (
                    Message::CreateSubsurface {
                        parent_pid: std::process::id() as i32,
                        x: 3,
                        y: 4,
                        width: 720,
                        height: 405,
                        native_window: 0,
                    },
                    Message::SubsurfaceCreated { surface_id: 10 },
                ),
                (Message::DestroySurface { surface_id: 10 }, Message::Ack),
                (
                    Message::CreateSubsurface {
                        parent_pid: std::process::id() as i32,
                        x: 3,
                        y: 4,
                        width: 1280,
                        height: 720,
                        native_window: 0,
                    },
                    Message::SubsurfaceCreated { surface_id: 11 },
                ),
                (Message::DestroySurface { surface_id: 11 }, Message::Ack),
            ] {
                assert_eq!(server.recv_message().unwrap().0, expected);
                server.send_message(&response, &[]).unwrap();
            }
        });
        let mut layer = VideoLayer::default();
        let placement = |size| VideoPlacement::resolve(None, None, size, (3, 4));
        layer.ensure(&client, placement((720, 405))).unwrap();
        // Ordinary video frames must reuse their layer, with no IPC here.
        layer.ensure(&client, placement((720, 405))).unwrap();
        layer.ensure(&client, placement((1280, 720))).unwrap();
        assert_eq!(layer.id, 11);
        layer.retire(&client).unwrap();
        layer.retire(&client).unwrap();
        peer.join().unwrap();
        assert_eq!(layer.id, 0);
    }

    #[test]
    fn refused_replacement_does_not_reuse_retired_surface() {
        let (client, server) = pair();
        let peer = std::thread::spawn(move || {
            assert_eq!(
                server.recv_message().unwrap().0,
                Message::DestroySurface { surface_id: 9 }
            );
            server.send_message(&Message::Ack, &[]).unwrap();
            for response in [
                Message::Error {
                    code: -2,
                    message: "no window yet".into(),
                },
                Message::SubsurfaceCreated { surface_id: 12 },
            ] {
                assert!(matches!(
                    server.recv_message().unwrap().0,
                    Message::CreateSubsurface {
                        width: 1280,
                        height: 720,
                        ..
                    }
                ));
                server.send_message(&response, &[]).unwrap();
            }
        });
        let mut layer = VideoLayer {
            id: 9,
            placement: Some(VideoPlacement::resolve(None, None, (720, 405), (0, 0))),
        };
        let next = VideoPlacement::resolve(None, None, (1280, 720), (0, 0));
        assert!(layer.ensure(&client, next).is_err());
        assert_eq!(layer.id, 0);
        layer.ensure(&client, next).unwrap();
        assert_eq!(layer.id, 12);
        peer.join().unwrap();
    }

    #[test]
    fn native_destroy_stops_registered_queue_and_rejects_surface_handout() {
        let blast = Box::leak(Box::new(Blast {
            producer: [0; 2],
            consumer: [0; 2],
            item_consumer: std::ptr::null_mut(),
            surface: std::ptr::null_mut(),
            bbq: 0x1234usize as *mut c_void,
            java_state: Mutex::new(JavaState {
                java_surface: 0,
                width: 1,
                height: 1,
                format: 0,
            }),
            stopped: std::sync::atomic::AtomicBool::new(false),
            consumer_done: std::sync::atomic::AtomicBool::new(true),
            owned_refs: 0,
            surface_refs: std::sync::atomic::AtomicUsize::new(0),
            video_surface: std::sync::atomic::AtomicU32::new(0),
            layer_id: std::sync::atomic::AtomicU32::new(0),
            display_size: std::sync::atomic::AtomicU64::new(0),
            fds_at_create: std::sync::Mutex::new(Vec::new()),
        }));
        let ptr = blast.bbq as i64;
        BLASTS
            .lock()
            .unwrap()
            .push((ptr as usize, blast as *const Blast as usize));
        unsafe {
            assert!(std::ptr::eq(blast_at(ptr).unwrap(), blast));
            native_destroy(std::ptr::null_mut(), std::ptr::null_mut(), ptr);
            native_destroy(std::ptr::null_mut(), std::ptr::null_mut(), ptr);
            assert!(
                native_get_surface(std::ptr::null_mut(), std::ptr::null_mut(), ptr, 0).is_null()
            );
            assert_eq!(
                surface_from_blast(std::ptr::null_mut(), std::ptr::null_mut(), 0, ptr),
                0
            );
        }
        assert!(blast.stopped.load(std::sync::atomic::Ordering::Acquire));
        BLASTS
            .lock()
            .unwrap()
            .retain(|(native, _)| *native != ptr as usize);
        // Match production storage lifetime: readers may still hold a reference.
    }
}
