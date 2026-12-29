//! A minimal `/dev/binder` device emulation.
//!
//! Android's `libbinder` talks to the kernel binder driver through a character
//! device: `open("/dev/binder")`, `ioctl(BINDER_VERSION)`, an `mmap` of the
//! transfer area, then `ioctl(BINDER_WRITE_READ)` for every transaction.
//! PenguDroid does not mount binderfs and does not need the kernel driver: the
//! daemon already runs a userspace broker. This module makes the *device
//! surface* exist so `ProcessState::ProcessState` initialises, which is the
//! first thing `ActivityThread.main` needs.
//!
//! Current scope: the control ioctls succeed and transactions are refused with
//! `EINVAL`, which `libbinder` surfaces as a `RemoteException` instead of the
//! `LOG(FATAL)` that a missing `/dev/binder` produces. Wiring transactions to
//! the daemon's broker is the next step and happens here.
//!
//! The fd is a `memfd` so the `mmap` succeeds and no kernel driver is involved.

use std::ffi::CStr;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, Once, OnceLock};

use libc::{c_int, c_ulong, c_void};

use pengudroid_proto::{default_socket_path, InputKind, Message, Role, PROTO_VERSION};
use pengudroid_socket::Connection;

use crate::mediasession::Operation;

#[path = "binder/keystore2.rs"]
mod keystore2;
#[path = "binder/activity_resolve.rs"]
mod activity_resolve;
#[path = "binder/package_query.rs"]
mod package_query;
#[path = "binder/location_permission.rs"]
mod location_permission;
#[path = "binder/memory_info.rs"]
mod memory_info;
#[path = "binder/pending_broadcast.rs"]
mod pending_broadcast;
#[path = "binder/surface_control.rs"]
pub(crate) mod surface_control;

/// Protocol version `libbinder` expects from Android 10 onward.
const BINDER_CURRENT_PROTOCOL_VERSION: c_int = 8;

const BINDER_WRITE_READ: c_ulong = 0xC030_6201;
const BINDER_SET_MAX_THREADS: c_ulong = 0x4004_6205;
const BINDER_SET_CONTEXT_MGR: c_ulong = 0x4004_6207;
const BINDER_VERSION: c_ulong = 0xC004_6209;
const BINDER_THREAD_EXIT: c_ulong = 0x4004_6208;

/// Size of the mapping `libbinder` requests; a `memfd` longer than this is
/// enough (the mapping is never dereferenced by libbinder itself).
const MAP_SIZE: i64 = 1 << 20;

/// The single emulated device fd, or `-1`.
static BINDER_FD: AtomicI32 = AtomicI32::new(-1);

/// Address and length of the transfer area `libbinder` mapped for the device.
/// Replies have to be placed here: the receiver reads its parcels out of this
/// mapping and hands the pointer back in `BC_FREE_BUFFER`.
static TRANSFER: Mutex<TransferArea> = Mutex::new(TransferArea::new(0, 0));

/// Binder commands that appear on the write side.
///
/// These are the *ioctl-encoded* values (`_IOW('c', nr, size)`), which is what
/// libbinder actually writes: `0x4000_0000 | size << 16 | 'c' << 8 | nr`. The
/// plain `BC_*` numbers from `binder.h` never appear on the wire, and getting a
/// payload size wrong desynchronises the whole command stream.
const BC_TRANSACTION: u32 = 0x4040_6300;
const BC_REPLY: u32 = 0x4040_6301;
const BC_ACQUIRE_RESULT: u32 = 0x4004_6302;
const BC_FREE_BUFFER: u32 = 0x4008_6303;
const BC_INCREFS: u32 = 0x4004_6304;
const BC_ACQUIRE: u32 = 0x4004_6305;
const BC_RELEASE: u32 = 0x4004_6306;
const BC_DECREFS: u32 = 0x4004_6307;
const BC_INCREFS_DONE: u32 = 0x4010_6308;
const BC_ACQUIRE_DONE: u32 = 0x4010_6309;
const BC_ATTEMPT_ACQUIRE: u32 = 0x4008_630a;
const BC_REGISTER_LOOPER: u32 = 0x0000_630b;
const BC_ENTER_LOOPER: u32 = 0x0000_630c;
const BC_EXIT_LOOPER: u32 = 0x0000_630d;
const BC_REQUEST_DEATH_NOTIFICATION: u32 = 0x4010_630e;
const BC_CLEAR_DEATH_NOTIFICATION: u32 = 0x4010_630f;
const BC_DEAD_BINDER_DONE: u32 = 0x4008_6310;
/// `BC_TRANSACTION_SG` / `BC_REPLY_SG`: the transaction data plus a trailing
/// `binder_size_t buffers_size`. libbinder uses these for every transaction, so
/// missing them desynchronises the command stream.
const BC_TRANSACTION_SG: u32 = 0x4048_6311;
const BC_REPLY_SG: u32 = 0x4048_6312;

/// Binder commands that appear on the read side.
const BR_TRANSACTION_COMPLETE: u32 = 0x0000_7206;
const BR_REPLY: u32 = 0x8040_7203;
const BR_TRANSACTION: u32 = 0x8040_7202;
const BR_FAILED_REPLY: u32 = 0x0000_7211;

/// `flat_binder_object.type` for a reference to a binder *in this process*.
///
/// `B_PACK_CHARS('s', 'b', '*', 0x85)`. A client that passes its own binder
/// (the app handing `ApplicationThread` to the service manager) sends this, and
/// the `binder` union member is the local object's address.
const BINDER_TYPE_BINDER: u32 = 0x7362_2A85;

/// Codes still to probe, in order. Seeded from
/// `PENGUDROID_BINDER_PROBE_CODE` (a comma-separated list) when the app node is
/// first captured, so one run can try many AIDL code numbers and compare the
/// replies the app sends back.
static PROBE_CODES: std::sync::LazyLock<std::sync::Mutex<std::collections::VecDeque<u32>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::VecDeque::new()));

fn next_probe_code() -> Option<u32> {
    let mut q = PROBE_CODES.lock().unwrap_or_else(|e| e.into_inner());
    q.pop_front()
}

fn seed_probe_codes() {
    let Ok(raw) = std::env::var("PENGUDROID_BINDER_PROBE_CODE") else {
        return;
    };
    let mut q = PROBE_CODES.lock().unwrap_or_else(|e| e.into_inner());
    q.clear();
    for part in raw.split(',') {
        if let Ok(v) = part.trim().parse::<u32>() {
            q.push_back(v);
        }
    }
    // Default: `IBinder.INTERFACE_TRANSACTION`, which libbinder answers with the
    // interface descriptor - proof that a call reached the app.
    if q.is_empty() {
        q.push_back(0x5f4e_5446);
    }
}

///
/// libbinder flattens a local binder as `obj.binder = getWeakRefs()` and
/// `obj.cookie = this` (the `BBinder*`). An incoming transaction has to carry
/// both: `target.ptr` is the weakref type and `cookie` is the object.
static APP_THREAD_WEAK: AtomicU64 = AtomicU64::new(0);
static APP_THREAD_COOKIE: AtomicU64 = AtomicU64::new(0);
/// Set when a probe transaction should be delivered to `APP_THREAD_NODE`.
static APP_THREAD_PROBE: AtomicBool = AtomicBool::new(false);

/// `IWindow.resized` (AIDL code 2): the callback the window manager sends after
/// an asynchronous relayout.
const IWINDOW_RESIZED: u32 = 2;

/// `IBinder.INTERFACE_TRANSACTION`: answered by every `Binder` with its
/// descriptor, so it is the cheapest proof that a delivery reached a Java stub.
const IBINDER_INTERFACE_TRANSACTION: u32 = 0x5F4E_5446;

/// AIDL descriptor of the app's `IWindow`, which `IWindow.Stub.onTransact`
/// enforces as the parcel's interface token.
const IWINDOW_DESCRIPTOR: &str = "android.view.IWindow";

/// Body of `IWindow.resized` after the interface token, marshalled by the host
/// with the framework's own `Parcel` writers (`ClientWindowFrames` is a
/// framework detail and hand-rolling it shifts every following field).
static RESIZED_PAYLOAD: std::sync::LazyLock<std::sync::Mutex<Vec<u8>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

/// A transaction waiting to be delivered to a binder node owned by this process.
///
/// The kernel binder driver queues these itself; the userspace broker has to
/// keep them and hand them out on the next `BINDER_WRITE_READ` that has room.
struct PendingAppTransaction {
    weak: u64,
    cookie: u64,
    code: u32,
    flags: u32,
    parcel: Vec<u8>,
}

static APP_TX_QUEUE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::VecDeque<PendingAppTransaction>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::VecDeque::new()));

/// Transaction flag: no reply is expected.
const TF_ONE_WAY: u32 = 0x1;
/// The reply contains a transport `status_t`, not an AIDL exception parcel.
const TF_STATUS_CODE: u32 = 0x8;
/// `utils/Errors.h`: an unimplemented Binder transaction.
const UNKNOWN_TRANSACTION: i32 = -libc::EBADMSG;

/// Parcel data outlives ioctl and can even be passed to another thread. Never
/// recycle it by thread ID or on wraparound: only BC_FREE_BUFFER ends the loan.
struct TransferArea {
    base: usize,
    len: usize,
    // Address -> aligned size, including the object offsets.
    live: std::collections::BTreeMap<usize, usize>,
}

impl TransferArea {
    const fn new(base: usize, len: usize) -> Self {
        Self { base, len, live: std::collections::BTreeMap::new() }
    }

    fn reserve(&mut self, size: usize) -> Option<usize> {
        if self.base == 0 {
            return None;
        }
        // Even empty Parcels need a unique address to return to the driver.
        let size = size.max(8).checked_next_multiple_of(8)?;
        let mut start = self.base;
        for (&addr, &span) in &self.live {
            if addr - start >= size {
                break;
            }
            start = addr + span;
        }
        if start.checked_add(size)? > self.base.checked_add(self.len)? {
            return None;
        }
        self.live.insert(start, size);
        Some(start)
    }
}

/// Handles handed out to the guest for brokered services.
static SERVICE_HANDLES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::BTreeMap<String, u32>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));
static NEXT_HANDLE: AtomicU32 = AtomicU32::new(1);

/// `IBinder::PING_TRANSACTION` ("GNP_").
const PING_TRANSACTION: u32 = 0x5F50_4E47;
/// `IBinder::INTERFACE_TRANSACTION` ("FTN_").
const INTERFACE_TRANSACTION: u32 = 0x5F4E_5446;

// Stable HIDL reserved transactions, not IBinder's system transactions.
// system/libhwbinder@2f528244/include/hwbinder/IBinder.h.
const HIDL_INTERFACE_CHAIN: u32 = 0x0F43_484E;
const HIDL_INTERFACE_DESCRIPTOR: u32 = 0x0F44_5343;
const HIDL_PING: u32 = 0x0F50_4E47;
const HIDL_BASE: &str = "android.hidl.base@1.0::IBase";
const HIDL_MANAGER_HANDLE: &str = "hidl.service_manager";
const HIDL_MANAGER_CHAIN: [&str; 4] = [
    "android.hidl.manager@1.2::IServiceManager",
    "android.hidl.manager@1.1::IServiceManager",
    "android.hidl.manager@1.0::IServiceManager",
    HIDL_BASE,
];
const HIDL_COMPONENT_STORE: &str = "android.hardware.media.c2@1.0::IComponentStore";
const HIDL_GET: u32 = 1;
const HIDL_GET_TRANSPORT: u32 = 3;
const HIDL_LIST_BY_INTERFACE: u32 = 5;
const HIDL_LIST_MANIFEST_BY_INTERFACE: u32 = 13;

/// Is this transaction a HIDL call rather than a Java `Parcel` one?
///
/// A Java parcel is `[u32 strictModePolicy][i32 workSourceUid][String16
/// interfaceToken]`, so the token `TSYS` sits at offset 8. HIDL payloads carry
/// only the method arguments and never have that header.
fn is_hidl_request(tr: &TransactionData) -> bool {
    if tr.data_size < 12 || tr.data_ptr == 0 {
        return true;
    }
    // SAFETY: the driver guarantees `data_size` readable bytes at `data_ptr`.
    let data = unsafe { std::slice::from_raw_parts(tr.data_ptr as *const u8, 12) };
    &data[8..12] != b"TSYS"
}

/// Append a `binder_buffer_object` to `parcel` and record its offset.
///
/// HIDL never inlines a string: `writeEmbeddedBuffer` writes this 40-byte
/// record into the parcel data and puts its position in the offsets array,
/// which `readObject<T>(handle)` then indexes. Returns the object's index in
/// `objects`, which is what a child's `parent` field refers to.
pub(crate) fn push_buffer_object(
    parcel: &mut Vec<u8>,
    objects: &mut Vec<u64>,
    flags: u32,
    data: u64,
    length: u64,
    parent: u64,
    parent_offset: u64,
) -> u64 {
    let off = parcel.len() as u64;
    parcel.extend_from_slice(&0x7074_2a85u32.to_ne_bytes()); // type
    parcel.extend_from_slice(&flags.to_ne_bytes());
    parcel.extend_from_slice(&data.to_ne_bytes());
    parcel.extend_from_slice(&length.to_ne_bytes());
    parcel.extend_from_slice(&parent.to_ne_bytes());
    parcel.extend_from_slice(&parent_offset.to_ne_bytes());
    objects.push(off);
    objects.len() as u64 - 1
}

/// Leak a NUL-terminated copy of `s` and return its address.
///
/// The reply parcel is copied into the shared mapping after it is built, so a
/// pointer into the `Vec` would dangle; the client dereferences the pointer
/// after the reply has been handed over, and the number of HIDL strings we
/// emit is tiny.
pub(crate) fn leak_cstr(s: &str) -> (u64, u64) {
    let mut bytes = s.as_bytes().to_vec();
    bytes.push(0);
    let len = bytes.len() as u64;
    let boxed: &'static [u8] = Box::leak(bytes.into_boxed_slice());
    (boxed.as_ptr() as u64, len)
}

/// Read the `index`-th `hidl_string` argument of a HIDL request.
///
/// The parcel is `[interface token][40-byte object][40-byte data]...`, two
/// objects per argument; the odd one carries the bytes at `buffer`/`length`.
unsafe fn hidl_arg_string(tr: &TransactionData, index: usize) -> Option<String> {
    if tr.data_size == 0 || tr.data_ptr == 0 {
        return None;
    }
    let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
    let mut off = 0usize;
    while off < data.len() && data[off] != 0 {
        off += 1;
    }
    off = (off + 1 + 3) & !3;
    let obj = off + index * 80 + 40;
    if obj + 40 > data.len() {
        return None;
    }
    let block = &data[obj..obj + 40];
    let ptr = u64::from_ne_bytes(block[8..16].try_into().ok()?) as usize;
    let len = u64::from_ne_bytes(block[16..24].try_into().ok()?) as usize;
    if ptr == 0 || len == 0 || len > 512 {
        return None;
    }
    let bytes = std::slice::from_raw_parts(ptr as *const u8, len);
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(len);
    Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
}

/// Write a `hidl_vec<hidl_string>` reply: the 16-byte vec struct, the element
/// array, and each string, all as `binder_buffer_object` records.
fn push_hidl_string_vec(parcel: &mut Vec<u8>, objects: &mut Vec<u64>, names: &[&str]) {
    let mut data: Vec<(u64, u64)> = Vec::with_capacity(names.len());
    for name in names {
        data.push(leak_cstr(name));
    }
    let mut arr = Vec::with_capacity(16 * names.len());
    for (ptr, len) in &data {
        arr.extend_from_slice(&ptr.to_ne_bytes());
        arr.extend_from_slice(&(len - 1).to_ne_bytes());
    }
    let arr: &'static [u8] = Box::leak(arr.into_boxed_slice());

    let mut vec = Vec::with_capacity(16);
    vec.extend_from_slice(&(arr.as_ptr() as u64).to_ne_bytes());
    vec.extend_from_slice(&(names.len() as u32).to_ne_bytes());
    vec.extend_from_slice(&0u32.to_ne_bytes());
    let vec: &'static [u8] = Box::leak(vec.into_boxed_slice());

    let vec_idx = push_buffer_object(parcel, objects, 0, vec.as_ptr() as u64, 16, 0, 0);
    let arr_idx = push_buffer_object(
        parcel,
        objects,
        1,
        arr.as_ptr() as u64,
        (16 * names.len()) as u64,
        vec_idx,
        0,
    );
    for (i, (ptr, len)) in data.iter().enumerate() {
        push_buffer_object(parcel, objects, 1, *ptr, *len, arr_idx, (i * 16) as u64);
    }
}

/// LP64 hidl_string/hidl_vec header. `owns_buffer` and its padding stay zero.
/// system/libhidl@061055fc/base/include/hidl/HidlSupport.h.
#[repr(C)]
struct HidlHeader {
    data: u64,
    size: u32,
    owns_buffer: u32,
}

/// Immutable backing storage shared by replies. The transfer area copies only
/// object records, not their pointees; these allocations must outlive every
/// read. A finite set of LazyLocks avoids leaking fresh buffers on each query.
struct HidlStrings {
    strings: Vec<Box<[u8]>>,
    elements: Box<[HidlHeader]>,
    header: HidlHeader,
}

impl HidlStrings {
    fn new(names: &[&str]) -> Self {
        let strings: Vec<Box<[u8]>> = names
            .iter()
            .map(|name| {
                let mut bytes = name.as_bytes().to_vec();
                bytes.push(0);
                bytes.into_boxed_slice()
            })
            .collect();
        let elements: Box<[HidlHeader]> = strings
            .iter()
            .map(|bytes| HidlHeader {
                data: bytes.as_ptr() as u64,
                size: (bytes.len() - 1) as u32,
                owns_buffer: 0,
            })
            .collect();
        let header = HidlHeader {
            data: if elements.is_empty() {
                0
            } else {
                elements.as_ptr() as u64
            },
            size: elements.len() as u32,
            owns_buffer: 0,
        };
        Self {
            strings,
            elements,
            header,
        }
    }

    fn write_vec(&self, parcel: &mut Vec<u8>, objects: &mut Vec<u64>) {
        let root = push_buffer_object(
            parcel,
            objects,
            0,
            &self.header as *const HidlHeader as u64,
            16,
            0,
            0,
        );
        let array = push_buffer_object(
            parcel,
            objects,
            1,
            self.header.data,
            (self.elements.len() * 16) as u64,
            root,
            0,
        );
        if self.elements.is_empty() {
            // libhwbinder Parcel::writeObject keeps the null record in the
            // parcel, but omits it from the object-offset table.
            objects.pop();
        }
        for (index, bytes) in self.strings.iter().enumerate() {
            push_buffer_object(
                parcel,
                objects,
                1,
                bytes.as_ptr() as u64,
                bytes.len() as u64,
                array,
                (index * 16) as u64,
            );
        }
    }

    fn write_string(&self, parcel: &mut Vec<u8>, objects: &mut Vec<u64>) {
        assert_eq!(self.elements.len(), 1);
        let root = push_buffer_object(parcel, objects, 0, self.elements.as_ptr() as u64, 16, 0, 0);
        let bytes = &self.strings[0];
        push_buffer_object(
            parcel,
            objects,
            1,
            bytes.as_ptr() as u64,
            bytes.len() as u64,
            root,
            0,
        );
    }
}

static HIDL_MANAGER_STRINGS: std::sync::LazyLock<HidlStrings> =
    std::sync::LazyLock::new(|| HidlStrings::new(&HIDL_MANAGER_CHAIN));
static HIDL_MANAGER_DESCRIPTOR: std::sync::LazyLock<HidlStrings> =
    std::sync::LazyLock::new(|| HidlStrings::new(&HIDL_MANAGER_CHAIN[..1]));
static HIDL_EMPTY_INSTANCES: std::sync::LazyLock<HidlStrings> =
    std::sync::LazyLock::new(|| HidlStrings::new(&[]));
static HIDL_DEFAULT_INSTANCE: std::sync::LazyLock<HidlStrings> =
    std::sync::LazyLock::new(|| HidlStrings::new(&["default"]));

unsafe fn hidl_token(tr: &TransactionData) -> Option<&str> {
    if tr.data_ptr == 0 || tr.data_size == 0 {
        return None;
    }
    let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
    let end = data.iter().take(512).position(|&b| b == 0)?;
    std::str::from_utf8(&data[..end]).ok()
}

fn hosted_hidl_service(fq: &str, instance: &str) -> Option<&'static str> {
    if instance != "default" {
        return None;
    }
    if HIDL_MANAGER_CHAIN[..3].contains(&fq) {
        Some(HIDL_MANAGER_HANDLE)
    } else if fq == HIDL_COMPONENT_STORE && crate::codec2::available() {
        Some("codec2")
    } else {
        None
    }
}

/// HIDL binders do not carry AIDL's extra stability word. In particular a
/// nullable result is BINDER_TYPE_BINDER with zero flags/pointers, and has no
/// entry in the offsets table; handle 0 would mean the context object instead.
fn push_hidl_binder(parcel: &mut Vec<u8>, objects: &mut Vec<u64>, handle: Option<u32>) {
    if let Some(handle) = handle {
        objects.push(parcel.len() as u64);
        parcel.extend_from_slice(&BINDER_TYPE_HANDLE.to_ne_bytes());
        parcel.extend_from_slice(&0x100u32.to_ne_bytes()); // ACCEPTS_FDS
        parcel.extend_from_slice(&(handle as u64).to_ne_bytes());
        parcel.extend_from_slice(&0u64.to_ne_bytes());
    } else {
        parcel.extend_from_slice(&BINDER_TYPE_BINDER.to_ne_bytes());
        parcel.extend_from_slice(&[0u8; 20]);
    }
}

/// The context object and every manager-version self-lookup share this
/// dispatcher. Source contracts: libhwbinder@2f528244, libhidl@061055fc,
/// hwservicemanager@60271965. Unsupported calls fail; absent services are typed
/// successful results, otherwise Codec2Client retries manifest discovery forever.
unsafe fn hidl_service_manager_reply(
    tr: &TransactionData,
    parcel: &mut Vec<u8>,
    objects: &mut Vec<u64>,
) -> Result<(), &'static str> {
    let expected_token = match tr.code {
        PING_TRANSACTION if tr.data_size == 0 => return Ok(()),
        HIDL_INTERFACE_CHAIN | HIDL_INTERFACE_DESCRIPTOR | HIDL_PING => HIDL_BASE,
        HIDL_GET | HIDL_GET_TRANSPORT | HIDL_LIST_BY_INTERFACE => HIDL_MANAGER_CHAIN[2],
        HIDL_LIST_MANIFEST_BY_INTERFACE => HIDL_MANAGER_CHAIN[0],
        _ => return Err("unsupported HIDL IServiceManager method"),
    };
    if hidl_token(tr) != Some(expected_token) {
        return Err("HIDL method requires its declaring interface token");
    }
    match tr.code {
        HIDL_INTERFACE_CHAIN => HIDL_MANAGER_STRINGS.write_vec(parcel, objects),
        HIDL_INTERFACE_DESCRIPTOR => HIDL_MANAGER_DESCRIPTOR.write_string(parcel, objects),
        HIDL_PING => {}
        HIDL_GET | HIDL_GET_TRANSPORT => {
            let fq = hidl_arg_string(tr, 0).ok_or("missing HIDL service descriptor")?;
            let instance = hidl_arg_string(tr, 1).ok_or("missing HIDL service instance")?;
            let service = hosted_hidl_service(&fq, &instance);
            if tr.code == HIDL_GET {
                push_hidl_binder(parcel, objects, service.map(handle_for));
            } else {
                // Transport is uint8_t, but Parcel::writeUint8/readUint8 use
                // write/read with four-byte padding, not a raw byte stream.
                parcel.extend_from_slice(&u32::from(service.is_some()).to_ne_bytes());
            }
            if trace_enabled() {
                diag(&format!(
                    "[binder] hidl discovery code={} {fq}/{instance}: {service:?}\n",
                    tr.code
                ));
            }
        }
        HIDL_LIST_BY_INTERFACE | HIDL_LIST_MANIFEST_BY_INTERFACE => {
            let fq = hidl_arg_string(tr, 0).ok_or("missing HIDL list interface")?;
            // Code 5 lists registered instances; code 13 lists declared ones.
            // PenguDroid has no lazy HALs, so both use the actual hosted set,
            // never a GSI manifest whose services cannot run on the host.
            let available = hosted_hidl_service(&fq, "default").is_some();
            if available {
                HIDL_DEFAULT_INSTANCE.write_vec(parcel, objects);
            } else {
                HIDL_EMPTY_INSTANCES.write_vec(parcel, objects);
            }
            if trace_enabled() {
                diag(&format!(
                    "[binder] hidl instances code={} {fq}: {}\n",
                    tr.code,
                    if available { "[default]" } else { "[]" }
                ));
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

/// API-37 IServiceManager get/check binder replies, followed by get/check
/// Service-union replies. No transaction is known until the host installs all four.
static SERVICE_MANAGER_CODES: Mutex<[u32; 4]> = Mutex::new([0; 4]);

fn service_manager_shape(codes: [u32; 4], code: u32) -> Option<bool> {
    if code == 0 || codes.contains(&0) {
        return None;
    }
    if codes[..2].contains(&code) {
        Some(false)
    } else if codes[2..].contains(&code) {
        Some(true)
    } else {
        None
    }
}

/// Install getService/checkService/getService2/checkService2 from the loaded Stub.
/// All four must be nonzero, distinct user transaction codes. Failure leaves the
/// previously installed table unchanged.
#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_service_manager_codes(
    get: u32,
    check: u32,
    get2: u32,
    check2: u32,
) -> bool {
    let codes = [get, check, get2, check2];
    if codes.iter().any(|&c| c == 0 || c >= 0x00ff_fffe)
        || codes
            .iter()
            .enumerate()
            .any(|(i, c)| codes[..i].contains(c))
    {
        return false;
    }
    *SERVICE_MANAGER_CODES
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = codes;
    true
}

/// `android.content.pm.IPackageManager` transaction code for `getPackageInfo`.
///
/// Read off a live transaction (`PENGUDROID_TRACE_BINDER=1`): code 3,
/// with the package name as the first argument.
const IPM_GET_PACKAGE_INFO: u32 = 3;

/// `IPackageManager` transaction code for `getApplicationInfo`.
///
/// Also read off a live transaction: code 9, arguments
/// `(String packageName, int flags, int userId)`.
const IPM_GET_APPLICATION_INFO: u32 = 9;

/// `IPackageManager` transaction code for `getActivityInfo`.
///
/// `AppCompatDelegate` resolves the activity through the package manager while
/// it is being created; a `NameNotFoundException` there makes it fall back to
/// the platform theme, which is not an AppCompat theme.
const IPM_GET_ACTIVITY_INFO: u32 = 11;

/// `IPackageManager` transaction code for `getProviderInfo`.
///
/// `androidx.startup.InitializationProvider.onCreate` reads its own
/// `ProviderInfo.metaData` to find the initializer list, so this has to answer
/// with the entry the host marshalled for that class.
const IPM_GET_PROVIDER_INFO: u32 = 15;

/// `IPackageManager` transaction code for `resolveContentProvider`.
///
/// `androidx.core.content.FileProvider` resolves its authority through
/// `PackageManager.resolveContentProvider(authority, GET_META_DATA)` while
/// attaching, and reads `metaData["android.support.FILE_PROVIDER_PATHS"]` off
/// the result. The request is `[token][authority][flags:long][userId]`, so the
/// authority is matched as a substring; the reply is a single `ProviderInfo`
/// read with `readTypedObject` (presence word + marshalled body). Confirmed by
/// disassembling `ApplicationPackageManager.resolveContentProviderAsUser` in
/// the API-37 framework: it invokes `IPackageManager.resolveContentProvider`
/// as code 41.
const IPM_RESOLVE_CONTENT_PROVIDER: u32 = 41;
/// `IPackageManager.setComponentEnabledSetting`, API 37.
const IPM_SET_COMPONENT_ENABLED_SETTING: u32 = 90;
/// `IPackageManager.getComponentEnabledSetting`, API 37.
const IPM_GET_COMPONENT_ENABLED_SETTING: u32 = 92;

/// `IActivityTaskManager` transaction code for `getActivityClientController`.
///
/// `ActivityClient.getDisplayId` calls it through a `Singleton`; with no system
/// server the reply is empty, the singleton caches null and the next call NPEs
/// inside `createBaseContextForActivity`.
/// ActivityTaskManager `getActivityClientController`, then IActivityManager
/// `getContentProvider`/`startService`/`bindService`/`bindServiceInstance`.
/// Android 17 replaced `bindIsolatedService` with `bindServiceInstance`.
///
/// Hard-locked to API 37: the table is all-`u32::MAX` (unknown) until ART
/// installs the loaded framework's own `Stub` constants. No API-33 number is
/// ever guessed, so a native-only launch never mistakes an unrelated
/// transaction for a service call and a missing table fails binding loudly.
static APPLICATION_TRANSACTION_CODES: Mutex<[u32; 5]> = Mutex::new([u32::MAX; 5]);

#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_application_transactions(
    controller: u32,
    provider: u32,
    start_service: u32,
    bind_service: u32,
    bind_service_instance: u32,
) -> bool {
    let codes = [
        controller,
        provider,
        start_service,
        bind_service,
        bind_service_instance,
    ];
    if codes.iter().any(|&code| code == 0 || code >= 0x00ff_fffe) {
        return false;
    }
    *APPLICATION_TRANSACTION_CODES
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = codes;
    true
}

/// The hosted app only has its sandbox and user-selected files, never Android's
/// all-files access. Scope the denial to that permission/op, not photo access.
#[derive(Clone, Copy)]
struct AllFilesAccess {
    appops: [u32; 4],
    activity: [u32; 2],
    manage_op: u32,
}

static ALL_FILES_ACCESS: Mutex<Option<AllFilesAccess>> = Mutex::new(None);

#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_all_files_access_transactions(
    op: u32,
    check: u32,
    check_raw: u32,
    check_device: u32,
    check_raw_device: u32,
    permission: u32,
    permission_device: u32,
) -> bool {
    let appops = [check, check_raw, check_device, check_raw_device];
    let activity = [permission, permission_device];
    if appops
        .iter()
        .chain(&activity)
        .any(|&code| code == 0 || code >= 0x00ff_fffe)
    {
        return false;
    }
    *ALL_FILES_ACCESS.lock().unwrap_or_else(|e| e.into_inner()) = Some(AllFilesAccess {
        appops,
        activity,
        manage_op: op,
    });
    true
}

/// `IStorageManager.getVolumeList` and its reply body: a typed
/// `StorageVolume[]` marshalled by the framework's own `Parcel`. With no
/// answer the list is empty, `Context.getExternalFilesDir()` returns null and
/// apps that build paths on it fail (Genshin Impact: `"" + "/Persistent"`).
static STORAGE_VOLUMES: Mutex<(u32, Vec<u8>)> = Mutex::new((u32::MAX, Vec::new()));

/// # Safety
/// `ptr` must be readable for `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_storage_volumes(
    code: u32,
    ptr: *const u8,
    len: usize,
) -> bool {
    if code == 0 || code >= 0x00ff_fffe || ptr.is_null() || len < 4 {
        return false;
    }
    *STORAGE_VOLUMES.lock().unwrap_or_else(|e| e.into_inner()) =
        (code, std::slice::from_raw_parts(ptr, len).to_vec());
    true
}

/// Fixed reply bodies by (service name, transaction code), appended after the
/// status word. Used for answers the host builds once with the framework's
/// own Parcel code (`ConnectivityManager`'s active network, for instance).
static SERVICE_REPLIES: Mutex<Vec<(String, u32, Vec<u8>)>> = Mutex::new(Vec::new());

/// Typed `android.os.Message` body for the initial connectivity
/// `CALLBACK_AVAILABLE`. It is marshalled by the framework on the host side
/// and delivered to the app's IMessenger with the normal oneway AIDL call.
static CONNECTIVITY_CALLBACK_MESSAGE: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// # Safety
/// `ptr` must be readable for `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_connectivity_callback(
    ptr: *const u8,
    len: usize,
) -> bool {
    if ptr.is_null() || len < 8 {
        return false;
    }
    *CONNECTIVITY_CALLBACK_MESSAGE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = std::slice::from_raw_parts(ptr, len).to_vec();
    true
}

/// `bool __pengudroid_binder_set_reply(service, service_len, code, body, body_len)`:
/// answer `code` on the service registered as `service` with `body` (whatever
/// the AIDL proxy reads after the status word). A later call replaces it.
///
/// # Safety
/// `service` and `body` must be readable for their lengths.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_reply(
    service: *const u8,
    service_len: usize,
    code: u32,
    body: *const u8,
    body_len: usize,
) -> bool {
    if service.is_null()
        || service_len == 0
        || code == 0
        || code >= 0x00ff_fffe
        || (body.is_null() && body_len != 0)
    {
        return false;
    }
    let name =
        String::from_utf8_lossy(std::slice::from_raw_parts(service, service_len)).into_owned();
    let body = if body_len == 0 {
        Vec::new()
    } else {
        std::slice::from_raw_parts(body, body_len).to_vec()
    };
    let mut replies = SERVICE_REPLIES.lock().unwrap_or_else(|e| e.into_inner());
    replies.retain(|(n, c, _)| !(*n == name && *c == code));
    replies.push((name, code, body));
    true
}

#[derive(Default)]
struct StickyBroadcasts {
    codes: [u32; 2],
    messages: Vec<(String, Vec<u8>)>,
}

static STICKY_BROADCASTS: Mutex<StickyBroadcasts> = Mutex::new(StickyBroadcasts {
    codes: [0; 2],
    messages: Vec::new(),
});

/// Install a typed sticky Intent for the given action. An empty body removes it.
///
/// # Safety
/// `action` and `body` must be readable for their lengths; `body` may be null
/// when the length is zero.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_sticky_broadcast(
    legacy: u32,
    with_feature: u32,
    action: *const u8,
    action_len: usize,
    body: *const u8,
    body_len: usize,
) -> bool {
    if legacy == 0
        || with_feature == 0
        || action.is_null()
        || action_len == 0
        || (body.is_null() && body_len != 0)
    {
        return false;
    }
    let Ok(action) = std::str::from_utf8(std::slice::from_raw_parts(action, action_len)) else {
        return false;
    };
    let mut replies = STICKY_BROADCASTS.lock().unwrap_or_else(|e| e.into_inner());
    replies.codes = [legacy, with_feature];
    replies.messages.retain(|(name, _)| name != action);
    if body_len != 0 {
        replies.messages.push((
            action.to_owned(),
            std::slice::from_raw_parts(body, body_len).to_vec(),
        ));
    }
    true
}

/// The installed reply body for this transaction, if any.
fn installed_reply(handle: u32, code: u32) -> Option<Vec<u8>> {
    let replies = SERVICE_REPLIES.lock().unwrap_or_else(|e| e.into_inner());
    replies
        .iter()
        .find(|(name, c, _)| *c == code && handle_for(name) == handle)
        .map(|(_, _, b)| b.clone())
}

/// `IPackageManager.resolveContentProvider`, read from the loaded Stub.
/// androidx `FileProvider` looks its own `ProviderInfo` up this way (by
/// authority, with `GET_META_DATA`) to find its paths XML; without an answer
/// the app dies in `installContentProviders` (Genshin Impact's ShareProvider).
static RESOLVE_CONTENT_PROVIDER_CODE: Mutex<u32> = Mutex::new(u32::MAX);
/// Authority → provider class, so a lookup by authority finds the same
/// marshalled `ProviderInfo` that `getProviderInfo` serves by class name.
static PROVIDER_AUTHORITIES: Mutex<std::collections::BTreeMap<String, String>> =
    Mutex::new(std::collections::BTreeMap::new());

#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_package_transactions(
    resolve_content_provider: u32,
) -> bool {
    if resolve_content_provider == 0 || resolve_content_provider >= 0x00ff_fffe {
        return false;
    }
    *RESOLVE_CONTENT_PROVIDER_CODE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = resolve_content_provider;
    true
}

const PACKAGE_INSTALLER: &str = "package_installer";

#[derive(Clone, Copy)]
struct PackageInstallerCodes {
    get_installer: u32,
    lists: [u32; 3],
    session_info: u32,
    callbacks: [u32; 2],
}

static PACKAGE_INSTALLER_CODES: Mutex<Option<PackageInstallerCodes>> = Mutex::new(None);

#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_package_installer_transactions(
    get_installer: u32,
    all: u32,
    mine: u32,
    staged: u32,
    session_info: u32,
    register: u32,
    unregister: u32,
) -> bool {
    // getPackageInstaller belongs to a different Stub and may share a code.
    let installer = [all, mine, staged, session_info, register, unregister];
    if !(1..0x00ff_fffe).contains(&get_installer)
        || installer
            .iter()
            .enumerate()
            .any(|(i, code)| !(1..0x00ff_fffe).contains(code) || installer[..i].contains(code))
    {
        return false;
    }
    let codes = PackageInstallerCodes {
        get_installer,
        lists: [all, mine, staged],
        session_info,
        callbacks: [register, unregister],
    };
    *PACKAGE_INSTALLER_CODES
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(codes);
    true
}

static IPM_GET_PACKAGES_FOR_UID: Mutex<u32> = Mutex::new(20);

/// `IPackageManager.getPackagesForUid`, read from the loaded Stub.
///
/// `ActivityThread.handleBindApplication` sets up HWUI's shader disk cache
/// (`HardwareRenderer.setupDiskCache`, Skia programs and the driver's program
/// binaries) only inside `if (getPackageManager().getPackagesForUid(uid) != null)`.
/// Unanswered, the call throws, the block is skipped, and every launch
/// compiles the programs again — an 80–120 ms stall on MAX's first scroll.
/// The call comes early in `handleBindApplication`, before the host has read
/// the Stub's field, so the API-37 code (20) is the default.
#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_packages_for_uid_transaction(code: u32) -> bool {
    if code == 0 || code >= 0x00ff_fffe {
        return false;
    }
    *IPM_GET_PACKAGES_FOR_UID.lock().unwrap_or_else(|e| e.into_inner()) = code;
    true
}

/// `bool __pengudroid_binder_set_provider_authority(name, name_len, authority, authority_len)`.
/// `authority` may be a `;`-separated list, as in the manifest.
///
/// # Safety
/// Both pointers must be readable for their stated lengths.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_provider_authority(
    name: *const u8,
    name_len: usize,
    authority: *const u8,
    authority_len: usize,
) -> bool {
    if name.is_null() || authority.is_null() || name_len == 0 || authority_len == 0 {
        return false;
    }
    let name = String::from_utf8_lossy(std::slice::from_raw_parts(name, name_len)).into_owned();
    let authorities =
        String::from_utf8_lossy(std::slice::from_raw_parts(authority, authority_len)).into_owned();
    let mut map = PROVIDER_AUTHORITIES
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for authority in authorities
        .split(';')
        .map(str::trim)
        .filter(|a| !a.is_empty())
    {
        map.insert(authority.to_string(), name.clone());
    }
    true
}

/// The provider class whose authority is the request's `String16` argument.
/// Matched as a whole, aligned String16 field, so `a.b` never answers `a.b.c`.
fn provider_for_authority(data: &[u8]) -> Option<String> {
    let map = PROVIDER_AUTHORITIES
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.iter()
        .find(|(authority, _)| parcel_contains_string16(data, authority))
        .map(|(_, name)| name.clone())
}

/// `startActivity` on the task/activity manager, then `finishActivity` on the
/// activity manager/client controller. Installed from the loaded API-37 Stubs.
static ACTIVITY_LIFECYCLE_CODES: Mutex<[u32; 4]> = Mutex::new([u32::MAX; 4]);
static ACTIVITY_START_RESULTS: Mutex<Option<[i32; 4]>> = Mutex::new(None);
static ACTIVITY_BACK_CODES: Mutex<Option<(u32, u32)>> = Mutex::new(None);

/// Resolve both halves of the Back handshake from the guest framework.
#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_activity_back_transactions(
    on_back: u32,
    request_finish: u32,
) -> bool {
    if [on_back, request_finish].iter().any(|&code| code == 0 || code >= 0x00ff_fffe) {
        return false;
    }
    *ACTIVITY_BACK_CODES.lock().unwrap_or_else(|e| e.into_inner()) = Some((on_back, request_finish));
    true
}

/// The four `ActivityManager.START_*` constants: success, unresolved intent,
/// class not found, and canceled. Never choose framework result codes by guess.
///
/// # Safety
/// `codes` must reference four readable i32s when `len == 4`.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_activity_start_results(
    codes: *const i32,
    len: usize,
) -> bool {
    if codes.is_null() || len != 4 {
        return false;
    }
    let Ok(values) = <[i32; 4]>::try_from(std::slice::from_raw_parts(codes, len)) else {
        return false;
    };
    if values[0] != 0 || values[1..].iter().any(|v| *v >= 0) {
        return false;
    }
    *ACTIVITY_START_RESULTS
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(values);
    true
}

/// Install the four lifecycle transaction codes.
#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_activity_lifecycle_transactions(
    start_task: u32,
    start_activity: u32,
    finish: u32,
    finish_client: u32,
) -> bool {
    let codes = [start_task, start_activity, finish, finish_client];
    if codes.iter().any(|&code| code == 0 || code >= 0x00ff_fffe) {
        return false;
    }
    *ACTIVITY_LIFECYCLE_CODES
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = codes;
    true
}

/// The hosted application's package, set before `handleBindApplication`.
///
/// Only an activity whose `Intent` names a component in this package can be
/// launched by the host; resolving another package would need a real package
/// manager. The shim checks the component before admitting a request, so an
/// unhostable start fails in the caller instead of being acknowledged.
static HOSTED_PACKAGE: Mutex<Option<String>> = Mutex::new(None);
static HOSTED_ANDROID_UID: AtomicU32 = AtomicU32::new(u32::MAX);

#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_hosted_uid(uid: u32) {
    HOSTED_ANDROID_UID.store(uid, Ordering::Release);
}
static HOSTED_ACTIVITIES: Mutex<std::collections::BTreeSet<String>> =
    Mutex::new(std::collections::BTreeSet::new());

/// Install the NUL-separated UTF-8 class names from the hosted manifest.
///
/// # Safety
/// `ptr` must reference `len` readable bytes; no pointer is retained.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_hosted_activities(
    ptr: *const u8,
    len: usize,
) -> bool {
    if ptr.is_null() || len > 1024 * 1024 {
        return false;
    }
    let Ok(text) = std::str::from_utf8(std::slice::from_raw_parts(ptr, len)) else {
        return false;
    };
    let mut names = std::collections::BTreeSet::new();
    for name in text.split('\0').filter(|name| !name.is_empty()) {
        if name.len() > 1024 {
            return false;
        }
        names.insert(name.to_owned());
    }
    *HOSTED_ACTIVITIES.lock().unwrap_or_else(|e| e.into_inner()) = names;
    true
}

const ACTIVITY_HOST_DESCRIPTOR: &str = "org.pengudroid.IHostedActivity";
// Older hosts register a local Binder. New hosts request a task-manager
// handle so ActivityThread sees a normal, non-embedded activity.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ActivityToken {
    Local(u64, u64),
    Remote(u32),
}

fn activity_token_at(data: &[u8], at: usize) -> Option<ActivityToken> {
    let object = data.get(at..at.checked_add(BINDER_OBJECT_WITH_STABILITY_SIZE)?)?;
    match u32_at(object, 0)? {
        BINDER_TYPE_BINDER => Some(ActivityToken::Local(
            u64::from_ne_bytes(object[8..16].try_into().ok()?),
            u64::from_ne_bytes(object[16..24].try_into().ok()?),
        )),
        BINDER_TYPE_HANDLE => Some(ActivityToken::Remote(u32_at(object, 8)?)),
        _ => None,
    }
}

static ACTIVITY_TOKENS: Mutex<std::collections::BTreeMap<ActivityToken, u64>> =
    Mutex::new(std::collections::BTreeMap::new());
// Only the Qt shell's initial launcher activity has this policy. A child
// or a later replacement must not inherit it merely by being the last token.
static KEEP_ON_BACK: AtomicU64 = AtomicU64::new(0);

#[no_mangle]
pub extern "C" fn __pengudroid_binder_keep_launcher_on_back(id: u64) {
    KEEP_ON_BACK.store(id, Ordering::Release);
}

static ACTIVITY_WAKEUP: AtomicBool = AtomicBool::new(false);

#[no_mangle]
pub extern "C" fn __pengudroid_binder_take_activity_wakeup() -> bool {
    ACTIVITY_WAKEUP.swap(false, Ordering::AcqRel)
}

#[no_mangle]
pub extern "C" fn __pengudroid_binder_forget_activity_token(id: u64) {
    let _ = KEEP_ON_BACK.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire);
    ACTIVITY_TOKENS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|_, value| *value != id);
}

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_hosted_package(
    ptr: *const u8,
    len: usize,
) -> bool {
    if ptr.is_null() || len == 0 {
        return false;
    }
    let bytes = std::slice::from_raw_parts(ptr, len);
    let Ok(package) = std::str::from_utf8(bytes) else {
        return false;
    };
    *HOSTED_PACKAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(package.to_string());
    true
}

/// ISessionManager.createSession, ISession.getController/getBinderForSetQueue,
/// IMediaMetricsManager.getPlaybackSessionId, installed from the API-37 Stubs.
static MEDIA_TRANSACTION_CODES: Mutex<Option<[u32; 4]>> = Mutex::new(None);

/// `bool __pengudroid_binder_set_media_transactions(const u32 *codes, size_t len)`
///
/// `len` must be 4 (u32 elements, not bytes). The order is createSession,
/// getController, getBinderForSetQueue, getPlaybackSessionId, from the loaded
/// android.media.session.ISessionManager$Stub, android.media.session.ISession$Stub
/// (the middle two), and android.media.metrics.IMediaMetricsManager$Stub.
/// Every code must be in 1..0x00ff_fffe. Only the middle pair must be distinct:
/// different Stub types may reuse the same code. The table is copied and
/// replaced atomically; false leaves the previous table unchanged. No media
/// methods dispatch before a successful installation.
///
/// # Safety
/// For a non-null pointer and len == 4, `codes` must point to four aligned,
/// readable u32s for the duration of this call. The pointer is not retained.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_media_transactions(
    codes: *const u32,
    len: usize,
) -> bool {
    if codes.is_null() || len != 4 {
        return false;
    }
    let codes: [u32; 4] = std::slice::from_raw_parts(codes, len).try_into().unwrap();
    if codes.iter().any(|&code| code == 0 || code >= 0x00ff_fffe) || codes[1] == codes[2] {
        return false;
    }
    *MEDIA_TRANSACTION_CODES
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(codes);
    true
}

// Only void IMediaMetricsManager telemetry calls are accepted and discarded.
// These do not control playback and there is no hosted Android metrics store.
static MEDIA_METRIC_REPORTS: Mutex<Option<[u32; 6]>> = Mutex::new(None);

#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_media_metric_reports(
    codes: *const u32,
    len: usize,
) -> bool {
    if codes.is_null() || len != 6 {
        return false;
    }
    let codes: [u32; 6] = std::slice::from_raw_parts(codes, len).try_into().unwrap();
    if codes.iter().enumerate().any(|(i, &code)| code == 0
        || code >= 0x00ff_fffe || codes[..i].contains(&code))
    {
        return false;
    }
    *MEDIA_METRIC_REPORTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(codes);
    true
}

static MEDIA_SESSION: crate::mediasession::Session = crate::mediasession::Session::new();
static MEDIA_SESSION_TRANSACTIONS: Mutex<Option<crate::mediasession::Transactions>> =
    Mutex::new(None);

/// Install the `ISession` setter codes read from the loaded API-37 Stub, in
/// [`crate::mediasession::OPERATIONS`] order. Zero marks a method that revision
/// does not declare; false preserves the previous table.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_media_session_transactions(
    codes: *const u32,
    len: usize,
) -> bool {
    let count = crate::mediasession::OPERATIONS.len();
    if codes.is_null() || len != count {
        return false;
    }
    let codes: [u32; crate::mediasession::OPERATIONS.len()] =
        std::slice::from_raw_parts(codes, len).try_into().unwrap();
    let Some(table) = crate::mediasession::Transactions::new(codes) else {
        return false;
    };
    *MEDIA_SESSION_TRANSACTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(table);
    true
}

/// API-37 IUserManager unlock queries, unknown until installed from its Stub.
static USER_TRANSACTION_CODES: Mutex<Option<[u32; 2]>> = Mutex::new(None);

/// Install IUserManager$Stub codes in isUserUnlocked/isUserUnlockingOrUnlocked
/// order. `len` must be 2 u32 elements; both codes must be distinct and in
/// 1..0x00ff_fffe. The table is copied and replaced as one unit. False preserves
/// the previous table; no user method dispatches before installation.
///
/// # Safety
/// For a non-null pointer and len == 2, `codes` must point to two aligned,
/// readable u32s for this call. The pointer is not retained.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_user_transactions(
    codes: *const u32,
    len: usize,
) -> bool {
    if codes.is_null() || len != 2 {
        return false;
    }
    let codes: [u32; 2] = std::slice::from_raw_parts(codes, len).try_into().unwrap();
    if codes.iter().any(|&code| code == 0 || code >= 0x00ff_fffe) || codes[0] == codes[1] {
        return false;
    }
    *USER_TRANSACTION_CODES
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(codes);
    true
}

/// API-37 `IAudioPolicyService` list queries that are answered with an empty
/// list, unknown until installed from its Stub.
///
/// `AudioSystem::listAudioPorts`/`listAudioPatches` live on the audio *policy*
/// service (they moved there from `IAudioFlinger`), and
/// `AudioManager.updateAudioPortCache` polls them roughly every 40 ms for the
/// lifetime of the process. Without an answer the framework reads a count out
/// of an empty parcel and reports `AudioSystem: Function: listAudioPorts Line:
/// 1914 Failed` on every poll — the single largest source of log noise in a
/// BBR2 run (1,123 calls in 150 s), and the failure that replaced it once ports
/// were answered.
static AUDIO_POLICY_EMPTY_LISTS: Mutex<([u32; 4], usize)> = Mutex::new(([0; 4], 0));

/// A serialized `AudioAttributes` for the legacy-stream query
/// (`getAttributesForStreamType`), marshalled by the host with the framework's
/// own `AudioAttributes.writeToParcel`. `AudioSystem.getAttributesForStreamType`
/// logs an ERROR and hands out no attributes when this is empty, which makes
/// every `AudioTrack` construction fall back noisily (seen in BBR2).
static AUDIO_ATTRIBUTES: std::sync::LazyLock<std::sync::Mutex<Vec<u8>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

fn audio_policy_empty_lists() -> ([u32; 4], usize) {
    *AUDIO_POLICY_EMPTY_LISTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Install `IAudioPolicyService$Stub.TRANSACTION_list*` codes that we answer
/// with an unmodelled-but-truthful empty list.
///
/// `len` must be 1..=4 and every code must be distinct and in 1..0x00ff_fffe.
/// The table is copied and replaced atomically; false preserves the previous
/// value. No audio-policy method dispatches before a successful installation,
/// so a framework revision that renames a field keeps today's fallthrough
/// rather than receiving a reply shaped for the wrong method.
///
/// # Safety
/// For a non-null pointer and `len` in 1..=4, `codes` must point to `len`
/// aligned, readable u32s for the duration of this call. Not retained.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_audio_policy_transactions(
    codes: *const u32,
    len: usize,
) -> bool {
    if codes.is_null() || len == 0 || len > 4 {
        return false;
    }
    let codes: [u32; 4] = {
        let slice = std::slice::from_raw_parts(codes, len);
        let mut table = [0u32; 4];
        table[..len].copy_from_slice(slice);
        table
    };
    for (i, &code) in codes[..len].iter().enumerate() {
        if code == 0 || code >= 0x00ff_fffe || codes[..i].contains(&code) {
            return false;
        }
    }
    *AUDIO_POLICY_EMPTY_LISTS
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = (codes, len);
    true
}

/// `void __pengudroid_binder_set_audio_attributes(const uint8_t *bytes, size_t len)`
///
/// Installs the marshalled `AudioAttributes` that
/// `IAudioPolicyService.getAttributesForStreamType` (the third installed
/// code) answers with.
///
/// # Safety
/// `ptr` must point to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_audio_attributes(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
    *AUDIO_ATTRIBUTES.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
}

/// `IContentProvider` transaction codes, read out of this framework.jar with
/// `--dump-class android.content.IContentProvider`.
///
/// They are *not* the AOSP source order (the AIDL is generated), so they are
/// listed explicitly rather than derived from a method list.
const ICP_QUERY: u32 = 1;
const ICP_GET_TYPE: u32 = 2;
const ICP_INSERT: u32 = 3;
const ICP_DELETE: u32 = 4;
const ICP_UPDATE: u32 = 10;
const ICP_BULK_INSERT: u32 = 13;
const ICP_OPEN_FILE: u32 = 14;
const ICP_OPEN_ASSET_FILE: u32 = 15;
const ICP_APPLY_BATCH: u32 = 20;
const ICP_CALL: u32 = 21;
const ICP_GET_STREAM_TYPES: u32 = 22;
const ICP_OPEN_TYPED_ASSET_FILE: u32 = 23;
const ICP_CREATE_CANCELATION_SIGNAL: u32 = 24;
const ICP_CANONICALIZE: u32 = 25;
const ICP_UNCANONICALIZE: u32 = 26;
const ICP_REFRESH: u32 = 27;
const ICP_CHECK_URI_PERMISSION: u32 = 28;

/// `IBulkCursor` transaction codes (`BulkCursorNative`).
const IBC_GET_CURSOR_WINDOW: u32 = 1;
const IBC_CLOSE: u32 = 4;

/// Measured API-37 android.gui.ISurfaceComposer AIDL transactions. Every reply
/// starts with binder::Status, regardless of the SurfaceFlinger service alias.
const ISC_CREATE_DISPLAY_EVENT_CONNECTION: u32 = 2;
const ISC_CREATE_CONNECTION: u32 = 3;
const ISC_GET_PHYSICAL_DISPLAY_IDS: u32 = 6;
const ISC_GET_PHYSICAL_DISPLAY_TOKEN: u32 = 7;
const ISC_GET_STATIC_DISPLAY_INFO: u32 = 12;
const ISC_GET_DYNAMIC_DISPLAY_INFO: u32 = 13;
const ISC_GET_COMPOSITION_PREFERENCE: u32 = 34;
const ISC_GET_MAX_ACQUIRED_BUFFER_COUNT: u32 = 69;

/// API-37 android.gui.ISurfaceComposerClient.createSurface (generated AIDL).
const ISCC_CREATE_SURFACE: u32 = 1;

/// Tags of the **API-37 C++** `ISurfaceComposer` interface.
///
/// `libgui.so` still ships both interfaces on the same SurfaceFlinger handle:
/// the generated AIDL one above (`android.gui.ISurfaceComposer`) and the C++ one
/// whose descriptor is `android.ui.ISurfaceComposer`. The numbers are the
/// `ISurfaceComposerTag` enum in the pinned API-37
/// `libs/gui/include/gui/ISurfaceComposer.h`, starting at
/// `IBinder::FIRST_CALL_TRANSACTION`. They are this platform's own tags, not an
/// older release's: `SET_TRANSACTION_STATE` is `8`, measured on a live run
/// (`ISurfaceComposer code=8 token mismatch: first16=Some("android.ui.ISurfaceComposer")`).
const ISC_CPP_BOOT_FINISHED: u32 = 1;
const ISC_CPP_SET_TRANSACTION_STATE: u32 = 8;

/// Accepted C++ `ISurfaceComposer` transactions. The host owns no layers, so the
/// count is what proves a caller reached this broker and was not refused, not a
/// claim that a frame was composed.
static CPP_TRANSACTION_STATES: AtomicU64 = AtomicU64::new(0);

/// `IDisplayEventConnection` transaction code for `stealReceiveChannel`.
///
/// This one *is* AIDL, so the reply starts with a `Status` int32 and then the
/// `out BitTube`, which `BitTube::readFromParcel` reads as two file descriptors.
const IDEC_STEAL_RECEIVE_CHANNEL: u32 = 1;

/// The send ends of the vsync channels handed out by `stealReceiveChannel`.
///
/// They are kept open for the life of the process: closing the send end would
/// make the client's `recv` see EOF and tear the `Choreographer` down.
static VSYNC_SEND_FDS: std::sync::LazyLock<std::sync::Mutex<Vec<(u32, RawFd)>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));
static DISPLAY_EVENT_HANDLES: std::sync::LazyLock<Mutex<std::collections::HashSet<u32>>> =
    std::sync::LazyLock::new(Default::default);
static NEXT_DISPLAY_EVENT_HANDLE: AtomicU32 = AtomicU32::new(0x10000);

fn create_display_event_handle() -> u32 {
    let handle = NEXT_DISPLAY_EVENT_HANDLE.fetch_add(1, Ordering::Relaxed);
    DISPLAY_EVENT_HANDLES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(handle);
    handle
}

fn is_display_event_connection(handle: u32) -> bool {
    handle == handle_for("display_event_connection")
        || DISPLAY_EVENT_HANDLES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&handle)
}

/// `IWindowManager` transaction code for `openSession`.
const IWM_OPEN_SESSION: u32 = 4;

/// Semantic identifiers for the `IWindowSession` methods this broker answers.
///
/// The numeric transaction codes are *not* stable across releases: Android 17
/// inserted `relayout2`/`relayoutAsync2` after `relayout`, moved `remove` from
/// 4 to 3 and dropped `prepareToReplaceWindows`/`setInTouchMode` entirely. The
/// shim therefore asks the loaded framework for its generated
/// `IWindowSession$Stub.TRANSACTION_*` constants and dispatches on these ids,
/// with no fallback table.
const WS_ADD_TO_DISPLAY: u8 = 1;
const WS_ADD_TO_DISPLAY_AS_USER: u8 = 2;
const WS_REMOVE: u8 = 3;
const WS_RELAYOUT: u8 = 4;
const WS_RELAYOUT2: u8 = 5;
/// `relayoutAsync`: the one-way variant `ViewRootImpl` uses when only the
/// layout params changed. It clears `mWinFrame` and waits for the window
/// manager to call back `IWindow.resized` — the same call, without the reply.
const WS_RELAYOUT_ASYNC: u8 = 6;
const WS_RELAYOUT_ASYNC2: u8 = 7;
const WS_OUT_OF_MEMORY: u8 = 8;
const WS_SET_INSETS: u8 = 9;
const WS_FINISH_DRAWING: u8 = 10;
const WS_GET_IN_TOUCH_MODE: u8 = 11;
const WS_PERFORM_HAPTIC_FEEDBACK: u8 = 12;
const WS_ON_RECTANGLE_ON_SCREEN_REQUESTED: u8 = 13;
const WS_GET_WINDOW_ID: u8 = 14;
const WS_POKE_DRAW_LOCK: u8 = 15;
const WS_UPDATE_POINTER_ICON: u8 = 16;
const WS_UPDATE_TAP_EXCLUDE_REGION: u8 = 17;
const WS_UPDATE_INPUT_CHANNEL: u8 = 18;
const WS_CLEAR_TOUCHABLE_REGION: u8 = 19;
const WS_CANCEL_DRAW: u8 = 20;
const WS_MOVE_FOCUS_TO_ADJACENT_WINDOW: u8 = 21;
const WS_GRANT_INPUT_CHANNEL: u8 = 22;
const WS_UPDATE_REQUESTED_VISIBLE_TYPES: u8 = 23;

/// The API-37 `code -> semantic id` table, installed by the host from the
/// loaded framework's own `IWindowSession$Stub`.
///
/// Android 13 support was removed on purpose: there is no legacy default, so a
/// window session transaction is only answered once the host has published the
/// real Android 17 constants. An empty table means "framework not initialised",
/// not "fall back to older numbers".
static WINDOW_SESSION_CODES: std::sync::LazyLock<Mutex<Vec<(u32, u8)>>> =
    std::sync::LazyLock::new(|| Mutex::new(Vec::new()));

/// Map a transaction code to the method this broker answers, if any.
fn window_session_method(code: u32) -> Option<u8> {
    WINDOW_SESSION_CODES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, m)| *m)
}

/// `bool __pengudroid_binder_set_window_session_codes(const u32 *pairs, size_t len)`
///
/// `pairs` is `[code, semantic_id, code, semantic_id, ...]`.
///
/// # Safety
/// `pairs` must point to `len` readable `u32`s.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_window_session_codes(
    pairs: *const u32,
    len: usize,
) -> bool {
    if pairs.is_null() || len == 0 || len % 2 != 0 {
        return false;
    }
    let values = std::slice::from_raw_parts(pairs, len);
    let mut table: Vec<(u32, u8)> = Vec::with_capacity(len / 2);
    for pair in values.chunks_exact(2) {
        let (code, method) = (pair[0], pair[1] as u8);
        if code == 0 || code >= 0x00ff_fffe || method == 0 {
            continue;
        }
        if table.iter().any(|&(c, m)| c == code || m == method) {
            continue;
        }
        table.push((code, method));
    }
    if table.is_empty() {
        return false;
    }
    *WINDOW_SESSION_CODES
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = table;
    true
}

/// A marshalled `android.view.WindowRelayoutResult` from the loaded Android 17
/// framework.
///
/// Android 17 replaced the four separate `relayout` out-parameters
/// (`ClientWindowFrames`, `MergedConfiguration`, `InsetsState`,
/// `InsetsSourceControl[]`) with this single parcelable, so the old reply body
/// no longer lines up with what the client reads.
static WINDOW_RELAYOUT_RESULT: std::sync::LazyLock<std::sync::Mutex<Vec<u8>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

/// The server ends of the input channels handed to the client.
static INPUT_SERVER_FDS: std::sync::LazyLock<std::sync::Mutex<Vec<RawFd>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

/// `IDisplayEventConnection` transaction code for `setVsyncRate`.
const IDEC_SET_VSYNC_RATE: u32 = 2;

/// `IDisplayEventConnection` transaction code for `requestNextVsync` (oneway).
const IDEC_REQUEST_NEXT_VSYNC: u32 = 3;

/// `IDisplayEventConnection` transaction code for `getLatestVsyncEventData`.
/// The interface is native-only AIDL (no Java Stub), so the code is the AIDL
/// declaration order: stealReceiveChannel=1, setVsyncRate=2,
/// requestNextVsync=3, getLatestVsyncEventData=4.
const IDEC_GET_LATEST_VSYNC_EVENT_DATA: u32 = 4;

/// Measured API-37 x86_64 DisplayEventReceiver::Event: a 24-byte header and
/// 200-byte VSync union, including frameTimelinesLength/numberQueuedBuffers.
const DISPLAY_EVENT_SIZE: usize = 224;
/// DisplayEventReceiver::DISPLAY_EVENT_VSYNC, read from libgui's comparison in
/// processPendingEvents (a big-endian fourcc, independent of host byte order).
const DISPLAY_EVENT_VSYNC: u32 = 0x7673_796e;
const VSYNC_FRAME_INTERVAL_NS: i64 = 16_666_666;

struct VsyncTiming {
    interval: i64,
    request_spacing: i64,
}

fn vsync_timing(override_us: Option<i64>, display_ns: Option<i64>) -> VsyncTiming {
    let explicit = override_us.filter(|us| (4_000..=1_000_000).contains(us));
    if explicit.is_none() {
        if let Some(interval) = display_ns.filter(|ns| (4_166_666..=41_666_667).contains(ns)) {
            // One outstanding request per connection. A slow renderer simply
            // requests later; idle time is not a measurement of display Hz.
            return VsyncTiming { interval, request_spacing: interval };
        }
    }
    // Preserve legacy pacing for manual profiles and hosts without a screen hint.
    let interval = explicit.map_or(VSYNC_FRAME_INTERVAL_NS, |us| us * 1_000);
    VsyncTiming { interval, request_spacing: VSYNC_FRAME_INTERVAL_NS.max(interval) / 2 }
}

static VSYNC_TIMING: std::sync::LazyLock<VsyncTiming> = std::sync::LazyLock::new(|| {
    let read = |key| std::env::var(key).ok()?.parse().ok();
    vsync_timing(read("PENGUDROID_VSYNC_INTERVAL_US"), read("PENGUDROID_QT_FRAME_INTERVAL_NS"))
});

fn frame_interval_ns() -> i64 {
    VSYNC_TIMING.interval
}

/// `ILocaleManager` transaction codes.
///
/// `AppCompatDelegate.getApplicationLocales()` goes through the locale service
/// on API 33+, and `LocaleListCompat.wrap(null)` makes `get(0)` NPE — which is
/// exactly how NewPipe's `Localization.getAppLocale()` dies.
const ILM_GET_APPLICATION_LOCALES: u32 = 2;
const ILM_GET_SYSTEM_LOCALES: u32 = 3;

/// A serialized `ProviderInfo` for the `settings` provider.
static PROVIDER_INFO: std::sync::LazyLock<std::sync::Mutex<Vec<u8>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

/// A serialized empty `Bundle`, the reply to `IContentProvider.call`.
///
/// `Settings.NameValueCache` reads `Bundle.getString(VALUE)`; an empty bundle
/// yields null, so `Settings.Global.getInt` falls back to its default.
static EMPTY_BUNDLE: std::sync::LazyLock<std::sync::Mutex<Vec<u8>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

/// Per-key `Bundle` replies for `Settings.Secure/Global/System.getString`.
///
/// The framework asks the `settings` provider with
/// `IContentProvider.call("GET_secure", <key>, …)` and reads
/// `reply.getString("value")`. There is no provider here, so the host installs a
/// marshalled `Bundle` per key with [`__pengudroid_binder_set_setting`].
///
/// A few keys are load-bearing rather than cosmetic: Roblox reads
/// `Settings.Secure.getString(cr, "android_id")` in `ActivitySplash.onCreate`
/// and keeps the result for the whole process, so returning null there is a
/// device that has no identity at all.
static SETTING_ENTRIES: std::sync::LazyLock<std::sync::Mutex<Vec<(String, Vec<u8>)>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

/// API-37 IThermalService codes, unknown until installed from its Stub.
static THERMAL_TRANSACTION_CODES: Mutex<Option<[u32; 11]>> = Mutex::new(None);

/// Install IThermalService$Stub codes in this semantic order:
/// registerThermalEventListener, registerThermalEventListenerWithType,
/// unregisterThermalEventListener, getCurrentTemperatures,
/// getCurrentTemperaturesWithType, registerThermalStatusListener,
/// unregisterThermalStatusListener, getCurrentThermalStatus,
/// getCurrentCoolingDevices, getCurrentCoolingDevicesWithType, getThermalHeadroom.
///
/// `len` must be 11 u32 elements. All codes must be distinct and in
/// 1..0x00ff_fffe. The table is copied and replaced as one unit. False preserves
/// the previous table; no thermal method dispatches before installation.
///
/// # Safety
/// For a non-null pointer and len == 11, `codes` must point to eleven aligned,
/// readable u32s for this call. The pointer is not retained.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_thermal_transactions(
    codes: *const u32,
    len: usize,
) -> bool {
    if codes.is_null() || len != 11 {
        return false;
    }
    let codes: [u32; 11] = std::slice::from_raw_parts(codes, len).try_into().unwrap();
    if codes.iter().any(|&code| code == 0 || code >= 0x00ff_fffe)
        || codes
            .iter()
            .enumerate()
            .any(|(i, code)| codes[..i].contains(code))
    {
        return false;
    }
    *THERMAL_TRANSACTION_CODES
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(codes);
    true
}

/// `IDisplayManager` transaction code for `getDisplayInfo(int)`.
const IDM_GET_DISPLAY_INFO: u32 = 1;

/// Framework-marshalled virtual keyboard InputDevice, including its native map.
static VIRTUAL_INPUT_DEVICE: Mutex<Vec<u8>> = Mutex::new(Vec::new());
/// Framework-marshalled virtual Xbox 360 Controller InputDevice.
static VIRTUAL_GAMEPAD_DEVICE: Mutex<Vec<u8>> = Mutex::new(Vec::new());
// Internal virtual_input::reply semantic IDs, never default wire codes.
const INPUT_OPERATIONS: [u32; 9] = [1, 2, 3, 4, 5, 6, 7, 22, 8];
static INPUT_TRANSACTION_CODES: Mutex<Option<[u32; 9]>> = Mutex::new(None);

/// Install IInputManager$Stub codes in getInputDevice, getInputDeviceIds,
/// isInputDeviceEnabled, enableInputDevice, disableInputDevice, hasKeys,
/// getKeyCodeForKeyLocation, registerInputDevicesChangedListener,
/// getVelocityTrackerStrategy order.
/// `len` must be 9 u32 elements. Only isInputDeviceEnabled may be zero (absent
/// on API 37); zero never dispatches. Other codes must be distinct and in
/// 1..0x00ff_fffe. False preserves the previous table; there is no default.
///
/// # Safety
/// For a non-null pointer and len == 9, `codes` must point to nine aligned,
/// readable u32s for this call. The contents are copied, not retained.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_input_transactions(
    codes: *const u32,
    len: usize,
) -> bool {
    if codes.is_null() || len != 9 {
        return false;
    }
    let codes: [u32; 9] = std::slice::from_raw_parts(codes, len).try_into().unwrap();
    if codes
        .iter()
        .enumerate()
        .any(|(i, &c)| (c == 0 && i != 2) || c >= 0x00ff_fffe)
        || codes
            .iter()
            .enumerate()
            .any(|(i, c)| *c != 0 && codes[..i].contains(c))
    {
        return false;
    }
    *INPUT_TRANSACTION_CODES
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(codes);
    true
}

static AUDIO_FOCUS: crate::audiofocus::AudioFocus = crate::audiofocus::AudioFocus::new();
static CAPTURE_POLICY: crate::audiofocus::CapturePolicy = crate::audiofocus::CapturePolicy::new();
static AUDIO_FOCUS_TRANSACTIONS: Mutex<Option<crate::audiofocus::Transactions>> = Mutex::new(None);

/// `IAudioService` player/recorder lifecycle codes in Stub order:
/// trackPlayer, playerAttributes, playerEvent, releasePlayer, trackRecorder,
/// recorderEvent, releaseRecorder. `AudioTrack`/`AudioRecord` call
/// `trackPlayer`/`trackRecorder` when a stream is opened and get an int
/// player id back; the remaining methods are void. A status-only fallthrough
/// decodes the id as 0, which `PlayerBase` rejects, so the two track methods
/// must answer a real id.
static AUDIO_PLAYER_TRANSACTIONS: Mutex<Option<[u32; 7]>> = Mutex::new(None);

/// Player/recorder ids handed out by the track methods, starting at 1.
static AUDIO_PLAYER_NEXT_ID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(1);

/// Per-service tables of transaction codes that answer with an empty
/// `ParceledListSlice` (`shortcut` and `jobscheduler`). A status-only
/// fallthrough decodes as presence 0 = null slice, and the caller then NPEs
/// on `ParceledListSlice.getList()` (seen for `ShortcutManager.getDynamicShortcuts`
/// and `JobSchedulerImpl.getAllPendingJobs`).
static EMPTY_LIST_SERVICES: Mutex<std::collections::BTreeMap<u32, Vec<u32>>> =
    Mutex::new(std::collections::BTreeMap::new());

/// Install `service`'s empty-`ParceledListSlice` codes from the loaded Stub.
/// Codes must be nonzero, distinct user transaction codes; false preserves
/// the previous table. Until installation the service keeps falling through.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_empty_list_transactions(
    service: *const std::ffi::c_char,
    codes: *const u32,
    len: usize,
) -> bool {
    if service.is_null() || codes.is_null() || len == 0 {
        return false;
    }
    let Ok(name) = (unsafe { std::ffi::CStr::from_ptr(service) }).to_str() else {
        return false;
    };
    let slice = unsafe { std::slice::from_raw_parts(codes, len) };
    if slice.iter().any(|&c| c == 0 || c >= 0x00ff_fffe)
        || slice
            .iter()
            .enumerate()
            .any(|(i, c)| slice[..i].contains(c))
    {
        return false;
    }
    EMPTY_LIST_SERVICES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(handle_for(name), slice.to_vec());
    true
}

/// Per-service tables of transaction codes that answer with a
/// `ParcelFileDescriptor` wrapping a fresh zeroed ashmem region
/// (`graphicsstats`' `requestBufferForProcess`). A status-only fallthrough
/// decodes as presence 0 = null PFD, and the caller then NPEs on
/// `ParcelFileDescriptor.getFd()` (seen for `HardwareRenderer`'s gfx stats
/// buffer).
static FD_SERVICES: Mutex<std::collections::BTreeMap<u32, Vec<u32>>> =
    Mutex::new(std::collections::BTreeMap::new());

/// FDs handed out through `FD_SERVICES` replies, kept open for process
/// lifetime: the client mmaps them after the transaction completes.
static FD_REPLY_FDS: Mutex<Vec<RawFd>> = Mutex::new(Vec::new());

/// `nGetAshmemSize()` in the shipped `libhwui.so` (API 37) returns `0x248`;
/// the client rejects smaller regions with "Ashmem region is too small".
const GFXSTATS_ASHMEM_SIZE: usize = 0x248;

/// Install `service`'s ParcelFileDescriptor-returning codes from the loaded
/// Stub. Codes must be nonzero, distinct user transaction codes; false
/// preserves the previous table. Until installation the service keeps
/// falling through.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_fd_transactions(
    service: *const std::ffi::c_char,
    codes: *const u32,
    len: usize,
) -> bool {
    if service.is_null() || codes.is_null() || len == 0 {
        return false;
    }
    let Ok(name) = (unsafe { std::ffi::CStr::from_ptr(service) }).to_str() else {
        return false;
    };
    let slice = unsafe { std::slice::from_raw_parts(codes, len) };
    if slice.iter().any(|&c| c == 0 || c >= 0x00ff_fffe)
        || slice
            .iter()
            .enumerate()
            .any(|(i, c)| slice[..i].contains(c))
    {
        return false;
    }
    FD_SERVICES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(handle_for(name), slice.to_vec());
    true
}

/// Install request/abandon/unregister/current/setAllowedCapturePolicy/
/// getAllowedCapturePolicy codes from the loaded Stub. All must be nonzero,
/// distinct user codes; false preserves the previous table.
/// Until installation, no focus operation dispatches.
/// The Play Billing service name games bind to (`com.android.vending`). There
/// is no vending process here, so the broker hosts the classic
/// `IInAppBillingService` interface itself and answers from installed tables.
const BILLING_SERVICE: &str = "com.android.vending.billing.IInAppBillingService";

/// One installed reply for a hosted billing transaction code.
enum BillingReply {
    /// An int-returning method (isBillingSupported, consumePurchase, …).
    Int(i32),
    /// A Bundle-returning method (getSkuDetails, getBuyIntent, getPurchases,
    /// …). The payload is the framework-marshalled `Bundle.writeToParcel`
    /// bytes *without* the leading status word: Java AIDL reads a Bundle
    /// return with `Parcel.readBundle()`, which consumes exactly those bytes
    /// after the status word `make_reply` already wrote.
    Bundle(Vec<u8>),
}

/// Per-code replies for the hosted billing interface. Codes arrive from the
/// host, which knows the bundled Play Billing library's AIDL order (the
/// interface's transaction codes are sequential from 1 in declaration order).
static BILLING_REPLIES: Mutex<std::collections::BTreeMap<u32, BillingReply>> =
    Mutex::new(std::collections::BTreeMap::new());

/// The `isBillingSupported` code; its reply echoes the requested apiVersion,
/// which the shim reads out of the request parcel. Zero means not installed.
static BILLING_IS_SUPPORTED: Mutex<u32> = Mutex::new(0);

/// Install the `isBillingSupported` transaction code. The reply is the
/// request's own apiVersion (clamped to what this host supports), matching
/// what vending returns for a supported `inapp`/`subs` query.
#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_billing_is_supported(code: u32) -> bool {
    if code == 0 || code >= 0x00ff_fffe {
        return false;
    }
    *BILLING_IS_SUPPORTED
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = code;
    true
}

/// Install an int reply for a billing transaction code.
#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_billing_int(code: u32, value: i32) -> bool {
    if code == 0 || code >= 0x00ff_fffe {
        return false;
    }
    BILLING_REPLIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(code, BillingReply::Int(value));
    true
}

/// Install a marshalled-`Bundle` reply for a billing transaction code.
///
/// # Safety
/// For a non-null `bytes`, it must point to `len` readable bytes; they are
/// copied and the pointer is not retained.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_billing_bundle(
    code: u32,
    bytes: *const u8,
    len: usize,
) -> bool {
    if code == 0 || code >= 0x00ff_fffe || bytes.is_null() {
        return false;
    }
    let data = unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec();
    BILLING_REPLIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(code, BillingReply::Bundle(data));
    true
}

/// The `IPackageManager.queryIntentServices` code (read from the loaded
/// framework Stub by the host) plus the marshalled `ParceledListSlice` body
/// (presence word *not* included) that answers it when the request's Intent
/// targets `com.android.vending`. Play Billing probes the billing service
/// with `PackageManager.queryIntentServices` before binding; an empty answer
/// is what makes `BillingClient` report "Billing service unavailable" and
/// retry forever.
static VENDING_QUERY: Mutex<Option<(u32, Vec<u8>)>> = Mutex::new(None);

/// Install the `queryIntentServices` reply for vending-targeted requests.
///
/// # Safety
/// For a non-null `bytes`, it must point to `len` readable bytes; they are
/// copied and the pointer is not retained.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_vending_query_reply(
    code: u32,
    bytes: *const u8,
    len: usize,
) -> bool {
    if code == 0 || code >= 0x00ff_fffe || bytes.is_null() || len == 0 {
        return false;
    }
    let data = unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec();
    *VENDING_QUERY.lock().unwrap_or_else(|e| e.into_inner()) = Some((code, data));
    true
}

#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_audio_focus_transactions(
    request: u32,
    abandon: u32,
    unregister: u32,
    current: u32,
    set_capture_policy: u32,
    get_capture_policy: u32,
) -> bool {
    let Some(table) = crate::audiofocus::Transactions::new([
        request,
        abandon,
        unregister,
        current,
        set_capture_policy,
        get_capture_policy,
    ]) else {
        return false;
    };
    *AUDIO_FOCUS_TRANSACTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(table);
    true
}

/// Install trackPlayer/playerAttributes/playerEvent/releasePlayer/
/// trackRecorder/recorderEvent/releaseRecorder codes from the loaded Stub.
/// All must be nonzero, distinct user codes; false preserves the previous
/// table. Until installation none of these methods dispatch.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_audio_player_transactions(
    track_player: u32,
    player_attributes: u32,
    player_event: u32,
    release_player: u32,
    track_recorder: u32,
    recorder_event: u32,
    release_recorder: u32,
) -> bool {
    let codes = [
        track_player,
        player_attributes,
        player_event,
        release_player,
        track_recorder,
        recorder_event,
        release_recorder,
    ];
    if codes.iter().any(|&c| c == 0 || c >= 0x00ff_fffe)
        || codes
            .iter()
            .enumerate()
            .any(|(i, c)| codes[..i].contains(c))
    {
        return false;
    }
    *AUDIO_PLAYER_TRANSACTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(codes);
    true
}

/// A serialized `DisplayInfo` for the default display.
static DISPLAY_INFO: std::sync::LazyLock<std::sync::Mutex<Vec<u8>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

/// A `PackageInfo` reply serialized by the host with the framework's own
/// `PackageInfo.writeToParcel`.
///
/// `LoadedApk.initializeJavaContextClassLoader()` asks `IPackageManager` for the
/// app's `PackageInfo` and refuses to continue when it is null. There is no
/// package manager here, so the host builds the answer from the
/// `ApplicationInfo` it already has; using the framework's writer keeps the
/// parcel layout exactly right instead of hand-rolling a version-specific one.
static PACKAGE_INFO: std::sync::LazyLock<std::sync::Mutex<Vec<u8>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

/// Explicit launcher-component states, keyed by `(package, class)`.
///
/// Android persists these in PackageManager. Keeping them only for the hosted
/// process is sufficient to stop icon managers from repeatedly switching an
/// alias and restarting the foreground activity because the next query has
/// already forgotten the change.
static COMPONENT_ENABLED_SETTINGS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::BTreeMap<(String, String), i32>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));

/// A serialized `ApplicationInfo`, for `IPackageManager.getApplicationInfo`.
static APPLICATION_INFO: std::sync::LazyLock<std::sync::Mutex<Vec<u8>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

/// A serialized `ActivityInfo`, for `IPackageManager.getActivityInfo`.
static ACTIVITY_INFO: std::sync::LazyLock<std::sync::Mutex<Vec<u8>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

struct PackageServiceEntry {
    bytes: Vec<u8>,
    isolated_process: bool,
}

type PackageServiceTable<T> = (u32, std::collections::BTreeMap<String, T>);
static SERVICE_ENTRIES: Mutex<PackageServiceTable<PackageServiceEntry>> =
    Mutex::new((0, std::collections::BTreeMap::new()));
static SERVICE_QUERIES: Mutex<PackageServiceTable<Vec<u8>>> =
    Mutex::new((0, std::collections::BTreeMap::new()));

/// Install a framework-marshalled ResolveInfo list for an action in the hosted package.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_service_query(
    code: u32,
    action: *const u8,
    action_len: usize,
    body: *const u8,
    body_len: usize,
) -> bool {
    if code == 0 || action.is_null() || !(1..=4096).contains(&action_len)
        || body.is_null() || !(4..=128 * 1024).contains(&body_len)
    {
        return false;
    }
    let Ok(action) = std::str::from_utf8(std::slice::from_raw_parts(action, action_len)) else {
        return false;
    };
    let mut replies = SERVICE_QUERIES.lock().unwrap_or_else(|e| e.into_inner());
    if replies.0 != 0 && replies.0 != code {
        return false;
    }
    replies.0 = code;
    replies.1.insert(action.to_owned(), std::slice::from_raw_parts(body, body_len).to_vec());
    true
}

#[derive(Default)]
struct WebViewReplies {
    codes: [u32; 4], // hasSystemFeature, waitForAndGetProvider, current name, current package
    package: Vec<u8>,
    application: Vec<u8>,
    response: Vec<u8>,
}
static WEBVIEW_REPLIES: std::sync::LazyLock<Mutex<WebViewReplies>> =
    std::sync::LazyLock::new(|| Mutex::new(WebViewReplies::default()));

// Keep package and permission queries consistent while the WebView
// provider is being prepared lazily.
fn published_webview(
    name: Option<&str>,
) -> Option<std::sync::MutexGuard<'static, WebViewReplies>> {
    if name != Some("com.android.webview") {
        return None;
    }
    let provider = WEBVIEW_REPLIES.lock().unwrap_or_else(|e| e.into_inner());
    (!provider.package.is_empty()).then_some(provider)
}

/// Marshalled `ProviderInfo`s, keyed by class name, plus `auth:`-prefixed
/// entries keyed by authority for `resolveContentProvider` (code 41).
static PROVIDER_ENTRIES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));

/// `flat_binder_object.type` for a handle that belongs to another process.
///
/// `B_PACK_CHARS('s', 'h', '*', <low byte>)`; the low byte is the value the
/// Android UAPI calls `BINDER_TYPE_HANDLE` (`0x85` in this build). The value was
/// read out of libbinder's own object-type comparisons rather than guessed.
const BINDER_TYPE_HANDLE: u32 = 0x7368_2A85;

/// `flat_binder_object.type` for a file descriptor.
///
/// `B_PACK_CHARS('f', 'd', '*', BINDER_TYPE_FD)`; the low byte is `0x85` in
/// this build, the same one `BINDER_TYPE_HANDLE` uses.
const BINDER_TYPE_FD: u32 = 0x6664_2A85;

/// Stability recorded for a `flat_binder_object` the broker hands out.
///
/// libbinder only recognises the bitmasks 3 (vendor), 0xc (system) and 0x3f;
/// a system-context client rejects anything else.
const BINDER_STABILITY_SYSTEM: u32 = 0xc;

/// `struct binder_transaction_data` on a 64-bit kernel.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TransactionData {
    target_handle: u32,
    _pad0: u32,
    cookie: u64,
    code: u32,
    flags: u32,
    sender_pid: i32,
    sender_euid: u32,
    data_size: u64,
    offsets_size: u64,
    data_ptr: u64,
    offsets_ptr: u64,
}

/// `struct binder_write_read` on a 64-bit kernel.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WriteRead {
    write_size: u64,
    write_consumed: u64,
    write_buffer: u64,
    read_size: u64,
    read_consumed: u64,
    read_buffer: u64,
}

/// Write a diagnostic line straight to stderr, stamped with the monotonic clock.
///
/// Logging must not re-enter the JVM (it would call back into binder), so this
/// deliberately uses `write(2)` only.
///
/// The stamp matters because the interesting questions are *ordering*
/// questions — "was the relayout reply written before or after the tap?", "did
/// the window's frame collapse between two probes?" — and the apphost's probe
/// output and this trace come from the same process, so one monotonic clock
/// lines them up exactly.
/// Milliseconds on `CLOCK_MONOTONIC`. The apphost stamps its probe lines with
/// the same clock, so the two logs can be aligned exactly.
pub(crate) fn monotonic_ms() -> u128 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid `timespec`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u128 * 1000 + ts.tv_nsec as u128 / 1_000_000
}

/// Nanoseconds on `CLOCK_MONOTONIC` — the same clock `System.nanoTime()` reads,
/// which is what vsync timestamps must be on.
pub(crate) fn monotonic_ns() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid `timespec`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
}

unsafe fn diag(line: &str) {
    let stamp = format!("[+{} ms] {line}", monotonic_ms());
    libc::write(2, stamp.as_ptr() as *const c_void, stamp.len());
}

fn trace_enabled() -> bool {
    std::env::var_os("PENGUDROID_TRACE_BINDER").is_some()
}

/// Whether `path` names one of Android's binder devices.
pub(crate) fn is_binder_device(path: &[u8]) -> bool {
    matches!(
        path,
        b"/dev/binder"
            | b"/dev/binderfs/binder"
            | b"/dev/hwbinder"
            | b"/dev/vndbinder"
            | b"/dev/binderfs/hwbinder"
            | b"/dev/binderfs/vndbinder"
    )
}

/// Open the emulated device, returning a fd, or `None` if `path` is not a
/// binder device.
///
/// The fd is shared: `libbinder` opens the device once per process, so a
/// second open returns the same descriptor.
pub fn open_device(path: &[u8]) -> Option<RawFd> {
    if !is_binder_device(path) {
        return None;
    }
    let existing = BINDER_FD.load(Ordering::Relaxed);
    if existing >= 0 {
        return Some(existing);
    }
    let name = b"pengudroid-binder\0";
    // SAFETY: the name is NUL-terminated; the flags are the documented ones.
    let fd = unsafe { libc::memfd_create(name.as_ptr() as *const libc::c_char, libc::MFD_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    // SAFETY: `fd` is a fresh memfd.
    if unsafe { libc::ftruncate(fd, MAP_SIZE as libc::off_t) } != 0 {
        unsafe { libc::close(fd) };
        return None;
    }
    BINDER_FD.store(fd, Ordering::Relaxed);
    Some(fd)
}

/// Whether `fd` is the emulated device.
pub fn is_device(fd: RawFd) -> bool {
    fd >= 0 && fd == BINDER_FD.load(Ordering::Relaxed)
}

/// Handle an ioctl on the emulated device.
///
/// Returns `Some(result)` when handled (the value the ioctl returns), or
/// `None` when the request is unknown, in which case the caller forwards it.
///
/// # Safety
/// `arg` must be null or a pointer valid for the request being issued.
pub unsafe fn ioctl(fd: RawFd, request: c_ulong, arg: *mut c_void) -> Option<c_int> {
    if !is_device(fd) {
        return None;
    }
    match request {
        BINDER_VERSION => {
            if arg.is_null() {
                return Some(-1);
            }
            *(arg as *mut c_int) = BINDER_CURRENT_PROTOCOL_VERSION;
            Some(0)
        }
        BINDER_SET_MAX_THREADS | BINDER_SET_CONTEXT_MGR | BINDER_THREAD_EXIT => Some(0),
        BINDER_WRITE_READ => {
            if arg.is_null() {
                return Some(-1);
            }
            Some(handle_write_read(arg as *mut WriteRead))
        }
        _ => Some(0),
    }
}

/// Payload size of a write-side command, or `None` when it is unknown.
///
/// Binder commands are ioctl-encoded (`_IOW('c', nr, type)`), so the payload
/// size is part of the command word itself: bits 16..30. Deriving it from there
/// is what keeps the stream aligned — a hand-written table silently desyncs the
/// moment a command carries a different argument type than expected (which is
/// exactly how `BC_TRANSACTION_SG` used to swallow the next transaction).
fn command_payload(cmd: u32) -> Option<u64> {
    if (cmd >> 8) & 0xff != u32::from(b'c') {
        return None;
    }
    let direction = cmd >> 30;
    let size = ((cmd >> 16) & 0x3fff) as u64;
    match direction {
        0 if size == 0 => Some(0),
        1 if size <= 4096 => Some(size),
        _ => None,
    }
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_ne_bytes());
}

fn push_transaction(out: &mut Vec<u8>, tr: &TransactionData) {
    out.extend_from_slice(unsafe {
        std::slice::from_raw_parts(
            tr as *const TransactionData as *const u8,
            std::mem::size_of::<TransactionData>(),
        )
    });
}

/// Focus and explicit visibility requests from the Android framework.
#[derive(Clone, Copy, Debug)]
enum ImeEvent {
    Focus {
        input_type: i32,
        soft_input_mode: i32,
    },
    Visibility(bool),
}

static IME_EVENTS: Mutex<Vec<ImeEvent>> = Mutex::new(Vec::new());

fn note_ime_event(event: ImeEvent) {
    let mut queue = IME_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    // Only the newest state matters.
    queue.clear();
    queue.push(event);
}

/// Pop the newest input-method event.
///
/// Writes `[0, input_type, soft_input_mode]` for focus or `[1, visible, 0]`
/// for an InsetsController request. Returns `0` on success, `-1` if empty.
///
/// # Safety
/// `out` must point at three writable `i32`s.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_take_ime_event_v2(out: *mut i32) -> i32 {
    if out.is_null() {
        return -1;
    }
    let event = IME_EVENTS.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let words = match event {
        Some(ImeEvent::Focus {
            input_type,
            soft_input_mode,
        }) => [0, input_type, soft_input_mode],
        Some(ImeEvent::Visibility(visible)) => [1, i32::from(visible), 0],
        None => return -1,
    };
    std::ptr::copy_nonoverlapping(words.as_ptr(), out, words.len());
    0
}

// This broker uses the Binder protocol v8 wire layout on both ARM64 and
// ARMv7 (32-bit userland on a 64-bit kernel), not the Rust pointer width.
const BINDER_OBJECT_WITH_STABILITY_SIZE: usize = 28;

fn start_input_requests_ime_policy(reason: i32, input_type: i32, soft_input_mode: i32) -> bool {
    // StartInputReason.APP_CALLED_RESTART_INPUT_API only recreates the
    // connection. EditText can call this after the first character, including
    // while the window advertises STATE_ALWAYS_HIDDEN for its initial focus.
    if reason == 4 {
        return false;
    }
    let window_asks_to_hide = matches!(soft_input_mode & 0x0f, 2 | 3);
    // SCHEDULED_CHECK_FOCUS and CHECK_FOCUS are view checks in the current
    // window. Its focus-entry mode must not hide an already served editor.
    // Losing the editor and actual window transitions still run the policy.
    !(matches!(reason, 3 | 5) && input_type > 0 && window_asks_to_hide)
}

/// Answer a `com.android.internal.view.IInputMethodManager` transaction.
///
/// Transaction codes are those of the Android 17 `Stub$Proxy`, read from the
/// loaded framework. Android 17 routes show/hide through
/// `InputMethodManagerGlobal`, which first has to `addClient` and then
/// `startInputOrWindowGainedFocus` on every focus change; failing those
/// makes the whole `InputMethodManager` inert, which is why applications
/// could never drive the keyboard themselves.
fn input_method_transaction(tr: &TransactionData, parcel: &mut Vec<u8>, objects: &mut Vec<u64>) -> bool {
    if tr.target_handle != handle_for("input_method") && tr.target_handle != handle_for("ime_tracker") {
        return false;
    }
    let data: &[u8] = if tr.data_ptr != 0 && tr.data_size > 0 {
        unsafe { std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize) }
    } else {
        &[]
    };
    if tr.target_handle == handle_for("ime_tracker") {
        // IImeTracker is bookkeeping only: every method is `void` except
        // `waitUntilNoPendingRequests(future, ...)`, whose `AndroidFuture`
        // completes when the caller is told nothing is pending. An empty
        // success reply leaves that future for the framework's own timeout,
        // which is harmless; the rest answer with a plain status word.
        parcel.clear();
        parcel.extend_from_slice(&0u32.to_ne_bytes());
        if trace_enabled() {
            unsafe { diag(&format!("[binder] ime_tracker code={} -> ok\n", tr.code)) };
        }
        return true;
    }
    match tr.code {
        1 => {
            // addClient(IInputMethodClient, IRemoteInputConnection, int uid)
            parcel.clear();
            parcel.extend_from_slice(&0u32.to_ne_bytes());
            true
        }
        8 => {
            // startInputOrWindowGainedFocus(startInputReason, IInputMethodClient,
            //   IBinder windowToken, softInputMode, windowFlags, windowState,
            //   EditorInfo, IRemoteInputConnection, IRemoteAccessibilityInputConnection,
            //   IRemoteComputerControlInputConnection, unverifiedUserId, flags,
            //   ResultReceiver, needsToReport, startInputFlags)
            //
            // Walk the typed `EditorInfo`: the binder objects and the two
            // ints before it are fixed-size, so the `inputType` can be read
            // at a known offset once the interface token and the first
            // arguments are accounted for.
            if let Some((reason, input_type, soft_input_mode)) = parse_start_input(data) {
                let update = start_input_requests_ime_policy(reason, input_type, soft_input_mode);
                if update {
                    note_ime_event(ImeEvent::Focus { input_type, soft_input_mode });
                }
                if trace_enabled() || matches!(soft_input_mode & 0x0f, 2 | 3) {
                    unsafe {
                        diag(&format!(
                            "[binder] input_method startInputOrWindowGainedFocus reason={reason} input_type={input_type} soft_input_mode={soft_input_mode:#x} update_visibility={update}\n"
                        ))
                    };
                }
            }
            parcel.clear();
            parcel.extend_from_slice(&0u32.to_ne_bytes());
            true
        }
        34 => {
            // getImeTrackerService() -> IImeTracker
            parcel.clear();
            parcel.extend_from_slice(&0u32.to_ne_bytes());
            push_flat_handle(parcel, objects, handle_for("ime_tracker"));
            true
        }
        21 => {
            // reportPerceptible(IBinder, boolean)
            parcel.clear();
            parcel.extend_from_slice(&0u32.to_ne_bytes());
            true
        }
        20 => {
            // getInputMethodWindowVisibleHeight(IInputMethodClient) -> int
            parcel.clear();
            parcel.extend_from_slice(&0u32.to_ne_bytes());
            parcel.extend_from_slice(&0i32.to_ne_bytes());
            true
        }
        3 | 4 => {
            // getInputMethodList / getEnabledInputMethodList -> InputMethodInfoSafeList
            // InputMethodInfoSafeList.empty() writes a null blob, not an array.
            // A zero length is a non-null blob and readBlob then expects a storage tag.
            parcel.clear();
            parcel.extend_from_slice(&0i32.to_ne_bytes()); // success
            parcel.extend_from_slice(&1i32.to_ne_bytes()); // typed object present
            parcel.extend_from_slice(&(-1i32).to_ne_bytes()); // null blob
            true
        }
        _ => {
            if trace_enabled() {
                unsafe { diag(&format!("[binder] input_method unhandled code={}\n", tr.code)) };
            }
            false
        }
    }
}

/// Read `(startInputReason, EditorInfo.inputType, softInputMode)` from a
/// `startInputOrWindowGainedFocus` request parcel.
///
/// Layout after the 12-byte libbinder header and the String16 interface token:
/// int reason, IInputMethodClient binder, IBinder windowToken, int
/// softInputMode, int windowFlags, int windowState, then `EditorInfo` as a
/// typed parcelable (presence word + `EditorInfo` fields: inputType,
/// imeOptions, packageName String16, ...). The binder objects are 24 bytes
/// plus the 4-byte stability word each.
fn parse_start_input(data: &[u8]) -> Option<(i32, i32, i32)> {
    let word = |at: usize| -> Option<i32> {
        Some(i32::from_ne_bytes(data.get(at..at + 4)?.try_into().ok()?))
    };
    // Skip the token.
    let token_len = usize::try_from(word(12)?).ok()?;
    if token_len > 512 {
        return None;
    }
    let at = (16 + 2 * (token_len + 1)).next_multiple_of(4);
    let reason = word(at)?;
    let at = at + 4 + 2 * BINDER_OBJECT_WITH_STABILITY_SIZE;
    let soft_input_mode = word(at)?;
    // softInputMode, windowFlags, windowState, then typed EditorInfo.
    let input_type = match word(at + 12)? {
        0 => -1,
        1 => word(at + 16)?,
        _ => return None,
    };
    Some((reason, input_type, soft_input_mode))
}

/// `IWindowSession.updateRequestedVisibleTypes(IWindow, int, ImeTracker.Token)`.
fn parse_requested_ime_visibility(data: &[u8]) -> Option<bool> {
    const IME: u32 = 1 << 3; // WindowInsets.Type.ime()
    // AIDL header: three native words plus the padded String16 descriptor.
    const DESCRIPTOR: &str = "android.view.IWindowSession";
    let binder = (16 + 2 * (DESCRIPTOR.len() + 1)).next_multiple_of(4);
    if u32::from_ne_bytes(data.get(binder..binder + 4)?.try_into().ok()?) != BINDER_TYPE_BINDER {
        return None;
    }
    let types_at = binder + BINDER_OBJECT_WITH_STABILITY_SIZE;
    let types = u32::from_ne_bytes(data.get(types_at..types_at + 4)?.try_into().ok()?);
    Some(types & IME != 0)
}

/// A reply prepared for one synchronous transaction.
struct Reply {
    parcel: Vec<u8>,
    objects: Vec<u64>,
    flags: u32,
}

impl Reply {
    fn unknown_transaction(tr: &TransactionData, reason: &str) -> Self {
        unsafe {
            diag(&format!(
                "[binder] UNKNOWN_TRANSACTION target={} ({}) code={}: {reason}\n",
                tr.target_handle,
                name_for_handle(tr.target_handle)
                    .as_deref()
                    .unwrap_or("service_manager"),
                tr.code,
            ));
        }
        Self {
            parcel: UNKNOWN_TRANSACTION.to_ne_bytes().to_vec(),
            objects: Vec::new(),
            flags: TF_STATUS_CODE,
        }
    }
}

/// Keep native replies byte-for-byte; a missing reply is not a software codec.
fn codec2_dispatch_reply(tr: &TransactionData, reply: Option<(Vec<u8>, Vec<u64>)>) -> Reply {
    let Some((parcel, objects)) = reply else {
        return Reply::unknown_transaction(
            tr,
            "native Codec2 dispatch failed; no fabricated reply",
        );
    };
    if trace_enabled() {
        unsafe {
            diag(&format!(
                "[binder]   -> codec2 service code {} ({} bytes, {} objects)\n",
                tr.code,
                parcel.len(),
                objects.len()
            ));
        }
    }
    Reply {
        parcel,
        objects,
        flags: 0,
    }
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let mut s = String::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        let u = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
        i += 2;
        if u != 0 {
            s.push(char::from_u32(u as u32).unwrap_or('\u{fffd}'));
        }
    }
    s
}

/// Decode the last `String16` in a parcel.
///
/// A `String16` is `[u32 char_count][utf16 chars][nul][pad to 4]`, and the
/// service name is the final argument of `getService`/`checkService`, so
/// scanning backwards for the length whose string ends exactly at the end of
/// the parcel identifies it unambiguously.
fn last_string16(data: &[u8]) -> Option<String> {
    let n = data.len();
    if n < 8 {
        return None;
    }
    let mut pos = (n - 4) & !3;
    loop {
        if pos + 4 <= n {
            let l = u32::from_ne_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
                as usize;
            let end = pos + 4 + l * 2;
            if l > 0 && l <= 512 && end + 2 <= n && ((end + 2 + 3) & !3) == n {
                return Some(decode_utf16le(&data[pos + 4..end]));
            }
        }
        if pos < 4 {
            return None;
        }
        pos -= 4;
    }
}

/// Stable handle for a service name.
fn handle_for(name: &str) -> u32 {
    let mut map = SERVICE_HANDLES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(h) = map.get(name) {
        return *h;
    }
    let h = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    map.insert(name.to_string(), h);
    h
}

fn push_flat_handle(parcel: &mut Vec<u8>, objects: &mut Vec<u64>, handle: u32) {
    objects.push(parcel.len() as u64);
    parcel.extend_from_slice(&BINDER_TYPE_HANDLE.to_ne_bytes());
    parcel.extend_from_slice(&0x7fu32.to_ne_bytes()); // flags
    parcel.extend_from_slice(&handle.to_ne_bytes());
    parcel.extend_from_slice(&0u32.to_ne_bytes()); // alignment
    parcel.extend_from_slice(&0u64.to_ne_bytes()); // cookie
                                                   // Android 12+ writes the binder's stability right after the object and
                                                   // `Parcel::finishUnflattenBinder` reads it back. libbinder accepts only the
                                                   // bitmask values 3 (vendor), 0xc (system) and 0x3f; a `handle` handed to a
                                                   // system-context client must be 0xc, otherwise every transaction fails with
                                                   // "Cannot do a user transaction on a vendor stability binder ... in a
                                                   // system stability context".
    parcel.extend_from_slice(&BINDER_STABILITY_SYSTEM.to_ne_bytes());
}

/// Encode our own reply from the AIDL schema. New clients read a typed Service
/// union (tag 0) containing a typed, size-delimited ServiceWithMetadata.
fn push_service_reply(
    parcel: &mut Vec<u8>,
    objects: &mut Vec<u64>,
    handle: Option<u32>,
    metadata: bool,
) {
    let size_at = if metadata {
        for value in [1u32, 0, 1] {
            parcel.extend_from_slice(&value.to_ne_bytes());
        }
        let at = parcel.len();
        parcel.extend_from_slice(&0u32.to_ne_bytes());
        Some(at)
    } else {
        None
    };
    if let Some(handle) = handle {
        push_flat_handle(parcel, objects, handle);
    } else {
        parcel.extend_from_slice(&BINDER_TYPE_BINDER.to_ne_bytes());
        parcel.extend_from_slice(&0x7fu32.to_ne_bytes());
        parcel.extend_from_slice(&[0u8; 16]);
    }
    if let Some(at) = size_at {
        parcel.extend_from_slice(&0u32.to_ne_bytes()); // isLazyService = false
        let size = (parcel.len() - at) as u32;
        parcel[at..at + 4].copy_from_slice(&size.to_ne_bytes());
    }
}

/// Append a `flat_binder_object` of type `BINDER_TYPE_FD`.
///
/// `Parcel::writeFileDescriptor` writes the descriptor number in the `handle`
/// slot and, unlike `writeStrongBinder`, no stability word follows: the
/// stability is only written for binder objects.
fn push_flat_fd(parcel: &mut Vec<u8>, objects: &mut Vec<u64>, fd: RawFd) {
    objects.push(parcel.len() as u64);
    parcel.extend_from_slice(&BINDER_TYPE_FD.to_ne_bytes());
    parcel.extend_from_slice(&0x7fu32.to_ne_bytes()); // flags
    parcel.extend_from_slice(&(fd as u32).to_ne_bytes()); // handle = fd
    parcel.extend_from_slice(&0u32.to_ne_bytes()); // alignment
    parcel.extend_from_slice(&0u64.to_ne_bytes()); // cookie
}

/// Build the reply to an `IContentProvider` transaction.
///
/// There is no real provider behind the handle, so every method answers with the
/// "nothing here" value its client expects: a zero-row cursor for `query`, an
/// empty `Bundle` for `call`, `0` rows for the mutators. The shapes come from
/// `ContentProviderNative.onTransact` and `ContentProviderProxy` in this
/// framework.jar, not from guesswork.
fn provider_reply(code: u32, data: Option<&[u8]>, parcel: &mut Vec<u8>, objects: &mut Vec<u64>) {
    // The status word was already written by `make_reply`; writing another one
    // here shifts every result by four bytes, which turns the `call` reply's
    // `Bundle` into an empty one (`readBundle` reads the extra zero as a length)
    // and makes `Settings.NameValueCache.getStringsForPrefix` NPE on a null map.
    match code {
        ICP_QUERY => {
            // `[presence=1][BulkCursorDescriptor]`. The descriptor is
            //   writeStrongBinder(cursor)
            //   writeStringArray(columnNames)
            //   writeInt(wantsAllOnMoveCalls)
            //   writeInt(count)
            //   writeInt(window != null) [+ CursorWindow]
            // `BulkCursorToCursorAdaptor.getCount()` returns the descriptor's
            // `count` without touching the binder, so a count of 0 makes every
            // `moveToNext()` return false and the window is never requested.
            parcel.extend_from_slice(&1u32.to_ne_bytes());
            push_flat_handle(parcel, objects, handle_for("empty_cursor"));
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // no column names
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // wantsAllOnMoveCalls
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // count
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // no window
        }
        ICP_CALL => {
            // Android's getStringsForPrefix accepts null as an unsupported
            // list request and returns an empty map. Never reuse a scalar
            // Bundle here: getSerializable("value") expects a HashMap.
            if data.is_some_and(|data| parcel_contains_string16(data, "LIST_config")) {
                parcel.extend_from_slice(&(-1i32).to_ne_bytes());
                return;
            }
            // `Settings.NameValueCache` calls with the key as the `arg`
            // argument and reads `bundle.getString("value")`; `getStringsForPrefix`
            // asks for a prefix instead and expects a `HashMap` under "value".
            // Match the parcel against the keys the host installed rather than
            // trying to parse the AIDL argument order.
            let matched = data.and_then(|data| {
                let entries = SETTING_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
                entries
                    .iter()
                    .find(|(key, _)| parcel_contains_string16(data, key))
                    .map(|(_, bytes)| bytes.clone())
            });
            match matched {
                Some(bytes) if !bytes.is_empty() => parcel.extend_from_slice(&bytes),
                _ => {
                    let bundle = EMPTY_BUNDLE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if bundle.is_empty() {
                        parcel.extend_from_slice(&(-1i32).to_ne_bytes()); // null Bundle
                    } else {
                        parcel.extend_from_slice(&bundle);
                    }
                }
            }
        }
        ICP_GET_TYPE => parcel.extend_from_slice(&(-1i32).to_ne_bytes()), // null String
        ICP_INSERT | ICP_CANONICALIZE | ICP_UNCANONICALIZE => {
            // `Uri.writeToParcel(null)` is a presence int.
            parcel.extend_from_slice(&0u32.to_ne_bytes());
        }
        ICP_DELETE | ICP_UPDATE | ICP_BULK_INSERT | ICP_CHECK_URI_PERMISSION => {
            parcel.extend_from_slice(&0u32.to_ne_bytes());
        }
        ICP_OPEN_FILE | ICP_OPEN_ASSET_FILE | ICP_OPEN_TYPED_ASSET_FILE => {
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // no fd
        }
        ICP_APPLY_BATCH | ICP_GET_STREAM_TYPES => {
            parcel.extend_from_slice(&(-1i32).to_ne_bytes()); // null array
        }
        ICP_CREATE_CANCELATION_SIGNAL => {
            push_flat_handle(parcel, objects, handle_for("empty_cursor"));
        }
        ICP_REFRESH => parcel.extend_from_slice(&(-1i32).to_ne_bytes()), // false
        _ => {}
    }
    if trace_enabled() {
        unsafe { diag(&format!("[binder]   -> provider code {code}\n")) };
    }
}

/// Build the reply to an `IWindowSession` transaction.
///
/// The session drives the hosted ViewRoot. Its root SurfaceControl keeps
/// the same identity across relayout; a different window must not alias it.
fn window_session_reply(code: u32, data: &[u8], parcel: &mut Vec<u8>, objects: &mut Vec<u64>) {
    match window_session_method(code) {
        Some(WS_ADD_TO_DISPLAY_AS_USER) => {
            add_to_display_reply(parcel, objects);
        }
        Some(WS_GET_IN_TOUCH_MODE) | Some(WS_PERFORM_HAPTIC_FEEDBACK) => {
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // false / no feedback
        }
        Some(WS_RELAYOUT) => {
            // Android 17 `IWindowSession.relayout`:
            //   `int relayout(..., out @nullable WindowRelayoutResult outRelayoutResult,
            //                  out SurfaceControl outSurface)`
            // The reply is `[result][presence][WindowRelayoutResult][SurfaceControl]`.
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // result
            push_window_relayout_result(parcel);
            push_surface_control_reply(parcel, objects, surface_control::root(data).id);
        }
        Some(WS_RELAYOUT2) => {
            // `int relayout2(..., in SurfaceControl surface,
            //                out @nullable WindowRelayoutResult)`
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // result
            push_window_relayout_result(parcel);
        }
        Some(WS_OUT_OF_MEMORY) | Some(WS_CANCEL_DRAW) | Some(WS_MOVE_FOCUS_TO_ADJACENT_WINDOW) => {
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // false
        }
        Some(WS_GET_WINDOW_ID) => {
            push_flat_handle(parcel, objects, handle_for("window_token"));
        }
        Some(WS_GRANT_INPUT_CHANNEL) => {
            // `@nullable InputChannel grantInputChannel(...)`
            push_input_channel_present(parcel, objects);
        }
        Some(WS_REMOVE) => surface_control::remove_root(data),
        Some(WS_SET_INSETS)
        | Some(WS_FINISH_DRAWING)
        | Some(WS_ON_RECTANGLE_ON_SCREEN_REQUESTED)
        | Some(WS_POKE_DRAW_LOCK)
        | Some(WS_UPDATE_POINTER_ICON)
        | Some(WS_UPDATE_TAP_EXCLUDE_REGION)
        | Some(WS_UPDATE_INPUT_CHANNEL)
        | Some(WS_CLEAR_TOUCHABLE_REGION)
        | Some(WS_UPDATE_REQUESTED_VISIBLE_TYPES) => {
            // Everything else is `oneway void` (or `void`): the status word that
            // `make_reply` already wrote is the whole reply.
        }
        _ => {}
    }
    if trace_enabled() {
        unsafe {
            diag(&format!(
                "[binder]   -> window session code {code} ({:?}) reply={} object(s)\n",
                window_session_method(code),
                objects.len()
            ))
        };
    }
}

/// The marshalled `WindowRelayoutResult` the host installed from the loaded
/// Android 17 framework. There is no hand-written fallback.
fn window_relayout_result() -> Option<Vec<u8>> {
    let bytes = WINDOW_RELAYOUT_RESULT
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if bytes.is_empty() {
        None
    } else {
        Some(bytes.clone())
    }
}

/// Emit an AIDL `out @nullable WindowRelayoutResult`.
fn push_window_relayout_result(parcel: &mut Vec<u8>) {
    match window_relayout_result() {
        Some(result) => {
            parcel.extend_from_slice(&1u32.to_ne_bytes()); // present
            parcel.extend_from_slice(&result);
        }
        None => {
            if trace_enabled() {
                unsafe { diag("[binder]   window reply: NO WindowRelayoutResult installed\n") };
            }
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // absent
        }
    }
}

/// The `out SurfaceControl` half of `relayout`.
///
/// `SurfaceControl.readFromParcel` reads the Java-side header and then
/// `SurfaceControl::readFromParcel`'s
/// `[client][handle][layerId][transformHint][w][h][format]`.
fn push_surface_control_reply(parcel: &mut Vec<u8>, objects: &mut Vec<u64>, layer_id: u32) {
    parcel.extend_from_slice(&1u32.to_ne_bytes()); // present
                                                   // `SurfaceControl.readFromParcel` starts with `readString8`.
    push_string8(parcel, "pengudroid");
    parcel.extend_from_slice(&1280i32.to_ne_bytes()); // width
    parcel.extend_from_slice(&720i32.to_ne_bytes()); // height
    parcel.extend_from_slice(&1i32.to_ne_bytes()); // hasNativeObject
    push_flat_handle(parcel, objects, handle_for("surface_composer_client"));
    push_flat_handle(parcel, objects, layer_id);
    parcel.extend_from_slice(&layer_id.to_ne_bytes());
    parcel.extend_from_slice(&0u32.to_ne_bytes()); // transformHint
    parcel.extend_from_slice(&1280u32.to_ne_bytes()); // width
    parcel.extend_from_slice(&720u32.to_ne_bytes()); // height
    parcel.extend_from_slice(&1u32.to_ne_bytes()); // format: RGBA_8888
}

/// Write one `android.view.InputChannel` the way Android 17's native code does.
///
/// Source of truth, no guessing: `libinput.so`'s
/// `android::os::InputChannelCore::writeToParcel` (disassembled) and
/// `android_view_InputChannel_nativeWriteToParcel` in `libandroid_runtime.so`.
///
/// Android 17's AIDL C++ backend prefixes every parcelable with its own byte
/// length, so that a reader can skip fields a newer writer added:
///
/// ```text
/// int32      isInitialized = 1     written by nativeWriteToParcel
/// int32      coreSize              bytes from coreSize through the end
/// String16   name                  writeUtf8AsUtf16
/// int32      parcelablePresent=1   `Parcel::writeData(const Parcelable&)`
///                                  (`kNonNullParcelableFlag`)
/// int32      hasComm = 0           ParcelFileDescriptor (writeParcelable)
/// flat fd                          BINDER_TYPE_FD, flags=0, cookie=1
/// flat token                       writeStrongBinder(nullptr): binder == 0,
///                                  so no offset-table entry is recorded
/// ```
///
/// Missing `coreSize` was the whole reason the client logged
/// `channel '' ... socket (-1)`: the reader treats the next word as a size and
/// bails out with `BAD_VALUE` when it is smaller than 4. The
/// `kNonNullParcelableFlag` word is the second half of the same story: without
/// it `readData(Parcelable*)` returns `UNEXPECTED_NULL` and the descriptor is
/// never read.
fn push_input_channel_core(parcel: &mut Vec<u8>, objects: &mut Vec<u64>, name: &str, fd: RawFd) {
    parcel.extend_from_slice(&1i32.to_ne_bytes()); // isInitialized
    let size_at = parcel.len();
    parcel.extend_from_slice(&0i32.to_ne_bytes()); // coreSize placeholder
    parcel.extend_from_slice(&string16(name));
    parcel.extend_from_slice(&1i32.to_ne_bytes()); // kNonNullParcelableFlag
    parcel.extend_from_slice(&0i32.to_ne_bytes()); // ParcelFileDescriptor.hasComm
    objects.push(parcel.len() as u64);
    parcel.extend_from_slice(&BINDER_TYPE_FD.to_ne_bytes());
    parcel.extend_from_slice(&0u32.to_ne_bytes()); // flags
    parcel.extend_from_slice(&(fd as u32).to_ne_bytes()); // handle = fd
    parcel.extend_from_slice(&0u32.to_ne_bytes()); // alignment
    parcel.extend_from_slice(&1u64.to_ne_bytes()); // cookie: takeOwnership
                                                   // `IBinder token` is null: the client only hands it back to a window manager,
                                                   // which PenguDroid does not have. `writeStrongBinder` emits the object and
                                                   // then its stability word (`finishFlattenBinder`), so the null token is 28
                                                   // bytes, not 24.
    parcel.extend_from_slice(&BINDER_TYPE_BINDER.to_ne_bytes());
    parcel.extend_from_slice(&0u32.to_ne_bytes()); // flags
    parcel.extend_from_slice(&0u32.to_ne_bytes()); // binder == 0
    parcel.extend_from_slice(&0u32.to_ne_bytes()); // alignment
    parcel.extend_from_slice(&0u64.to_ne_bytes()); // cookie
    parcel.extend_from_slice(&0u32.to_ne_bytes()); // stability repr (null binder)
    let size = (parcel.len() - size_at) as u32;
    parcel[size_at..size_at + 4].copy_from_slice(&size.to_ne_bytes());
}

/// Emit `[presence][InputChannel]` for an AIDL parcelable out value.
fn push_input_channel_present(parcel: &mut Vec<u8>, objects: &mut Vec<u64>) {
    match input_channel_pair() {
        Some((client, server)) if std::env::var_os("PENGUDROID_NO_INPUT_CHANNEL").is_none() => {
            // `F_GETFD` proves the descriptor is open at reply-build time; if it
            // were -1 here, the client would fail the same way for a different
            // reason and we would be looking in the wrong place.
            let open = unsafe { libc::fcntl(client, libc::F_GETFD) };
            if trace_enabled() {
                unsafe {
                    diag(&format!(
                        "[binder]   input channel client={client} server={server} F_GETFD={open}\n"
                    ))
                };
            }
            INPUT_SERVER_FDS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(server);
            parcel.extend_from_slice(&1u32.to_ne_bytes()); // present
            push_input_channel_core(parcel, objects, "pengudroid", client);
        }
        Some((client, server)) => {
            // Keep both ends alive so the socketpair does not become an EOF
            // storm, but tell the client there is no channel.
            let mut fds = INPUT_SERVER_FDS.lock().unwrap_or_else(|e| e.into_inner());
            fds.push(server);
            fds.push(client);
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // absent
        }
        None => {
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // absent
        }
    }
}

/// Build the reply to `IWindowSession.addToDisplayAsUser`.
///
/// The status word is already in `parcel`. Android 17 declares:
///
/// ```text
/// int result                              ADD_OKAY
/// out InputChannel outInputChannel        presence + InputChannel
/// out WindowRelayoutResult result         presence + WindowRelayoutResult
/// ```
///
/// The `InputChannel` has to be built here rather than in the host because it
/// carries a file descriptor, and `Parcel.marshall()` cannot express one.
fn add_to_display_reply(parcel: &mut Vec<u8>, objects: &mut Vec<u64>) {
    let start = parcel.len();
    parcel.extend_from_slice(&0u32.to_ne_bytes()); // result: ADD_OKAY
    push_input_channel_present(parcel, objects);
    push_window_relayout_result(parcel);
    if trace_enabled() {
        let words: Vec<String> = parcel[start..]
            .chunks_exact(4)
            .take(12)
            .map(|w| format!("{}", u32::from_ne_bytes([w[0], w[1], w[2], w[3]])))
            .collect();
        unsafe {
            diag(&format!(
                "[binder]   addToDisplay reply {} byte(s) head=[{}] fds={:?}\n",
                parcel.len() - start,
                words.join(", "),
                objects
            ))
        };
    }
}

/// `Parcel::writeString8`: a byte count, the bytes, then padding to 4.
fn push_string8(parcel: &mut Vec<u8>, s: &str) {
    parcel.extend_from_slice(&(s.len() as u32).to_ne_bytes());
    parcel.extend_from_slice(s.as_bytes());
    while parcel.len() % 4 != 0 {
        parcel.push(0);
    }
}

/// Create the socket pair behind an `InputChannel`.
fn input_channel_pair() -> Option<(RawFd, RawFd)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` is a valid two-element array for `socketpair` to fill.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, fds.as_mut_ptr()) } != 0 {
        return None;
    }
    Some((fds[0], fds[1]))
}

fn check_api37_sdk(sdk: Option<&str>) -> Result<(), String> {
    if sdk != Some("37") {
        return Err(format!(
            "Android 17 / API 37 x86_64 required: ro.build.version.sdk must be 37, got {sdk:?}"
        ));
    }
    Ok(())
}

fn require_api37() -> Result<(), String> {
    check_api37_sdk(crate::get_prop("ro.build.version.sdk").as_deref())
}

/// The measured API-37 event layout; only the preferred timeline is populated.
fn vsync_event(vsync_time: i64, frame: u32) -> [u8; DISPLAY_EVENT_SIZE] {
    let mut event = [0u8; DISPLAY_EVENT_SIZE];
    event[0..4].copy_from_slice(&DISPLAY_EVENT_VSYNC.to_ne_bytes());
    // displayId stays 0 (the hosted display).
    event[16..24].copy_from_slice(&vsync_time.to_ne_bytes());
    event[24..28].copy_from_slice(&frame.to_ne_bytes());
    event[32..40].copy_from_slice(&frame_interval_ns().to_ne_bytes());
    event[40..44].copy_from_slice(&0u32.to_ne_bytes()); // preferredFrameTimelineIndex
    event[44..48].copy_from_slice(&1u32.to_ne_bytes()); // frameTimelinesLength
                                                        // numberQueuedBuffers and alignment precede FrameTimeline[7] at offset 56.
    let expected = vsync_time + frame_interval_ns();
    event[56..64].copy_from_slice(&(frame as i64).to_ne_bytes());
    event[64..72].copy_from_slice(&expected.to_ne_bytes());
    event[72..80].copy_from_slice(&expected.to_ne_bytes());
    event
}

// ---------------------------------------------------------------------------
// Compositor-clocked vsync (daemon `wl_surface.frame` -> DisplayEvent)
// ---------------------------------------------------------------------------

// A callback is only a timestamp hint for the next requested frame, not
// permission to wake every DisplayEventConnection. A late callback (or one
// left over from a hidden window) must never rewind the Android clock.
#[derive(Default)]
struct CompositorClock {
    edge: i64,
    last: i64,
}

impl CompositorClock {
    fn timestamp(&mut self, now: i64) -> i64 {
        let edge = std::mem::take(&mut self.edge);
        self.last = if edge > self.last && (0..=2_000_000).contains(&now.saturating_sub(edge)) {
            edge
        } else {
            now.max(self.last)
        };
        self.last
    }
}

static COMPOSITOR_CLOCK: Mutex<CompositorClock> = Mutex::new(CompositorClock { edge: 0, last: 0 });

fn compositor_vsync_requested() -> bool {
    // Auto: on Hybris (Aurora), where the daemon presents native buffers.
    // `PENGUDROID_VSYNC_COMPOSITOR=0` disables it explicitly, `=1` forces it on
    // a desktop compositor as well.
    match std::env::var("PENGUDROID_VSYNC_COMPOSITOR") {
        Ok(value) => value != "0" && !value.is_empty(),
        // The daemon does not own Qt's window. Its submission timestamps
        // are not compositor callbacks; keep the timed one-shot path.
        Err(_) if std::env::var_os("PENGUDROID_QT_HOST").is_some() => false,
        Err(_) => {
            std::env::var_os("PENGUDROID_HYBRIS").is_some()
                || std::env::var_os("PENGUDROID_GRALLOC").is_some()
        }
    }
}

/// Subscribe a private connection for compositor-frame pulses. The daemon
/// forwards one frame per `wl_surface.frame` callback; a wake-up reuses the
/// connection's own input subscription mechanism.
fn start_compositor_vsync() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        if !compositor_vsync_requested() {
            eprintln!("[binder] compositor vsync: disabled by environment");
            return;
        }
        eprintln!("[binder] compositor vsync: spawning pulse thread");
        std::thread::Builder::new()
            .name("pengudroid-vsync".into())
            .spawn(|| {
                eprintln!("[binder] compositor vsync: pulse thread started");
                let conn = match Connection::connect_endpoint(&default_socket_path()) {
                    Ok(conn) => conn,
                    Err(error) => {
                        unsafe { diag(&format!("[binder] compositor vsync: no daemon: {error}\n")) };
                        return;
                    }
                };
                let hello = Message::Hello {
                    version: PROTO_VERSION,
                    role: Role::Guest,
                    // pid 0 marks a pure vsync pulse receiver, so the daemon
                    // can leave it out of the ordinary request/timeout path.
                    pid: 0,
                };
                eprintln!("[binder] compositor vsync: connecting to daemon");
                if conn.send_message(&hello, &[]).is_err() {
                    return;
                }
                // Hello with pid 0 is the subscription. There is no separate
                // SubscribeInput ACK: reading one would eat the first edge.
                if !matches!(conn.recv_message(), Ok((Message::Welcome { .. }, _))) {
                    return;
                }
                if conn.set_read_timeout(None).is_err() {
                    return;
                }
                while let Ok((body, fds)) = conn.recv_frame() {
                    for fd in fds {
                        unsafe { libc::close(fd) };
                    }
                    if let Some((_, InputKind::Vsync { vsync_time_ns, interval_ns })) =
                        pengudroid_proto::decode_input_kind(&body)
                    {
                        __pengudroid_vsync_compositor_pulse(vsync_time_ns, interval_ns);
                    }
                }
            })
            .ok();
    });
}

/// Entry point for the gleshim's input subscription thread: one compositor
/// frame pulse, already timestamped by the daemon's `wl_surface.frame`.
#[no_mangle]
pub extern "C" fn __pengudroid_vsync_compositor_pulse(vsync_time_ns: i64, interval_ns: i64) {
    if vsync_time_ns <= 0 || interval_ns <= 0 {
        return;
    }
    let mut clock = COMPOSITOR_CLOCK.lock().unwrap_or_else(|e| e.into_inner());
    clock.edge = clock.edge.max(vsync_time_ns);
}

/// Deliver one vsync event on every open `BitTube`.
///
/// The client's `DisplayEventReceiver::getEvents` does a `recv` on the socket
/// and divides the byte count by `sizeof(Event)`, so each `send` has to be
/// exactly one whole event.
fn send_vsync() -> Result<(), String> {
    send_vsync_impl(true, None)
}

/// An explicit DisplayEventConnection request must never be discarded by the
/// producer's rate limiter. Present-driven mode uses the same event encoder,
/// but completes only the currently outstanding request.
fn send_requested_vsync() -> Result<(), String> {
    // Never block the RenderThread on the compositor: the pulse only updates
    // the shared clock. A missed frame must not stall rendering.
    start_compositor_vsync();
    send_vsync_impl(false, None)
}

#[derive(Default)]
struct VsyncRequest {
    last_send: Option<i64>,
    pending: Option<i64>,
}

#[derive(Debug, PartialEq, Eq)]
enum VsyncDelivery {
    Now,
    At(i64),
    Pending,
}

impl VsyncRequest {
    fn schedule(&mut self, now: i64, minimum: i64) -> VsyncDelivery {
        if self.pending.is_some() {
            return VsyncDelivery::Pending;
        }
        if let Some(deadline) = self.last_send.map(|sent| sent + minimum) {
            if now < deadline {
                self.pending = Some(deadline);
                return VsyncDelivery::At(deadline);
            }
        }
        VsyncDelivery::Now
    }

    fn complete(&mut self, sent_at: i64) {
        self.last_send = Some(sent_at);
        self.pending = None;
    }
}

type VsyncRequests = std::collections::HashMap<u32, VsyncRequest>;
static VSYNC_REQUESTS: std::sync::LazyLock<Mutex<VsyncRequests>> =
    std::sync::LazyLock::new(Default::default);
static VSYNC_CHANGED: std::sync::Condvar = std::sync::Condvar::new();

fn next_vsync_request(requests: &VsyncRequests) -> Option<(i64, u32)> {
    requests.iter().filter_map(|(&id, r)| Some((r.pending?, id))).min()
}

// Choreographer can ask for a new pulse immediately after reading the last
// one. Keep sending and clearing pending under the same lock so that request
// belongs to the next frame. One sleeping timer serves all connections;
// do not create a new native thread and stack for each deferred frame.
fn run_vsync_timer() {
    let mut requests = VSYNC_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let Some((deadline, id)) = next_vsync_request(&requests) else {
            requests = VSYNC_CHANGED.wait(requests).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        let remaining = deadline.saturating_sub(monotonic_ns());
        if remaining > 0 {
            let delay = std::time::Duration::from_nanos(remaining as u64);
            requests = VSYNC_CHANGED.wait_timeout(requests, delay)
                .unwrap_or_else(|e| e.into_inner()).0;
            continue; // a different connection may now have an earlier deadline
        }
        let result = send_vsync_impl(false, Some(id));
        requests.get_mut(&id).unwrap().complete(monotonic_ns());
        if let Err(error) = result {
            unsafe { diag(&format!("[binder] delayed targeted display request failed: {error}\n")) };
        }
    }
}

fn send_requested_vsync_to(connection: u32) -> Result<(), String> {
    static TIMER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // A long gap between submissions is not a slower display. Do not
    // feed it back into the delay of the next one-shot request.
    let minimum = VSYNC_TIMING.request_spacing;
    let mut requests = VSYNC_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    let request = requests.entry(connection).or_default();
    match request.schedule(monotonic_ns(), minimum) {
        VsyncDelivery::Pending => return Ok(()),
        VsyncDelivery::At(_) => {
            if *TIMER.get_or_init(|| {
                std::thread::Builder::new().name("pd-frame-timer".into())
                    .spawn(run_vsync_timer).is_ok()
            }) {
                VSYNC_CHANGED.notify_one();
                return Ok(());
            }
            // No timer: answer immediately rather than strand the request.
        }
        VsyncDelivery::Now => {}
    }
    let result = send_vsync_impl(false, Some(connection));
    request.complete(monotonic_ns());
    result
}

fn send_vsync_impl(enforce_interval: bool, connection: Option<u32>) -> Result<(), String> {
    require_api37()?;

    // `Header.timestamp` is the *vsync* time: the moment the frame started. It
    // has to be on `CLOCK_MONOTONIC` — the clock `System.nanoTime()` reads — and
    // it must be the real time, not a counter stepped by one interval per call.
    // `send_vsync` runs both from the 60 Hz thread and on every
    // `requestNextVsync`, so stepping it made the timebase race ahead of the
    // wall clock; `Choreographer` then logged
    //
    //     Frame time is 29787 ms in the future!  Check that graphics HAL is
    //     generating vsync timestamps using the correct timebase.
    //
    // `CLOCK_MONOTONIC` is already monotonic, so reading it is all that is needed.
    static FRAME: AtomicU32 = AtomicU32::new(0);

    let vsync_time = COMPOSITOR_CLOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .timestamp(monotonic_ns());

    // `send_vsync` is called from the 60 Hz thread *and* on every
    // `requestNextVsync`. Emitting both puts two pulses inside one frame
    // interval, and the client then logs "dispatcher … ~ last event processed
    // while scheduling was for …" for the surplus one. Half a frame interval is
    // short enough that a request is still answered promptly and long enough
    // that a request arriving just after a tick does not produce a second pulse.
    if enforce_interval {
        static LAST_SEND: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
        let previous = LAST_SEND.load(Ordering::Relaxed);
        if previous != 0 && vsync_time - previous < frame_interval_ns() / 2 {
            return Ok(());
        }
        LAST_SEND.store(vsync_time, Ordering::Relaxed);
    }
    let frame = FRAME.fetch_add(1, Ordering::Relaxed);

    // Real timestamps and a populated preferred timeline keep Choreographer
    // from treating every frame as late or in the future.
    let event = vsync_event(vsync_time, frame);

    let fds = VSYNC_SEND_FDS.lock().unwrap_or_else(|e| e.into_inner());
    let channels = fds
        .iter()
        .filter(|(owner, _)| connection.is_none_or(|h| *owner == h))
        .count();
    let mut dropped = 0usize;
    for (_, fd) in fds
        .iter()
        .filter(|(owner, _)| connection.is_none_or(|h| *owner == h))
    {
        // SAFETY: `event` is a valid buffer and `fd` is a socket we own.
        // `MSG_DONTWAIT` keeps a client that stopped reading from blocking the
        // frame clock; a full socket just drops the pulse.
        let rc = unsafe {
            libc::send(
                *fd,
                event.as_ptr() as *const c_void,
                event.len(),
                libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT,
            )
        };
        if rc < 0 {
            dropped += 1;
        }
    }
    // Keep normal binder tracing sparse; PENGUDROID_TRACE_VSYNC opts into every
    // pulse when diagnosing frame-timeline stalls.
    if (trace_enabled() && frame % 60 == 0) || std::env::var_os("PENGUDROID_TRACE_VSYNC").is_some()
    {
        unsafe {
            diag(&format!(
                "[binder]   -> vsync frame {frame} ts={vsync_time} dropped={dropped} channels={}\n",
                channels
            ))
        };
    }
    Ok(())
}

static LAST_PRESENT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LAST_INPUT_WAKEUP_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Hosted `IDisplayEventConnection.requestNextVsync`: return through LIBGUI
/// after asking our broker for a real one-shot DisplayEvent. This deliberately
/// avoids RenderThread's IPCThreadState after Hybris EGL has shared its TLS
/// slot with Android; it does not invalidate views or force a redraw.
#[no_mangle]
pub extern "C" fn __pengudroid_vsync_request(_connection: usize) {
    start_compositor_vsync();
    if std::env::var_os("PENGUDROID_TRACE_VSYNC").is_some() {
        unsafe { diag("[binder]   <- hosted display requestNextVsync\n") };
    }
    if let Err(error) = send_requested_vsync() {
        unsafe {
            diag(&format!(
                "[binder] hosted display request failed: {error}\n"
            ))
        };
    }
}

/// Optional compatibility pulse after a successfully presented frame.
/// Aurora now defaults to 0: hosted requestNextVsync supplies the one-shot
/// event, so also sending on present would duplicate every DisplayEvent.
#[no_mangle]
pub extern "C" fn __pengudroid_vsync_frame_presented() {
    let mode = std::env::var_os("PENGUDROID_VSYNC_ON_PRESENT");
    if mode.is_none() {
        return;
    }
    LAST_PRESENT_MS.store(monotonic_ms() as u64, Ordering::Relaxed);
    if std::env::var_os("PENGUDROID_TRACE_VSYNC").is_some() {
        unsafe { diag("[binder]   <- frame presented\n") };
    }
    // Zero selects true one-shot delivery. One retains the previous
    // present-driven compatibility mode for recovery and regression testing.
    if mode.as_deref() == Some(std::ffi::OsStr::new("0")) {
        return;
    }
    if let Err(error) = send_requested_vsync() {
        unsafe { diag(&format!("[binder] on-present vsync failed: {error}\n")) };
    }
}

/// Recover a frame-driven loop after Lipstick hides and remaps a surface. No
/// new present means no next pulse, so a real touch supplies one bounded kick.
#[no_mangle]
pub extern "C" fn __pengudroid_vsync_input_wakeup() {
    if std::env::var_os("PENGUDROID_VSYNC_ON_PRESENT").is_none() {
        return;
    }
    let now = monotonic_ms() as u64;
    let presented = LAST_PRESENT_MS.load(Ordering::Relaxed);
    if presented == 0 || now.saturating_sub(presented) < 100 {
        return;
    }
    let previous = LAST_INPUT_WAKEUP_MS.load(Ordering::Relaxed);
    if now.saturating_sub(previous) < 250 {
        return;
    }
    LAST_INPUT_WAKEUP_MS.store(now, Ordering::Relaxed);
    if std::env::var_os("PENGUDROID_TRACE_VSYNC").is_some() {
        unsafe {
            diag(&format!(
                "[binder]   <- input wakeup after {} ms without present\n",
                now - presented
            ))
        };
    }
    if let Err(error) = send_requested_vsync() {
        unsafe { diag(&format!("[binder] input-wakeup vsync failed: {error}\n")) };
    }
}

/// Create the socket pair behind a `BitTube`.
///
/// `BitTube` is an `AF_UNIX` `SOCK_SEQPACKET` pair; the client keeps the receive
/// end and the broker keeps the send end so it can deliver vsync events later.
fn vsync_channel(connection: u32) -> Option<(RawFd, RawFd)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` is a valid two-element array for `socketpair` to fill.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, fds.as_mut_ptr()) } != 0 {
        return None;
    }
    // The client takes ownership of both descriptors it is handed and closes
    // them when the `BitTube` dies. Handing it the same numbers we keep would
    // make its `close()` kill our send end, so the broker keeps a duplicate.
    // (A real binder driver dups every descriptor it transfers; this is that
    // dup, done by hand.)
    let ours = unsafe { libc::dup(fds[1]) };
    if ours < 0 {
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        return None;
    }
    // The client is handed both ends and closes them when the `BitTube` dies, so
    // the broker keeps its own duplicates. Both are kept and both are written:
    // which end `BitTube::readFromParcel` treats as the receive side is not
    // documented, and writing to the wrong one silently stalls the frame clock.
    let ours0 = unsafe { libc::dup(fds[0]) };
    {
        let mut fds_lock = VSYNC_SEND_FDS.lock().unwrap_or_else(|e| e.into_inner());
        fds_lock.push((connection, ours));
        if ours0 >= 0 {
            fds_lock.push((connection, ours0));
        }
    }
    Some((fds[0], fds[1]))
}

/// Whether `data` contains `s` encoded as UTF-16LE (a `String16` payload).
#[cfg(test)]
mod installed_reply_tests {
    use super::*;

    #[test]
    fn installed_replies_are_keyed_by_service_and_code_and_replaceable() {
        let name = b"pengudroid.test.connectivity";
        unsafe {
            assert!(__pengudroid_binder_set_reply(
                name.as_ptr(),
                name.len(),
                7,
                [1u8, 0, 0, 0].as_ptr(),
                4
            ));
            assert!(__pengudroid_binder_set_reply(
                name.as_ptr(),
                name.len(),
                7,
                [2u8, 0, 0, 0].as_ptr(),
                4
            ));
            assert!(!__pengudroid_binder_set_reply(
                name.as_ptr(),
                name.len(),
                0,
                std::ptr::null(),
                0
            ));
        }
        let handle = handle_for("pengudroid.test.connectivity");
        assert_eq!(installed_reply(handle, 7), Some(vec![2, 0, 0, 0]));
        assert_eq!(installed_reply(handle, 8), None);
        assert_eq!(
            installed_reply(handle_for("pengudroid.test.other"), 7),
            None
        );
    }
}

#[cfg(test)]
mod provider_authority_tests {
    use super::*;
    fn string16(value: &str) -> Vec<u8> {
        let units: Vec<u16> = value.encode_utf16().collect();
        let mut out = (units.len() as u32).to_le_bytes().to_vec();
        out.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        out.extend_from_slice(&[0, 0]);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out
    }
    #[test]
    fn resolve_content_provider_matches_whole_authorities_only() {
        unsafe {
            let (name, list) = ("com.example.Share", "com.example.share;com.example.share2");
            assert!(__pengudroid_binder_set_provider_authority(
                name.as_ptr(),
                name.len(),
                list.as_ptr(),
                list.len()
            ));
        }
        let mut request = vec![0u8; 8];
        request.extend(string16("com.example.share2"));
        assert_eq!(
            provider_for_authority(&request).as_deref(),
            Some("com.example.Share")
        );
        let mut other = vec![0u8; 8];
        other.extend(string16("com.example.share3"));
        assert_eq!(provider_for_authority(&other), None);
        let mut prefix = vec![0u8; 8];
        prefix.extend(string16("com.example"));
        assert_eq!(provider_for_authority(&prefix), None);
    }
}

fn parcel_contains_utf16(data: &[u8], s: &str) -> bool {
    let needle: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    !needle.is_empty() && data.windows(needle.len()).any(|w| w == needle.as_slice())
}

/// Substring match in either Parcel string encoding: String16 (UTF-16LE) or
/// String8 (8-bit ASCII). API-37 callers may marshal either, so keyed lookups
/// have to check both (same reason as the vending `queryIntentServices` branch).
fn parcel_contains_either(data: &[u8], s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    parcel_contains_utf16(data, s) || data.windows(s.len()).any(|w| w == s.as_bytes())
}

/// Match a whole, aligned Parcel String16 field, not a substring of a key.
fn parcel_contains_string16(data: &[u8], value: &str) -> bool {
    let units: Vec<u16> = value.encode_utf16().collect();
    let mut needle = (units.len() as u32).to_le_bytes().to_vec();
    needle.extend(units.iter().flat_map(|u| u.to_le_bytes()));
    needle.extend_from_slice(&[0, 0]);
    (0..data.len())
        .step_by(4)
        .any(|offset| data.get(offset..offset + needle.len()) == Some(needle.as_slice()))
}

/// Reverse lookup of a handle, for diagnostics and service aliases.
fn name_for_handle(handle: u32) -> Option<String> {
    if DISPLAY_EVENT_HANDLES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&handle)
    {
        return Some("display_event_connection".into());
    }
    let map = SERVICE_HANDLES.lock().unwrap_or_else(|e| e.into_inner());
    map.iter()
        .find(|(_, h)| **h == handle)
        .map(|(n, _)| n.clone())
}

/// Whether `handle` is the SurfaceFlinger service.
///
/// The name matters: hwui asks the service manager for `SurfaceFlingerAIDL`
/// while other clients ask for `SurfaceFlinger`, and `handle_for` assigns a
/// *different* handle per name. Comparing against one literal name silently
/// missed every reply for the other, which is why answering
/// `getPhysicalDisplayIds` had no effect.
fn is_surface_flinger(handle: u32) -> bool {
    matches!(
        name_for_handle(handle).as_deref(),
        Some("SurfaceFlinger") | Some("SurfaceFlingerAIDL")
    )
}

/// The AIDL descriptor of a hosted interface, for the transport's
/// `INTERFACE_TRANSACTION`.
///
/// Only interfaces this broker actually implements are listed: answering with a
/// descriptor for a service that is not hosted would invite a caller to speak a
/// protocol nothing answers. Every string here is already the descriptor this
/// file validates incoming parcels against, so it is measured, not invented.
fn hosted_interface_descriptor(handle: u32) -> Option<&'static str> {
    match name_for_handle(handle)?.as_str() {
        "SurfaceFlinger" | "SurfaceFlingerAIDL" => Some("android.gui.ISurfaceComposer"),
        "surface_composer_client" => Some("android.gui.ISurfaceComposerClient"),
        "display_event_connection" => Some("android.gui.IDisplayEventConnection"),
        "pengudroid.activity_host" => Some(ACTIVITY_HOST_DESCRIPTOR),
        "clipboard" => Some("android.content.IClipboard"),
        PACKAGE_INSTALLER => Some("android.content.pm.IPackageInstaller"),
        "input_method" => Some("com.android.internal.view.IInputMethodManager"),
        "ime_tracker" => Some("com.android.internal.inputmethod.IImeTracker"),
        BILLING_SERVICE => Some("com.android.vending.billing.IInAppBillingService"),
        name => keystore2::descriptor_for_name(name),
    }
}

/// Locate the explicit Intent in API-37 IActivityManager startService or
/// bindService[Instance], then require a declared service in the hosted app.
/// Java classes need not share the APK package prefix.
fn service_component(data: &[u8], bind: bool) -> Option<(String, String, usize)> {
    if data.get(8..12)? != b"TSYS" {
        return None;
    }
    let (descriptor, mut at) = read_string16(data, 12)?;
    if descriptor.as_deref() != Some("android.app.IActivityManager") {
        return None;
    }
    // caller (IApplicationThread), and for bind only, token (nullable IBinder).
    for _ in 0..if bind { 2 } else { 1 } {
        if !matches!(u32_at(data, at)?, BINDER_TYPE_BINDER | BINDER_TYPE_HANDLE)
            || !matches!(u32_at(data, at + 24)?, 0 | 3 | 0xc | 0x3f)
        {
            return None;
        }
        at += 28;
    }
    if u32_at(data, at)? != 1 {
        return None;
    }
    at += 4;
    let (package, class, _) = intent_component_at(data, at)?;
    let host = HOSTED_PACKAGE.lock().unwrap_or_else(|e| e.into_inner());
    if host.as_deref() != Some(package.as_str()) {
        return None;
    }
    let entries = SERVICE_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    if entries.1.get(&class)?.isolated_process {
        // ServiceHost can only create services inside the app's ART process.
        // Synchronous rejection lets the caller handle the missing service
        // without ever running its code under the app's identity.
        unsafe { diag(&format!("[binder] isolated service not hosted: {package}/{class}\n")) };
        return None;
    }
    Some((package, class, at))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// Read one `Parcel.writeString16` field.
///
/// Returns the decoded string (`None` for a null) and the offset of the next
/// field.
fn read_string16(data: &[u8], at: usize) -> Option<(Option<String>, usize)> {
    let len = u32_at(data, at)?;
    if len == u32::MAX {
        return Some((None, at + 4));
    }
    let len = usize::try_from(len).ok()?;
    if len > 4096 {
        return None;
    }
    let payload = data.get(at + 4..at + 4 + len * 2)?;
    let next = at + 4 + ((len * 2 + 2 + 3) & !3);
    if next > data.len() {
        return None;
    }
    Some((Some(decode_utf16le(payload)), next))
}

/// Read the action array at the start of the API-37 IntentFilter parcel.
fn receiver_filter_actions(data: &[u8], with_feature: bool) -> Option<Vec<String>> {
    if data.get(8..12)? != b"TSYS" {
        return None;
    }
    let (descriptor, mut at) = read_string16(data, 12)?;
    if descriptor.as_deref() != Some("android.app.IActivityManager") {
        return None;
    }
    let after_binder = |at: usize| {
        if !matches!(u32_at(data, at)?, BINDER_TYPE_BINDER | BINDER_TYPE_HANDLE) {
            return None;
        }
        // flat_binder_object plus the libbinder stability word (0 for null).
        matches!(u32_at(data, at + 24)?, 0 | 3 | 0xc | 0x3f).then_some(at + 28)
    };
    at = after_binder(at)?;
    let strings = if with_feature { 3 } else { 1 };
    for _ in 0..strings {
        at = read_string16(data, at)?.1;
    }
    at = after_binder(at)?;
    if u32_at(data, at)? != 1 {
        return None;
    }
    let count = u32_at(data, at + 4)?;
    if count > 256 {
        return None;
    }
    at += 8;
    let mut actions = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let (action, next) = read_string16(data, at)?;
        actions.push(action?);
        at = next;
    }
    Some(actions)
}

impl StickyBroadcasts {
    fn matching(&self, code: u32, data: &[u8]) -> Option<&[u8]> {
        let variant = self.codes.iter().position(|&id| id == code)?;
        let actions = receiver_filter_actions(data, variant == 1)?;
        actions.iter().find_map(|action| {
            self.messages
                .iter()
                .find(|(name, _)| name == action)
                .map(|(_, body)| body.as_slice())
        })
    }
}

#[cfg(test)]
mod sticky_broadcast_tests {
    use super::*;

    fn registration(with_feature: bool, action: &str, required_permission: &str) -> Vec<u8> {
        let mut data = aidl_interface_token("android.app.IActivityManager");
        let append_binder = |data: &mut Vec<u8>, ty: u32, stability: u32| {
            data.extend(ty.to_le_bytes());
            data.extend([0u8; 20]);
            data.extend(stability.to_le_bytes());
        };
        append_binder(&mut data, BINDER_TYPE_BINDER, 0x3f);
        data.extend(string16("com.example.guest"));
        if with_feature {
            data.extend((-1i32).to_le_bytes()); // callingFeatureId
            data.extend(string16("null")); // receiverId
        }
        append_binder(&mut data, BINDER_TYPE_BINDER, 0); // null receiver
        data.extend(1u32.to_le_bytes()); // IntentFilter is present
        data.extend(1u32.to_le_bytes()); // one action in the filter
        data.extend(string16(action));
        data.extend([0u8; 16]); // no categories, schemes, etc.
        data.extend(string16(required_permission));
        data
    }

    #[test]
    fn sticky_reply_matches_only_the_registration_filter_actions() {
        let battery = "android.intent.action.BATTERY_CHANGED";
        let network = "android.net.conn.CONNECTIVITY_CHANGE";
        let sticky = StickyBroadcasts {
            codes: [13, 14],
            messages: vec![(network.into(), vec![1]), (battery.into(), vec![2])],
        };
        for (code, with_feature) in [(13, false), (14, true)] {
            let b = registration(with_feature, battery, "");
            assert_eq!(sticky.matching(code, &b), Some(&[2][..]));
            assert_eq!(
                sticky.matching(code, &registration(with_feature, network, battery)),
                Some(&[1][..])
            );
            assert_eq!(
                sticky.matching(code, &registration(with_feature, "com.example.OTHER", battery)),
                None
            );
            assert_eq!(sticky.matching(code, &b[..20]), None);
        }
    }
}

/// Read one `Parcel.writeString8` field.
fn read_string8(data: &[u8], at: usize) -> Option<(Option<String>, usize)> {
    let (bytes, next) = string8_bytes(data, at)?;
    Some((bytes.map(|bytes| String::from_utf8_lossy(bytes).into_owned()), next))
}

fn string8_bytes(data: &[u8], at: usize) -> Option<(Option<&[u8]>, usize)> {
    let len = u32_at(data, at)?;
    if len == u32::MAX {
        return Some((None, at + 4));
    }
    let len = usize::try_from(len).ok()?;
    if len > 4096 {
        return None;
    }
    let payload = data.get(at + 4..at + 4 + len)?;
    let next = at + 4 + ((len + 1 + 3) & !3);
    if next > data.len() {
        return None;
    }
    Some((Some(payload), next))
}

/// Read a typed `ComponentName` argument from an IPackageManager transaction.
///
/// The API-37 request starts with the usual 12-byte strict-mode header, the
/// interface descriptor, a typed-object presence word and two String16 fields.
/// The returned offset is the first argument after the component.
fn package_component_argument(data: &[u8]) -> Option<(String, String, usize)> {
    let (descriptor, at) = read_string16(data, 12)?;
    if descriptor.as_deref() != Some("android.content.pm.IPackageManager") {
        return None;
    }
    if u32_at(data, at)? != 1 {
        return None;
    }
    let (package, next) = read_string16(data, at + 4)?;
    let (class, next) = read_string16(data, next)?;
    Some((package?, class?, next))
}

/// Read the package-scoped, action-only subset of API-37 queryIntentServices.
/// The Intent fields are parsed in order so extras or a package substring
/// cannot impersonate the requested package or action.
fn service_query(data: &[u8]) -> Option<(String, String)> {
    if data.get(8..12)? != b"TSYS" {
        return None;
    }
    let (descriptor, at) = read_string16(data, 12)?;
    if descriptor.as_deref() != Some("android.content.pm.IPackageManager") || u32_at(data, at)? != 1 {
        return None;
    }
    let (action, data_at) = read_string8(data, at + 4)?;
    if u32_at(data, data_at)? != 0 {
        return None; // Uri.NULL_TYPE_ID
    }
    let (mime, ident_at) = read_string8(data, data_at + 4)?;
    let (_, flags_at) = read_string8(data, ident_at)?;
    let (package, component_at) = read_string8(data, flags_at + 8)?;
    // Null ComponentName, then no source bounds, categories or selector.
    if mime.is_some() || u32_at(data, component_at)? != u32::MAX
        || data.get(component_at + 4..component_at + 16)? != [0; 12]
    {
        return None;
    }
    // The final arguments are resolvedType (null), flags (long), userId.
    let args = data.len().checked_sub(16)?;
    const MATCH_DEFAULT_ONLY: u32 = 0x0001_0000;
    if args < component_at + 16 || u32_at(data, args)? != u32::MAX
        || u32_at(data, args + 4)? & MATCH_DEFAULT_ONLY != 0
    {
        return None;
    }
    Some((package?, action?))
}

/// Walk one `Intent.mData` field: either a null type id or `[type id][String8]`.
fn intent_uri_end(data: &[u8], at: usize) -> Option<usize> {
    match u32_at(data, at)? {
        0 | u32::MAX => Some(at + 4),
        1..=3 => read_string8(data, at + 4).map(|(_, next)| next),
        _ => None,
    }
}

/// Parse the API-37 `Intent` prefix at `at` and return its component.
///
/// `Intent.writeToParcel` order is action, data, type, identifier, flags,
/// extendedFlags, package, then `ComponentName` as two String16 fields. A
/// missing component returns `None`; no other Intent layout is accepted.
fn intent_component_at(data: &[u8], at: usize) -> Option<(String, String, usize)> {
    let (_, mut next) = read_string8(data, at)?;
    next = intent_uri_end(data, next)?;
    let (_, after_type) = read_string8(data, next)?;
    let (_, after_identifier) = read_string8(data, after_type)?;
    let after_flags = after_identifier.checked_add(4)?;
    let after_extended_flags = after_flags.checked_add(4)?;
    // The `mPackage` String8 sits after both int flags fields.
    let (_, component) = read_string8(data, after_extended_flags)?;
    let (package_name, after_package) = read_string16(data, component)?;
    let package_name = package_name?;
    let (class_name, _) = read_string16(data, after_package)?;
    let class_name = class_name?;
    if package_name.is_empty() || class_name.is_empty() {
        return None;
    }
    Some((package_name, class_name, component))
}

/// Locate the `Intent` argument of an API-37 activity-manager transaction.
///
/// The API-37 interface token follows `[strictMode][workSourceUid]["TSYS"]`.
/// `startActivity` then carries the caller binder, the calling package, an
/// optional feature id (task-manager variant only), and a typed `Intent`.
/// Parsing forward keeps `callingPackage` from being mistaken for the
/// component package. Only the loaded platform's wire format is accepted.
fn activity_intent(data: &[u8]) -> Option<(usize, String, String)> {
    let at = start_activity_intent_at(data)?;
    let (package, class) = intent_component_at(data, at)
        .map(|(package, class, _)| (package, class))
        .or_else(|| activity_resolve::resolve_start(data, at))?;
    Some((at, package, class))
}

/// Offset of the typed `Intent` argument, with or without a component.
fn start_activity_intent_at(data: &[u8]) -> Option<usize> {
    if data.get(8..12)? != b"TSYS" {
        return None;
    }
    let (descriptor, mut at) = read_string16(data, 12)?;
    let task_manager = match descriptor?.as_str() {
        "android.app.IActivityTaskManager" => true,
        "android.app.IActivityManager" => false,
        _ => return None,
    };
    let ty = u32_at(data, at)?;
    if ty != BINDER_TYPE_BINDER && ty != BINDER_TYPE_HANDLE {
        return None;
    }
    at = at.checked_add(24)?;
    if !matches!(u32_at(data, at)?, 3 | 0xc | 0x3f) {
        return None;
    }
    at += 4;
    let (_, next) = read_string16(data, at)?;
    at = next;
    if task_manager {
        let (_, next) = read_string16(data, at)?;
        at = next;
    }
    if u32_at(data, at)? != 1 {
        return None;
    }
    Some(at + 4)
}

/// Decode an implicit browser launch, not a component/package-targeted Intent
/// or one whose selector asks Android to resolve something else.
fn web_view_intent(data: &[u8], at: usize) -> Option<&str> {
    let (action, uri) = string8_bytes(data, at)?;
    if action? != b"android.intent.action.VIEW" || !matches!(u32_at(data, uri)?, 1 | 3) {
        return None; // API-37 StringUri and HierarchicalUri
    }
    let (url, after_uri) = string8_bytes(data, uri + 4)?;
    let url = std::str::from_utf8(url?).ok()?;
    if !pengudroid_proto::is_web_url(url) {
        return None;
    }
    let (mime, next) = string8_bytes(data, after_uri)?;
    let (_, flags) = string8_bytes(data, next)?; // identifier
    const FLAG_ACTIVITY_REQUIRE_NON_BROWSER: u32 = 0x400;
    let (package, component) = string8_bytes(data, flags + 8)?;
    if mime.is_some() || u32_at(data, flags)? & FLAG_ACTIVITY_REQUIRE_NON_BROWSER != 0
        || package.is_some() || u32_at(data, component)? != u32::MAX
    {
        return None;
    }
    let bounds = component + 4;
    let count = match u32_at(data, bounds)? {
        0 => bounds + 4,
        1 => bounds + 20, // Rect: four ints after the presence word
        _ => return None,
    };
    let mut at = count + 4;
    for _ in 0..u32_at(data, count)? {
        let (category, next) = string8_bytes(data, at)?;
        match category? {
            b"android.intent.category.BROWSABLE" | b"android.intent.category.DEFAULT" => {}
            _ => return None,
        }
        at = next;
    }
    (u32_at(data, at)? == 0).then_some(url) // no selector
}

/// The view tree and activity have already declined Back. Only call the
/// local callback at the second AIDL object offset for a registered token.
fn back_callback(data: &[u8], offsets: &[u64], code: u32) -> Option<PendingAppTransaction> {
    let args = after_interface_token(data, "android.app.IActivityClientController")?;
    let at = data.len() - args.len();
    let callback = at + BINDER_OBJECT_WITH_STABILITY_SIZE;
    if offsets != [at as u64, callback as u64] || args.len() != 2 * BINDER_OBJECT_WITH_STABILITY_SIZE {
        return None;
    }
    let identity = activity_token_at(data, at)?;
    let token = *ACTIVITY_TOKENS.lock().unwrap_or_else(|e| e.into_inner()).get(&identity)?;
    if token == KEEP_ON_BACK.load(Ordering::Acquire) {
        // This is the system fallback, after the app has had the opportunity
        // to close its drawer or navigate. Do not send requestFinish.
        return None;
    }
    let ActivityToken::Local(weak, cookie) = activity_token_at(data, callback)? else {
        return None;
    };
    (weak != 0 && cookie != 0).then(|| PendingAppTransaction {
        weak,
        cookie,
        code,
        flags: TF_ONE_WAY,
        parcel: aidl_interface_token("android.app.IRequestFinishCallback"),
    })
}

unsafe fn activity_back_callback(tr: &TransactionData) -> Option<PendingAppTransaction> {
    let (on_back, finish) = (*ACTIVITY_BACK_CODES.lock().unwrap_or_else(|e| e.into_inner()))?;
    if tr.code != on_back || tr.target_handle != handle_for("activity_client_controller")
        || tr.data_ptr == 0 || tr.data_size > 512 || tr.offsets_ptr == 0 || tr.offsets_size != 16
    {
        return None;
    }
    let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
    let offsets = std::ptr::read_unaligned(tr.offsets_ptr as *const [u64; 2]);
    back_callback(data, &offsets, finish)
}

/// Only a registered token can finish an activity. The final AIDL argument
/// is finishTask, after the optional typed result Intent.
fn activity_finish_token(data: &[u8], descriptor: &str) -> Option<(u64, i32, usize)> {
    if first_string16(data).as_deref() != Some(descriptor) {
        return None;
    }
    let (_, at) = read_string16(data, 12)?;
    let identity = activity_token_at(data, at)?;
    let intent = match u32_at(data, at + 32)? {
        0 if data.len() == at + 40 => 0,
        // Even a blank API-37 Intent starts with eight 32-bit words:
        // action, URI, type, identifier, two flags, package and component.
        1 if data.len() >= at + 36 + 32 + 4 && data.len() <= ACTIVITY_REQUEST_CAP => at + 36,
        _ => return None,
    };
    if u32_at(data, data.len() - 4)? != 0 {
        return None;
    }
    let result = u32_at(data, at + 28)? as i32;
    let token = *ACTIVITY_TOKENS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&identity)?;
    Some((token, result, intent))
}

/// Decode the AIDL interface token of a request parcel.
///
/// libbinder prefixes the token with a 12-byte header (`[u32][i32 -1]["TSYS"]`)
/// before the `String16`, so the string does not start at offset 0.
fn first_string16(data: &[u8]) -> Option<String> {
    if data.get(8..12)? != b"TSYS" {
        return None;
    }
    let len = u32::from_ne_bytes(data.get(12..16)?.try_into().ok()?) as usize;
    if len == 0 || len > 512 {
        return None;
    }
    let end = 16 + len * 2;
    if data.get(end..end + 2)? != [0, 0] {
        return None;
    }
    Some(decode_utf16le(data.get(16..end)?))
}

/// Argument bytes after a Java `writeInterfaceToken` header for `descriptor`.
///
/// The token is a `u32` char count, UTF-16LE code units, a NUL, padded to 4
/// bytes; libbinder prefixes it with a 12-byte header (`[u32][i32 -1]["TSYS"]`),
/// so the string may start at offset 12 or 0.
fn after_interface_token<'a>(data: &'a [u8], descriptor: &str) -> Option<&'a [u8]> {
    let token: Vec<u16> = descriptor.encode_utf16().collect();
    for start in [12usize, 0] {
        let n = u32::from_le_bytes(data.get(start..start + 4)?.try_into().ok()?) as usize;
        if n != token.len() {
            continue;
        }
        let text = data.get(start + 4..start + 4 + n * 2)?;
        if !text
            .chunks_exact(2)
            .zip(&token)
            .all(|(b, c)| u16::from_le_bytes([b[0], b[1]]) == *c)
        {
            continue;
        }
        if data.get(start + 4 + n * 2..start + 6 + n * 2)? != [0, 0] {
            continue;
        }
        let end = (start + 6 + n * 2 + 3) & !3;
        return data.get(end..);
    }
    None
}

/// Whether a reply starts with an AIDL `Status` word. SurfaceComposer and its
/// client are API-37 generated AIDL; neither has a handwritten reply variant.
fn reply_has_status(handle: u32, code: u32) -> bool {
    if handle == handle_for("media.resource_manager") && code == INTERFACE_TRANSACTION {
        // `BpBinder::getInterfaceDescriptor` (`libbinder.so` `0x5ef60`) calls
        // `transact` and then `Parcel::readString16()` straight away, with no
        // status word in front of the descriptor.
        return false;
    }
    true
}

/// Generated AIDL parcelables include a presence word and a self-size prefix.
fn push_sized_parcelable(parcel: &mut Vec<u8>, fields: impl FnOnce(&mut Vec<u8>)) {
    parcel.extend_from_slice(&1i32.to_ne_bytes());
    let start = parcel.len();
    parcel.extend_from_slice(&0i32.to_ne_bytes());
    fields(parcel);
    let size = (parcel.len() - start) as i32;
    parcel[start..start + 4].copy_from_slice(&size.to_ne_bytes());
}

fn push_static_display_info(parcel: &mut Vec<u8>) {
    // API-37 gui::StaticDisplayInfo::readFromParcel (libgui +0xe56f0).
    push_sized_parcelable(parcel, |parcel| {
        for word in [0u32, 0, 2.0f32.to_bits(), 0, 0, 0, 0] {
            parcel.extend_from_slice(&word.to_ne_bytes());
        }
    });
}

fn push_dynamic_display_info(parcel: &mut Vec<u8>) {
    // API-37 gui::DynamicDisplayInfo and DisplayMode readers (+0xe6330,
    // +0x1908b0). This is a synthetic SDR display, not host HDR discovery.
    push_sized_parcelable(parcel, |parcel| {
        parcel.extend_from_slice(&1i32.to_ne_bytes()); // one supported mode
        push_sized_parcelable(parcel, |parcel| {
            parcel.extend_from_slice(&1i32.to_ne_bytes()); // mode ID
            push_sized_parcelable(parcel, |parcel| {
                // The same pair the app host puts in `DisplayInfo`; a
                // SurfaceFlinger mode that disagrees with it makes native
                // display discovery report a different panel than Java sees.
                let (width, height) = crate::android_native::surface_size();
                parcel.extend_from_slice(&width.to_ne_bytes());
                parcel.extend_from_slice(&height.to_ne_bytes());
            });
            for word in [
                320.0f32.to_bits(),
                320.0f32.to_bits(),
                0,
                60.0f32.to_bits(),
                60.0f32.to_bits(),
            ] {
                parcel.extend_from_slice(&word.to_ne_bytes());
            }
            for value in [0i64, 16_666_667, 16_666_667] {
                parcel.extend_from_slice(&value.to_ne_bytes());
            }
            parcel.extend_from_slice(&0i32.to_ne_bytes()); // mode group
            parcel.extend_from_slice(&0i32.to_ne_bytes()); // trailing mode field
        });
        parcel.extend_from_slice(&1i32.to_ne_bytes()); // active mode ID
        parcel.extend_from_slice(&60.0f32.to_ne_bytes()); // render frame rate
        for value in [1i32, 0, 0] {
            // one native color mode, active native mode
            parcel.extend_from_slice(&value.to_ne_bytes());
        }
        // The generated reader accepts a body ending at activeColorMode.
        // Later capabilities retain their constructed defaults; do not invent
        // null encodings for its non-null HDR/refresh-rate parcelables.
    });
}

/// Android 17 IClipboard transaction order (IClipboard.java). The bridge
/// exports only text, not spans or attached objects. No clipboard contents
/// are logged.
static LAST_CLIP: std::sync::Mutex<Option<(String, Vec<u8>)>> = std::sync::Mutex::new(None);

fn clipboard_transaction(tr: &TransactionData) -> Option<Reply> {
    if tr.target_handle != handle_for("clipboard") {
        return None;
    }
    let data = if tr.data_ptr != 0 && tr.data_size > 0 {
        unsafe { std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize) }
    } else {
        &[]
    };
    let ok = |parcel: Vec<u8>| {
        let mut body = 0u32.to_ne_bytes().to_vec(); // AIDL Status: no exception
        body.extend_from_slice(&parcel);
        Some(Reply {
            parcel: body,
            objects: Vec::new(),
            flags: 0,
        })
    };
    let bool_reply = |value: bool| ok((i32::from(value)).to_ne_bytes().to_vec());
    match tr.code {
        1 | 2 => {
            // setPrimaryClip / setPrimaryClipAsPackage
            if std::env::var_os("PENGUDROID_TEST_CLIPBOARD").is_some() {
                eprintln!(
                    "[clipboard:test] setPrimaryClip parcel {} bytes",
                    data.len()
                );
                let _ = std::fs::write(
                    "/srv/shared/io.github.denizomer10/PenguDroid/cache/clipboard-test-parcel.bin",
                    data,
                );
            }
            let result = crate::clipboard::parse_clip_data(data).and_then(|clip| {
                let text = clip.text.unwrap_or_default();
                crate::clipboard::set(text.clone())?;
                *LAST_CLIP.lock().unwrap_or_else(|e| e.into_inner()) = Some((text, clip.raw));
                Ok(())
            });
            match result {
                Ok(()) => ok(Vec::new()),
                Err(error) => Some(Reply::unknown_transaction(
                    tr,
                    &format!("clipboard set: {error}"),
                )),
            }
        }
        3 => match crate::clipboard::clear() {
            // clearPrimaryClip
            Ok(()) => ok(Vec::new()),
            Err(error) => Some(Reply::unknown_transaction(
                tr,
                &format!("clipboard clear: {error}"),
            )),
        },
        4 => match crate::clipboard::get() {
            // getPrimaryClip
            Ok(Some(text)) => {
                let raw = LAST_CLIP
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .filter(|(saved, _)| saved == &text)
                    .map(|(_, raw)| raw.clone())
                    .unwrap_or_else(|| crate::clipboard::clip_data_parcel(&text));
                let mut parcel = 1u32.to_ne_bytes().to_vec();
                parcel.extend_from_slice(&raw);
                if std::env::var_os("PENGUDROID_TEST_CLIPBOARD").is_some() {
                    let _ = std::fs::write(
                        "/srv/shared/io.github.denizomer10/PenguDroid/cache/clipboard-test-get.bin",
                        &parcel,
                    );
                }
                ok(parcel)
            }
            Ok(None) => ok(0u32.to_ne_bytes().to_vec()),
            Err(error) => Some(Reply::unknown_transaction(
                tr,
                &format!("clipboard get: {error}"),
            )),
        },
        5 => match crate::clipboard::get() {
            // getPrimaryClipDescription
            Ok(Some(_)) => {
                let mut parcel = 1u32.to_ne_bytes().to_vec();
                parcel.extend_from_slice(&crate::clipboard::description_parcel());
                ok(parcel)
            }
            Ok(None) => ok(0u32.to_ne_bytes().to_vec()),
            Err(error) => Some(Reply::unknown_transaction(
                tr,
                &format!("clipboard description: {error}"),
            )),
        },
        6 => bool_reply(matches!(crate::clipboard::get(), Ok(Some(_)))), // hasPrimaryClip
        7 | 8 => ok(Vec::new()), // add/removePrimaryClipChangedListener
        9 => bool_reply(match crate::clipboard::get() {
            // hasClipboardText
            Ok(Some(text)) => !text.is_empty(),
            _ => false,
        }),
        10 => ok((-1i32).to_ne_bytes().to_vec()), // getPrimaryClipSource: null
        11 => bool_reply(false),                  // areClipboardAccessNotificationsEnabledForUser
        12 => ok(Vec::new()),                     // setClipboardAccessNotificationsEnabledForUser
        _ => Some(Reply::unknown_transaction(
            tr,
            "unsupported IClipboard transaction",
        )),
    }
}

/// Answer only the all-files access checks used by Environment. Returning an
/// empty success parcel otherwise defaults to MODE_ALLOWED/PERMISSION_GRANTED.
unsafe fn all_files_access_reply(tr: &TransactionData) -> Option<Reply> {
    let config = (*ALL_FILES_ACCESS.lock().unwrap_or_else(|e| e.into_inner()))?;
    let data = || {
        (tr.data_ptr != 0 && tr.data_size > 0)
            .then(|| std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize))
    };
    let result: i32 =
        if config.appops.contains(&tr.code) && tr.target_handle == handle_for("appops") {
            let args = after_interface_token(data()?, "com.android.internal.app.IAppOpsService")?;
            if u32_at(args, 0)? != config.manage_op {
                return None;
            }
            1 // AppOpsManager.MODE_IGNORED
        } else if config.activity.contains(&tr.code) && tr.target_handle == handle_for("activity") {
            let args = after_interface_token(data()?, "android.app.IActivityManager")?;
            if read_string16(args, 0)?.0.as_deref()
                != Some("android.permission.MANAGE_EXTERNAL_STORAGE")
            {
                return None;
            }
            -1 // PackageManager.PERMISSION_DENIED
        } else {
            return None;
        };
    let mut parcel = 0i32.to_ne_bytes().to_vec(); // no AIDL exception
    parcel.extend_from_slice(&result.to_ne_bytes());
    Some(Reply {
        parcel,
        objects: Vec::new(),
        flags: 0,
    })
}

/// Build the reply parcel for a transaction.
///
/// AIDL replies start with a status word; unavailable contracts in the
/// SurfaceComposer, display-event, service-manager, Codec2, media, focus, user,
/// thermal and input paths return a transport UNKNOWN_TRANSACTION instead of an
/// empty success parcel.
unsafe fn make_reply(tr: &TransactionData, pid: i32) -> Reply {
    if tr.code == 0 {
        return Reply::unknown_transaction(tr, "zero is not a Binder transaction code");
    }
    // Every hosted interface answers the transport's interface-descriptor
    // transaction with its own descriptor and no status word: `Binder.onTransact`
    // and `BpBinder::getInterfaceDescriptor` both read/write it that way. Without
    // this branch a caller that probes an interface (measured: `code=1598968902`
    // against `SurfaceFlingerAIDL` in the BBR2 run) is told the transaction is
    // unsupported instead of being told which interface it reached.
    if tr.code == IBINDER_INTERFACE_TRANSACTION {
        if let Some(descriptor) = hosted_interface_descriptor(tr.target_handle) {
            let parcel = string16(descriptor);
            return Reply {
                parcel,
                objects: Vec::new(),
                flags: 0,
            };
        }
    }
    if let Some(reply) = keystore2::transaction(tr) {
        return reply;
    }
    {
        let mut parcel = Vec::new();
        let mut objects = Vec::new();
        if input_method_transaction(tr, &mut parcel, &mut objects) {
            return Reply {
                parcel,
                objects,
                flags: 0,
            };
        }
    }
    if let Some(reply) = clipboard_transaction(tr) {
        return reply;
    }
    if let Some(reply) = all_files_access_reply(tr).or_else(|| location_permission::reply(tr)) {
        return reply;
    }
    if let Some(reply) = memory_info::transaction(tr) {
        return reply;
    }
    if let Some(reply) = activity_resolve::transaction(tr) {
        return reply;
    }
    if let Some(reply) = pending_broadcast::transaction(tr) {
        return reply;
    }
    if pending_broadcast::is_token(tr.target_handle) {
        return Reply::unknown_transaction(tr, "hosted PendingIntent tokens are not dispatchable");
    }
    let mut parcel = Vec::new();
    let mut objects = Vec::new();
    if is_hidl_request(tr)
        && (tr.target_handle == 0
            || name_for_handle(tr.target_handle).as_deref() == Some(HIDL_MANAGER_HANDLE))
    {
        parcel.extend_from_slice(&0i32.to_ne_bytes()); // HIDL Status::EX_NONE
        if let Err(reason) = hidl_service_manager_reply(tr, &mut parcel, &mut objects) {
            return Reply::unknown_transaction(tr, reason);
        }
        return Reply {
            parcel,
            objects,
            flags: 0,
        };
    }
    if is_surface_flinger(tr.target_handle) {
        if let Err(error) = require_api37() {
            return Reply::unknown_transaction(tr, &error);
        }
        let data = if tr.data_size > 0 && tr.data_ptr != 0 {
            std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
        } else {
            &[]
        };
        if first_string16(data).as_deref() == Some("android.ui.ISurfaceComposer") {
            // The C++ interface writes no AIDL status word and no payload for the
            // tags it accepts, so the reply body stays empty; libbinder carries the
            // `status_t` in the reply header.
            //
            // `SET_TRANSACTION_STATE` is a layer transaction for a compositor this
            // host does not have: it owns no layers, so "applied" is the honest
            // result and every update stays unobserved. It is counted and traced
            // instead of being silently swallowed.
            return match tr.code {
                ISC_CPP_BOOT_FINISHED | ISC_CPP_SET_TRANSACTION_STATE => {
                    let seen = CPP_TRANSACTION_STATES.fetch_add(1, Ordering::Relaxed) + 1;
                    if trace_enabled() {
                        diag(&format!(
                            "[binder]   -> C++ ISurfaceComposer tag={} accepted ({seen} transaction(s) dropped: no hosted layers)\n",
                            tr.code
                        ));
                    }
                    Reply {
                        parcel: Vec::new(),
                        objects: Vec::new(),
                        flags: 0,
                    }
                }
                _ => Reply::unknown_transaction(
                    tr,
                    "unimplemented API-37 android.ui.ISurfaceComposer tag",
                ),
            };
        }
        if first_string16(data).as_deref() != Some("android.gui.ISurfaceComposer") {
            // The rejection is only useful with the bytes that caused it: this
            // handle is reached by more than one interface, and a silent mismatch
            // cannot tell "wrong token" from "different method encoding".
            if trace_enabled() {
                let mut hex = String::new();
                for byte in data.iter().take(192) {
                    hex.push_str(&format!("{byte:02x}"));
                }
                diag(&format!(
                    "[binder] ISurfaceComposer code={} token mismatch: {} byte(s), first16={:?}, hex={hex}\n",
                    tr.code,
                    data.len(),
                    first_string16(data)
                ));
            }
            return Reply::unknown_transaction(
                tr,
                "API-37 android.gui.ISurfaceComposer token required",
            );
        }
        parcel.extend_from_slice(&0u32.to_ne_bytes()); // AIDL Status
        match tr.code {
            ISC_CREATE_DISPLAY_EVENT_CONNECTION => {
                push_flat_handle(&mut parcel, &mut objects, create_display_event_handle())
            }
            ISC_CREATE_CONNECTION => push_flat_handle(
                &mut parcel,
                &mut objects,
                handle_for("surface_composer_client"),
            ),
            ISC_GET_PHYSICAL_DISPLAY_IDS => {
                // one hosted display
                parcel.extend_from_slice(&1i32.to_ne_bytes());
                parcel.extend_from_slice(&0i64.to_ne_bytes());
            }
            ISC_GET_PHYSICAL_DISPLAY_TOKEN => {
                push_flat_handle(&mut parcel, &mut objects, handle_for("display_token"))
            }
            ISC_GET_STATIC_DISPLAY_INFO => push_static_display_info(&mut parcel),
            ISC_GET_DYNAMIC_DISPLAY_INFO => push_dynamic_display_info(&mut parcel),
            ISC_GET_COMPOSITION_PREFERENCE => push_sized_parcelable(&mut parcel, |parcel| {
                for value in [0i32, 1, 0, 1] {
                    parcel.extend_from_slice(&value.to_ne_bytes());
                }
            }),
            // Measured BpSurfaceComposer::getMaxAcquiredBufferCount in libgui.
            // BLASTBufferQueue::initialize requires a nonzero consumer count.
            ISC_GET_MAX_ACQUIRED_BUFFER_COUNT => parcel.extend_from_slice(&2i32.to_ne_bytes()),
            _ => {
                return Reply::unknown_transaction(
                    tr,
                    "unimplemented API-37 ISurfaceComposer method",
                )
            }
        }
        return Reply {
            parcel,
            objects,
            flags: 0,
        };
    }
    if name_for_handle(tr.target_handle).as_deref() == Some("pengudroid.activity_host") {
        let data = if tr.data_size != 0 && tr.data_ptr != 0 {
            std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
        } else {
            &[]
        };
        if !matches!(tr.code, 1 | 2) || first_string16(data).as_deref() != Some(ACTIVITY_HOST_DESCRIPTOR) {
            return Reply::unknown_transaction(tr, "unsupported hosted-activity registration");
        }
        let Some((_, at)) = read_string16(data, 12) else {
            return Reply::unknown_transaction(tr, "missing hosted-activity interface token");
        };
        let id_at = if tr.code == 1 { at + BINDER_OBJECT_WITH_STABILITY_SIZE } else { at };
        let Some(bytes) = data.get(id_at..id_at + 8) else {
            return Reply::unknown_transaction(tr, "missing activity token id");
        };
        let id = u64::from_ne_bytes(bytes.try_into().unwrap());
        let mut tokens = ACTIVITY_TOKENS.lock().unwrap_or_else(|e| e.into_inner());
        if id == 0 || tokens.len() >= 64 || tokens.values().any(|value| *value == id) {
            return Reply::unknown_transaction(tr, "activity token registration refused");
        }
        let mut reply = Reply { parcel: vec![0; 4], objects: Vec::new(), flags: 0 };
        let identity = if tr.code == 2 {
            let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
            push_flat_handle(&mut reply.parcel, &mut reply.objects, handle);
            ActivityToken::Remote(handle)
        } else {
            let Some((weak, cookie, _)) = find_local_binder(data).filter(|(_, _, p)| *p == at) else {
                return Reply::unknown_transaction(tr, "activity token must be a non-null local Binder");
            };
            ActivityToken::Local(weak, cookie)
        };
        if tokens.contains_key(&identity) {
            return Reply::unknown_transaction(tr, "activity token already registered");
        }
        tokens.insert(identity, id);
        return reply;
    }
    if trace_enabled() {
        let name = name_for_handle(tr.target_handle).unwrap_or_else(|| "?".to_string());
        diag(&format!(
            "[binder]   dispatch target={} ({name}) code={}\n",
            tr.target_handle, tr.code
        ));
    }
    if reply_has_status(tr.target_handle, tr.code) {
        parcel.extend_from_slice(&0u32.to_ne_bytes());
    }
    if tr.target_handle == handle_for("media.audio_policy") {
        let (codes, len) = audio_policy_empty_lists();
        if len > 2 && tr.code == codes[2] {
            // `getAttributesForStreamType(int)` returns an `AudioAttributes`
            // typed object. Serve the host-marshalled attributes; without an
            // installed payload the status-only fallthrough decodes as null,
            // which is what produced `AudioSystem: getAttributesForStreamType
            // Failed` in the bridged BBR2 run.
            let attrs = AUDIO_ATTRIBUTES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if !attrs.is_empty() {
                parcel.extend_from_slice(&1u32.to_ne_bytes()); // present
                parcel.extend_from_slice(&attrs);
                if trace_enabled() {
                    diag(&format!(
                        "[binder]   -> AudioAttributes ({} bytes)\n",
                        attrs.len()
                    ));
                }
            }
        } else if len > 3 && tr.code == codes[3] {
            // `getStreamTypeForAttributes(AudioAttributes)` returns the legacy
            // stream type as a bare int. The only attributes we ever serve are
            // media/music, whose legacy stream is STREAM_MUSIC (3); answering 0
            // (STREAM_VOICE_CALL) made `getAudioAttributesForLegacyStream`
            // reject the round trip.
            parcel.extend_from_slice(&3u32.to_ne_bytes()); // STREAM_MUSIC
            if trace_enabled() {
                diag("[binder]   -> stream type 3 (STREAM_MUSIC)\n");
            }
        } else if codes[..len].contains(&tr.code) {
            // `listAudioPorts(role, type, out int num_ports, out AudioPort[],
            // out int generation)` and `listAudioPatches(out int num_patches,
            // out AudioPatch[], out int generation)`. No ports or patches are
            // modelled: `AudioTrack`/`AAudio` reach the host through the
            // forwarder without a framework port, so the truthful answer is an
            // empty list. Both out parameters are counts, and both are zero, so
            // the reply parses the same way whichever order this revision
            // declares them in — and a zero count means the framework never
            // reads an entry.
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // no ports/patches
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // generation 0
            if trace_enabled() {
                diag("[binder]   -> audio policy list: nothing modelled\n");
            }
        }
        // Any other audio-policy method keeps the fallthrough it had before
        // this table existed; inventing a reply for e.g. getOutputForAttr would
        // hand the framework a handle to a device we do not have.
    }
    if name_for_handle(tr.target_handle).as_deref() == Some(BILLING_SERVICE) {
        // Hosted Play Billing: the status word was already written above, so
        // the body is an int or a marshalled Bundle depending on the code.
        // Play Billing proxies (zzau.zza in billing 8.3.0) consume TWO ints
        // before the payload — `readInt()` status plus `readException()`'s
        // unconditional code read — so an extra 0 (no exception) word must
        // sit between the status and the int/Bundle payload. Without it the
        // first payload word is eaten as the exception code and a Bundle
        // reply's "BNDL" magic lands on `readBundle`'s length read
        // ("Bundle length is not aligned by 4").
        parcel.extend_from_slice(&0i32.to_ne_bytes()); // exception code: none
        let data = if tr.data_size > 0 && tr.data_ptr != 0 {
            unsafe { std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize) }
        } else {
            &[]
        };
        let descriptor = hosted_interface_descriptor(tr.target_handle).unwrap_or("");
        let body = after_interface_token(data, descriptor).unwrap_or(&[]);
        let is_supported_code = *BILLING_IS_SUPPORTED
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if tr.code == is_supported_code && is_supported_code != 0 {
            // isBillingSupported(apiVersion, packageName, type) returns a
            // RESPONSE_* code: 0 (RESPONSE_OK) when vending supports the
            // requested item type, 3 (BILLING_UNAVAILABLE) otherwise. The
            // body is [i32 apiVersion][String packageName][String type];
            // echoing apiVersion back made every probe look like
            // BILLING_UNAVAILABLE, so BillingClient disconnected and retried
            // forever. Answer OK for the standard "inapp"/"subs" types.
            const RESPONSE_OK: i32 = 0;
            const BILLING_UNAVAILABLE: i32 = 3;
            let api_version = body
                .get(..4)
                .map(|b| i32::from_ne_bytes(b.try_into().unwrap()))
                .unwrap_or(3);
            let item_type = body
                .get(4..)
                .and_then(|rest| {
                    read_string16(rest, 0)
                        .or_else(|| read_string8(rest, 0))
                        .and_then(|(_pkg, next)| {
                            read_string16(rest, next)
                                .or_else(|| read_string8(rest, next))
                                .map(|(t, _)| t)
                        })
                })
                .flatten();
            let response = match item_type.as_deref() {
                Some("inapp") | Some("subs") => RESPONSE_OK,
                _ => BILLING_UNAVAILABLE,
            };
            parcel.extend_from_slice(&response.to_ne_bytes());
            if trace_enabled() {
                diag(&format!(
                    "[binder]   -> billing isBillingSupported code={} apiVersion={api_version} type={item_type:?} response={response}\n",
                    tr.code
                ));
            }
        } else if let Some(reply) = BILLING_REPLIES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&tr.code)
        {
            match reply {
                BillingReply::Int(value) => parcel.extend_from_slice(&value.to_ne_bytes()),
                BillingReply::Bundle(bytes) => parcel.extend_from_slice(bytes),
            }
            if trace_enabled() {
                diag(&format!(
                    "[binder]   -> billing code={} reply={} total={} bytes\n",
                    tr.code,
                    match reply {
                        BillingReply::Int(_) => "int",
                        BillingReply::Bundle(_) => "bundle",
                    },
                    parcel.len()
                ));
            }
        } else if trace_enabled() {
            diag(&format!(
                "[binder]   -> billing code={} has no installed reply (status-only fallthrough)\n",
                tr.code
            ));
        }
    }
    if tr.target_handle == handle_for(PACKAGE_INSTALLER) {
        let Some(codes) = *PACKAGE_INSTALLER_CODES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        else {
            return Reply::unknown_transaction(tr, "PackageInstaller codes unavailable");
        };
        // No hosted install sessions: callbacks have no events to deliver.
        if codes.lists.contains(&tr.code) {
            parcel.extend_from_slice(&1u32.to_ne_bytes()); // present ParceledListSlice
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // empty
        } else if tr.code == codes.session_info {
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // null SessionInfo
        } else if !codes.callbacks.contains(&tr.code) {
            // A status-only reply would report success for e.g. uninstall().
            parcel.clear();
            parcel.extend_from_slice(&(-7i32).to_ne_bytes()); // EX_UNSUPPORTED_OPERATION
            parcel.extend_from_slice(&string16("Package installation is not supported"));
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // no remote stack trace
        }
    }
    if tr.target_handle == handle_for("package") {
        let installer = *PACKAGE_INSTALLER_CODES
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if installer.is_some_and(|codes| tr.code == codes.get_installer) {
            push_flat_handle(&mut parcel, &mut objects, handle_for(PACKAGE_INSTALLER));
            return Reply {
                parcel,
                objects,
                flags: 0,
            };
        }
        let queries = SERVICE_QUERIES.lock().unwrap_or_else(|e| e.into_inner());
        let mut own_service_answered = false;
        if tr.code == queries.0 && queries.0 != 0 && tr.data_size > 0 && tr.data_ptr != 0 {
            let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
            if let Some((package, action)) = service_query(data) {
                let hosted = HOSTED_PACKAGE.lock().unwrap_or_else(|e| e.into_inner());
                if hosted.as_deref() == Some(package.as_str()) {
                    own_service_answered = true;
                    parcel.extend_from_slice(&1u32.to_ne_bytes());
                    if let Some(body) = queries.1.get(&action) {
                        parcel.extend_from_slice(body);
                    } else {
                        parcel.extend_from_slice(&0u32.to_ne_bytes()); // empty slice
                    }
                }
            }
        }
        drop(queries);
        let installed = VENDING_QUERY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some((code, body)) = installed {
            if tr.code == code && !own_service_answered {
                let data = if tr.data_size > 0 && tr.data_ptr != 0 {
                    unsafe {
                        std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
                    }
                } else {
                    &[]
                };
                // Substring search on the raw payload in both string
                // encodings: some callers marshal String16 (UTF-16LE), API-37
                // can marshal String8 (ASCII) — the action string itself
                // embeds the package name either way.
                let needle16: Vec<u8> = "com.android.vending"
                    .encode_utf16()
                    .flat_map(|u| u.to_ne_bytes())
                    .collect();
                let needle8 = b"com.android.vending".to_vec();
                let targets_vending = (data.len() >= needle16.len()
                    && data
                        .windows(needle16.len())
                        .any(|w| w == needle16.as_slice()))
                    || (data.len() >= needle8.len()
                        && data.windows(needle8.len()).any(|w| w == needle8.as_slice()));
                if targets_vending {
                    // `queryIntentServices` returns a `ParceledListSlice`
                    // read with `readTypedObject`: presence word, then the
                    // marshalled slice body the host installed. The status
                    // word was already written above. The reply only applies
                    // to vending-targeted probes; every other
                    // queryIntentServices call keeps its fallthrough.
                    parcel.extend_from_slice(&1u32.to_ne_bytes());
                    parcel.extend_from_slice(&body);
                    if trace_enabled() {
                        diag(&format!(
                            "[binder]   -> queryIntentServices code={} vending ResolveInfo list ({} bytes)\n",
                            tr.code,
                            body.len()
                        ));
                    }
                }
            }
        }
    }
    // ConnectivityManager passes its callback Handler as an IMessenger in
    // requestNetwork/listenForNetwork. A real ConnectivityService immediately
    // notifies a newly registered default callback of the current network.
    // Without this initial message, getActiveNetwork() works but applications
    // waiting for NetworkCallback.onAvailable still display "no connection".
    if tr.target_handle == handle_for("connectivity") && tr.data_size > 0 && tr.data_ptr != 0 {
        let message = CONNECTIVITY_CALLBACK_MESSAGE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !message.is_empty() {
            let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
            if let Some((weak, cookie, at)) = find_local_binder(data) {
                let mut body = aidl_interface_token("android.os.IMessenger");
                body.extend_from_slice(&message);
                APP_TX_QUEUE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_back(PendingAppTransaction {
                        weak,
                        cookie,
                        code: 1, // IMessenger.send(Message), oneway
                        flags: TF_ONE_WAY,
                        parcel: body,
                    });
                if trace_enabled() {
                    diag(&format!(
                        "[binder] queued connectivity CALLBACK_AVAILABLE for IMessenger cookie={cookie:#x} (object at {at})\n"
                    ));
                }
            }
        }
    }

    // Any transaction that carries a local binder object is a client handing us
    // a node it wants called back on. `attachApplication` is the one that
    // matters: its object is the app's `ApplicationThread`.
    if tr.data_size > 0 && tr.data_ptr != 0 {
        let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
        if let Some((weak, cookie, at)) = find_local_binder(data) {
            let previous = APP_THREAD_WEAK.swap(weak, Ordering::Relaxed);
            APP_THREAD_COOKIE.store(cookie, Ordering::Relaxed);
            if previous != weak && trace_enabled() {
                diag(&format!(
                    "[binder] captured local Binder (object at offset {at}, target handle {})\n",
                    tr.target_handle
                ));
            }
            if std::env::var_os("PENGUDROID_BINDER_PROBE").is_some() {
                seed_probe_codes();
                APP_THREAD_PROBE.store(true, Ordering::Relaxed);
            }
        }
    }

    if tr.target_handle == 0 && !is_hidl_request(tr) {
        let codes = *SERVICE_MANAGER_CODES
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(metadata) = service_manager_shape(codes, tr.code) else {
            return Reply::unknown_transaction(
                tr,
                "IServiceManager codes not installed or method unsupported",
            );
        };
        let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
        let Some(name) = last_string16(data) else {
            return Reply::unknown_transaction(tr, "IServiceManager request has no service name");
        };
        let handle = (name != "autofill").then(|| handle_for(&name));
        push_service_reply(&mut parcel, &mut objects, handle, metadata);
    }
    if tr.target_handle == handle_for("codec2") {
        if !crate::codec2::available() {
            return Reply::unknown_transaction(
                tr,
                "native Codec2 component store unavailable; no placeholder service",
            );
        }
        // Only the real backend may list codecs or create components. Its
        // captured reply owns the native service's marshalling contract.
        if tr.data_size > 0 && tr.data_ptr != 0 && tr.code < 0x0F00_0000 {
            let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
            let offsets: Vec<u64> = if tr.offsets_ptr != 0 && tr.offsets_size > 0 {
                std::slice::from_raw_parts(
                    tr.offsets_ptr as *const u64,
                    (tr.offsets_size / 8) as usize,
                )
                .to_vec()
            } else {
                Vec::new()
            };
            return codec2_dispatch_reply(tr, crate::codec2::dispatch(tr.code, data, &offsets));
        }
        // Preserve the existing versioned base-interface chain only for a real
        // store. Forwarding its synchronous native reply would leave borrowed
        // hidl_vec storage dangling after onTransact returns.
        if tr.code == HIDL_INTERFACE_CHAIN {
            let chain = [
                "android.hardware.media.c2@1.0::IComponentStore",
                "android.hardware.media.c2@1.0::ICodec2",
                "android.hidl.base@1.0::IBase",
            ];
            push_hidl_string_vec(&mut parcel, &mut objects, &chain);
        } else {
            return Reply::unknown_transaction(
                tr,
                "native Codec2 dispatch unavailable or method unsupported; no fabricated reply",
            );
        }
    }

    if tr.target_handle == handle_for("activity_task")
        && tr.code
            == APPLICATION_TRANSACTION_CODES
                .lock()
                .unwrap_or_else(|e| e.into_inner())[0]
    {
        push_flat_handle(
            &mut parcel,
            &mut objects,
            handle_for("activity_client_controller"),
        );
        if trace_enabled() {
            diag("[binder]   -> activity_client_controller handle\n");
        }
    }
    if tr.target_handle == handle_for("activity") && trace_enabled() {
        // Identify service calls by the UTF-16 strings they carry: an
        // `Intent`'s component name is plain UTF-16, so dumping the text of the
        // request parcel says which AIDL method a transaction code is far
        // faster than guessing transaction numbers.
        let mut text = String::new();
        if tr.data_size > 0 && tr.data_ptr != 0 {
            let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
            let mut run: Vec<u16> = Vec::new();
            let mut i = 0usize;
            while i + 1 < data.len() {
                let unit = u16::from_ne_bytes([data[i], data[i + 1]]);
                if (0x20..0x7f).contains(&unit) {
                    run.push(unit);
                } else {
                    if run.len() >= 4 {
                        if !text.is_empty() {
                            text.push('|');
                        }
                        text.push_str(&String::from_utf16_lossy(&run));
                    }
                    run.clear();
                }
                i += 2;
            }
            if run.len() >= 4 {
                if !text.is_empty() {
                    text.push('|');
                }
                text.push_str(&String::from_utf16_lossy(&run));
            }
        }
        diag(&format!(
            "[binder]   activity code={} data={} strings={}\n",
            tr.code, tr.data_size, text
        ));
    }
    let application_codes = *APPLICATION_TRANSACTION_CODES
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let start_service = application_codes[2];
    let bind_service = application_codes[3];
    let bind_service_instance = application_codes[4];
    if tr.target_handle == handle_for("activity")
        && (tr.code == start_service || tr.code == bind_service || tr.code == bind_service_instance)
    {
        // The player lives in the app's own process (`PlayerService`), and with
        // no system_server nothing schedules its creation, so these two calls
        // are the whole reason a service never starts. The reply shapes matter:
        // `startService` returns a `ComponentName` (`[status][present][pkg][cls]`)
        // and returns **null** to mean "not found", which is what makes the app
        // give up; `bindService` returns an `int` where a negative value throws.
        let data = if tr.data_size > 0 && tr.data_ptr != 0 {
            std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
        } else {
            &[][..]
        };
        let bind = tr.code != start_service;
        let route = if bind {
            SERVICE_ROUTE.with(|slot| slot.replace(0))
        } else {
            0
        };
        // A bind without an exact recipient cannot be delivered. Reject it
        // synchronously rather than reporting success and guessing a callback.
        let component = service_component(data, bind).filter(|(pkg, cls, _)| {
            (!bind || route != 0) && service_record_fits(pkg, cls, data)
        });
        if trace_enabled() {
            diag(&format!(
                "[binder]   -> {} component={component:?}\n",
                if tr.code == start_service {
                    "startService"
                } else {
                    "bindService"
                }
            ));
        }
        if tr.code == start_service {
            match &component {
                Some((pkg, cls, _)) => {
                    parcel.extend_from_slice(&1u32.to_ne_bytes()); // present
                    parcel.extend_from_slice(&string16(pkg));
                    parcel.extend_from_slice(&string16(cls));
                }
                None => parcel.extend_from_slice(&0u32.to_ne_bytes()), // null
            }
        } else {
            // ContextImpl.bindServiceCommon returns false for a zero result.
            parcel.extend_from_slice(&u32::from(component.is_some()).to_ne_bytes());
        }
        if let Some((pkg, cls, intent_offset)) = component {
            // The host unmarshals the original Intent so onBind sees its action
            // and onStartCommand receives the original extras.
            note_service_request(pkg, cls, route, data, intent_offset);
        }
    }
    let lifecycle = *ACTIVITY_LIFECYCLE_CODES
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let start_activity = (tr.target_handle == handle_for("activity_task")
        && tr.code == lifecycle[0])
        || (tr.target_handle == handle_for("activity") && tr.code == lifecycle[1]);
    if start_activity {
        let Some(results) = *ACTIVITY_START_RESULTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        else {
            return Reply::unknown_transaction(
                tr,
                "framework activity-start result codes not installed",
            );
        };
        let data = if tr.data_size > 0 && tr.data_ptr != 0 {
            std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
        } else {
            &[][..]
        };
        let offsets = if tr.offsets_ptr == 0 || tr.offsets_size == 0 {
            &[][..]
        } else {
            std::slice::from_raw_parts(tr.offsets_ptr as *const u64, (tr.offsets_size / 8) as usize)
        };
        let intent = start_activity_intent_at(data);
        let web_url = intent.and_then(|at| web_view_intent(data, at));
        match (activity_intent(data), web_url) {
            (Some((intent_offset, pkg, cls)), _)
                if note_activity_start(&pkg, &cls, data, intent_offset, offsets) =>
            {
                // `ActivityManager.START_SUCCESS`. The request is now owned by
                // the main-thread host, which is the only place an Activity can
                // be created; the reply is not a claim that it has finished
                // launching.
                parcel.extend_from_slice(&results[0].to_ne_bytes());
                if trace_enabled() {
                    diag(&format!(
                        "[binder]   -> startActivity admitted {pkg}/{cls} intent_offset={intent_offset}\n"
                    ));
                }
            }
            (_, Some(url)) => {
                let result = match crate::host_surface::open_web_url(url) {
                    Ok(()) => results[0],
                    Err(error) => {
                        diag(&format!("[binder] web link could not be handed to the Qt host: {error}\n"));
                        results[1]
                    }
                };
                parcel.extend_from_slice(&result.to_ne_bytes());
            }
            _ if intent.is_some_and(|at| {
                file_pick_intent(data, at, offsets).is_some_and(note_file_pick)
            }) => {
                // An implicit file-selection intent. The Qt host opens the
                // system picker and the guest dispatches the activity result
                // to the original caller.
                parcel.extend_from_slice(&results[0].to_ne_bytes());
            }
            (other, _) => {
                let reason = match other {
                    Some((_, ref pkg, ref cls)) => format!(
                        "startActivity for {pkg}/{cls} was not admitted (manifest, package, queue or size limit)"
                    ),
                    None => "startActivity Intent malformed or no supported handler".to_string(),
                };
                if trace_enabled() {
                    let mut hex = String::new();
                    for byte in data.iter().take(512) {
                        hex.push_str(&format!("{byte:02x}"));
                    }
                    diag(&format!(
                        "[binder] startActivity parse failed: {} bytes, hex={hex}\n",
                        data.len()
                    ));
                }
                diag(&format!("[binder] {reason}\n"));
                // A recognized but rejected start must return a fatal framework
                // result. UNKNOWN_TRANSACTION alone is insufficient: some
                // generated proxies read a zero default after transact(false),
                // accidentally treating rejection as START_SUCCESS.
                let result = match other {
                    None => results[1],
                    Some((_, ref package, ref class))
                        if HOSTED_PACKAGE
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_deref()
                            != Some(package.as_str())
                            || !HOSTED_ACTIVITIES
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .contains(class) =>
                    {
                        results[2]
                    }
                    Some(_) => results[3],
                };
                parcel.extend_from_slice(&result.to_ne_bytes());
            }
        }
    }
    let finish_descriptor = if tr.target_handle == handle_for("activity") && tr.code == lifecycle[2]
    {
        Some("android.app.IActivityManager")
    } else if tr.target_handle == handle_for("activity_client_controller")
        && tr.code == lifecycle[3]
    {
        Some("android.app.IActivityClientController")
    } else {
        None
    };
    if let Some(descriptor) = finish_descriptor {
        let data = if tr.data_size != 0 && tr.data_ptr != 0 {
            std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
        } else {
            &[]
        };
        let admitted = activity_finish_token(data, descriptor).is_some_and(|(token, result, at)| {
            if at == 0 {
                note_activity_finish(token, result, &[], 0)
            } else if tr.offsets_size <= 8 && ACTIVITY_BACK_CODES.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                // A raw Parcel copy cannot carry additional Binder objects or fds.
                note_activity_finish(token, result, &data[..data.len() - 4], at)
            } else {
                false
            }
        });
        parcel.extend_from_slice(&i32::from(admitted).to_ne_bytes());
    }
    if tr.target_handle == handle_for("activity")
        && tr.code
            == APPLICATION_TRANSACTION_CODES
                .lock()
                .unwrap_or_else(|e| e.into_inner())[1]
    {
        let info = PROVIDER_INFO
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !info.is_empty() {
            // API-37 ContentProviderHolder.writeToParcel (frameworks/base 94b4c16):
            // ProviderInfo, provider/connection binders, then three int flags.
            // readTypedObject supplies the presence int before the holder.
            parcel.extend_from_slice(&1u32.to_ne_bytes());
            parcel.extend_from_slice(&info);
            let handle = handle_for("settings_provider");
            push_flat_handle(&mut parcel, &mut objects, handle);
            push_flat_handle(&mut parcel, &mut objects, handle);
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // noReleaseNeeded
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // mLocal
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // noReleaseNeededIfUnstable
            if trace_enabled() {
                diag(&format!(
                    "[binder]   -> ContentProviderHolder ({} bytes)\n",
                    info.len()
                ));
            }
        }
    }
    let media_name = name_for_handle(tr.target_handle);
    if matches!(
        media_name.as_deref(),
        Some(
            "media_session"
                | "media_session_session"
                | "media_session_controller"
                | "media_session_queue"
                | "media.metrics"
                | "media_metrics"
        )
    ) {
        let Some(codes) = *MEDIA_TRANSACTION_CODES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        else {
            return Reply::unknown_transaction(tr, "API-37 media Stub transactions not installed");
        };
        match (media_name.as_deref(), tr.code) {
            (Some("media_session"), code) if code == codes[0] => {
                // MediaSession's constructor requires non-null session/controller
                // handles. These placeholders do not publish a real media session.
                push_flat_handle(
                    &mut parcel,
                    &mut objects,
                    handle_for("media_session_session"),
                );
            }
            (Some("media_session_session"), code) if code == codes[1] => {
                push_flat_handle(
                    &mut parcel,
                    &mut objects,
                    handle_for("media_session_controller"),
                );
            }
            (Some("media_session_session"), code) if code == codes[2] => {
                // Preserve the non-null result required by ParcelableListBinder.send.
                // Queue transfer itself is unsupported and must not report success.
                push_flat_handle(&mut parcel, &mut objects, handle_for("media_session_queue"));
            }
            (Some("media.metrics" | "media_metrics"), code) if code == codes[3] => {
                // PlaybackSession's @NonNull validation requires a nonempty ID.
                // Both the servicemanager and Context service names reach here.
                parcel.extend_from_slice(&string16(&format!(
                    "pengudroid-playback-{}",
                    NEXT_HANDLE.fetch_add(1, Ordering::Relaxed)
                )));
            }
            (Some("media.metrics" | "media_metrics"), code)
                if MEDIA_METRIC_REPORTS.lock().unwrap_or_else(|e| e.into_inner())
                    .is_some_and(|reports| reports.contains(&code)) =>
            {
                let data = if tr.data_size != 0 && tr.data_ptr != 0 {
                    std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
                } else {
                    &[]
                };
                if after_interface_token(data, "android.media.metrics.IMediaMetricsManager").is_none() {
                    return Reply::unknown_transaction(tr, "invalid IMediaMetricsManager interface");
                }
            }
            (Some("media_session_session"), code) => {
                // The queue arms above answer ISession's two handle getters;
                // every other ISession method that reached the framework from
                // here is a setter the hosted session records locally.
                let Some(op) = MEDIA_SESSION_TRANSACTIONS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .and_then(|table| table.operation(code))
                else {
                    return Reply::unknown_transaction(
                        tr,
                        "unimplemented ISession method: setters need \
                         __pengudroid_binder_set_media_session_transactions",
                    );
                };
                let data = if tr.data_size != 0 && tr.data_ptr != 0 {
                    std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
                } else {
                    &[]
                };
                // SetFlags(int) and SetCurrentVolume(int) carry their value as
                // the first parcel word; no other recorded setter reads one.
                let word = data
                    .get(0..4)
                    .map(|word| i32::from_ne_bytes(word.try_into().unwrap()))
                    .unwrap_or(0);
                if op == Operation::IsPlaybackActive {
                    parcel.extend_from_slice(
                        &i32::from(MEDIA_SESSION.playback_active()).to_ne_bytes(),
                    );
                } else {
                    MEDIA_SESSION.apply(op, word, word);
                    if op == Operation::Disconnect {
                        MEDIA_SESSION.reset();
                    }
                }
                if trace_enabled() {
                    unsafe {
                        diag(&format!("[binder]   -> ISession {op:?}\n"));
                    }
                }
            }
            _ => {
                return Reply::unknown_transaction(
                    tr,
                    "unimplemented media method (including controller and queue transfer)",
                )
            }
        }
    }
    if tr.target_handle == handle_for("media.resource_manager") {
        // `MediaCodec::init` returns `ResourceManagerServiceProxy::init()`'s
        // error verbatim (`0x12d348: mov %r14d,%eax; ret`), so a missing
        // resource manager makes every `createDecoderByType` fail with
        // `UNKNOWN_ERROR` before codec2 is ever reached. The proxy only needs
        // the binder to answer `INTERFACE_TRANSACTION` with its descriptor;
        // every other call is a no-op that succeeds.
        if tr.code == INTERFACE_TRANSACTION {
            parcel.extend_from_slice(&string16("android.media.IResourceManagerService"));
            if trace_enabled() {
                diag("[binder]   -> resource manager descriptor\n");
            }
        }
    }
    if tr.target_handle == handle_for("settings_provider") {
        let data = if tr.data_size > 0 && tr.data_ptr != 0 {
            Some(std::slice::from_raw_parts(
                tr.data_ptr as *const u8,
                tr.data_size as usize,
            ))
        } else {
            None
        };
        provider_reply(tr.code, data, &mut parcel, &mut objects);
    }
    if tr.target_handle == handle_for("empty_cursor") {
        // `BulkCursorToCursorAdaptor.close()` and `.getWindow()` are the only
        // calls a zero-row cursor makes.
        match tr.code {
            IBC_GET_CURSOR_WINDOW => {
                parcel.extend_from_slice(&0u32.to_ne_bytes()); // no exception
                parcel.extend_from_slice(&0u32.to_ne_bytes()); // null window
            }
            _ => parcel.extend_from_slice(&0u32.to_ne_bytes()),
        }
        if trace_enabled() {
            diag(&format!("[binder]   -> empty cursor code {}\n", tr.code));
        }
    }
    if tr.target_handle == handle_for("user") {
        let Some(codes) = *USER_TRANSACTION_CODES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        else {
            return Reply::unknown_transaction(
                tr,
                "API-37 IUserManager Stub transactions not installed",
            );
        };
        if !codes.contains(&tr.code) {
            return Reply::unknown_transaction(tr, "unimplemented IUserManager method");
        }
        // The hosted user is unlocked, allowing credential-encrypted preferences
        // and provider lookup. Only the two installed unlock queries answer true.
        parcel.extend_from_slice(&1u32.to_ne_bytes());
    }
    if tr.target_handle == handle_for("audio") {
        let Some(table) = *AUDIO_FOCUS_TRANSACTIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        else {
            return Reply::unknown_transaction(
                tr,
                "API-37 audio-focus Stub transactions not installed",
            );
        };
        match table.operation(tr.code) {
            Some(crate::audiofocus::Operation::Request) => {
                let data = if tr.data_size > 0 && tr.data_ptr != 0 {
                    std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
                } else {
                    &[]
                };
                // AIDL order: AudioAttributes, durationHint, IBinder client.
                // Locate the real client object instead of guessing the
                // variable-length AudioAttributes parcel's size.
                let gain = find_local_binder(data)
                    .and_then(|(_, _, at)| {
                        let from = at.checked_sub(4)?;
                        Some(i32::from_ne_bytes(data.get(from..at)?.try_into().ok()?))
                    })
                    .unwrap_or(0);
                let result = AUDIO_FOCUS.request(gain);
                parcel.extend_from_slice(&result.to_ne_bytes());
                if trace_enabled() {
                    diag(&format!(
                        "[binder]   -> audio focus gain={gain} result={result}\n"
                    ));
                }
            }
            Some(crate::audiofocus::Operation::Abandon) => {
                parcel.extend_from_slice(&AUDIO_FOCUS.abandon().to_ne_bytes())
            }
            Some(crate::audiofocus::Operation::Unregister) => {
                AUDIO_FOCUS.abandon();
            }
            Some(crate::audiofocus::Operation::Current) => {
                parcel.extend_from_slice(&AUDIO_FOCUS.current().to_ne_bytes())
            }
            Some(crate::audiofocus::Operation::SetCapturePolicy) => {
                // `setAllowedCapturePolicy(int capturePolicy)`: one int32 after
                // the interface token; the reply is the AudioManager result code.
                let data = if tr.data_size > 0 && tr.data_ptr != 0 {
                    std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
                } else {
                    &[]
                };
                let policy = after_interface_token(data, "android.media.IAudioService")
                    .and_then(|args| args.get(..4))
                    .map(|b| i32::from_ne_bytes(b.try_into().unwrap()))
                    .unwrap_or(0);
                let result = CAPTURE_POLICY.set(policy);
                parcel.extend_from_slice(&result.to_ne_bytes());
                if trace_enabled() {
                    diag(&format!(
                        "[binder]   -> setAllowedCapturePolicy policy={policy} result={result}\n"
                    ));
                }
            }
            Some(crate::audiofocus::Operation::GetCapturePolicy) => {
                let policy = CAPTURE_POLICY.get();
                parcel.extend_from_slice(&policy.to_ne_bytes());
                if trace_enabled() {
                    diag(&format!(
                        "[binder]   -> getAllowedCapturePolicy policy={policy}\n"
                    ));
                }
            }
            None => {
                // Player/recorder lifecycle: trackPlayer (index 0) and
                // trackRecorder (index 4) return an int id; the rest are void
                // and keep the status-only reply.
                let players = *AUDIO_PLAYER_TRANSACTIONS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                match players.and_then(|p| p.iter().position(|&c| c == tr.code)) {
                    Some(0) | Some(4) => {
                        let id =
                            AUDIO_PLAYER_NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        parcel.extend_from_slice(&id.to_ne_bytes());
                        if trace_enabled() {
                            diag(&format!("[binder]   -> audio player id={id}\n"));
                        }
                    }
                    Some(_) => {}
                    None => {
                        return Reply::unknown_transaction(tr, "unimplemented IAudioService method")
                    }
                }
            }
        }
    }
    if tr.target_handle == handle_for("input") {
        let Some(codes) = *INPUT_TRANSACTION_CODES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        else {
            return Reply::unknown_transaction(
                tr,
                "API-37 IInputManager Stub transactions not installed",
            );
        };
        let Some(operation) = codes
            .iter()
            .position(|&code| code != 0 && code == tr.code)
            .map(|i| INPUT_OPERATIONS[i])
        else {
            return Reply::unknown_transaction(tr, "unimplemented IInputManager method");
        };
        let data = if tr.data_size > 0 && tr.data_ptr != 0 {
            std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
        } else {
            &[]
        };
        let Some(args) = crate::virtual_input::arguments(data) else {
            return Reply::unknown_transaction(tr, "invalid IInputManager interface token");
        };
        let device = VIRTUAL_INPUT_DEVICE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let gamepad = VIRTUAL_GAMEPAD_DEVICE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(body) =
            crate::virtual_input::reply_with_devices(operation, args, &device, &gamepad)
        else {
            return Reply::unknown_transaction(
                tr,
                "unsupported or malformed IInputManager arguments",
            );
        };
        parcel.extend_from_slice(&body);
    }
    if tr.target_handle == handle_for("display") && tr.code == IDM_GET_DISPLAY_INFO {
        let info = DISPLAY_INFO
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !info.is_empty() {
            // `getDisplayInfo` reads the result with `readTypedObject`.
            parcel.extend_from_slice(&1u32.to_ne_bytes());
            parcel.extend_from_slice(&info);
            if trace_enabled() {
                diag(&format!(
                    "[binder]   -> DisplayInfo ({} bytes)\n",
                    info.len()
                ));
            }
        }
    }
    if tr.target_handle == handle_for("package")
        && matches!(
            tr.code,
            IPM_SET_COMPONENT_ENABLED_SETTING | IPM_GET_COMPONENT_ENABLED_SETTING
        )
    {
        let data = if tr.data_size > 0 && tr.data_ptr != 0 {
            unsafe { std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize) }
        } else {
            &[][..]
        };
        let Some((package, class, after_component)) = package_component_argument(data) else {
            return Reply::unknown_transaction(tr, "invalid ComponentName argument");
        };
        let key = (package, class);
        if tr.code == IPM_SET_COMPONENT_ENABLED_SETTING {
            let Some(state) = u32_at(data, after_component).map(|value| value as i32) else {
                return Reply::unknown_transaction(tr, "missing component enabled state");
            };
            COMPONENT_ENABLED_SETTINGS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key.clone(), state);
            unsafe {
                diag(&format!(
                    "[binder] component enabled setting {}/{} := {state}\n",
                    key.0, key.1
                ));
            }
            // setComponentEnabledSetting returns void: only the Status word.
        } else {
            let state = COMPONENT_ENABLED_SETTINGS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .copied()
                .unwrap_or(0); // COMPONENT_ENABLED_SETTING_DEFAULT
            parcel.extend_from_slice(&state.to_ne_bytes());
            unsafe {
                diag(&format!(
                    "[binder] component enabled setting {}/{} = {state}\n",
                    key.0, key.1
                ));
            }
        }
    }
    if tr.target_handle == handle_for("package")
        && matches!(tr.code, IPM_GET_PACKAGE_INFO | IPM_GET_APPLICATION_INFO | package_query::GET_PACKAGE_UID)
    {
        let data = if tr.data_ptr != 0 {
            std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
        } else {
            &[]
        };
        if !package_query::reply(tr.code, data, &mut parcel) {
            return Reply::unknown_transaction(tr, "invalid package metadata arguments");
        }
    }
    if tr.target_handle == handle_for("surface_composer_client") {
        if let Err(error) = require_api37() {
            return Reply::unknown_transaction(tr, &error);
        }
        if tr.code != ISCC_CREATE_SURFACE {
            return Reply::unknown_transaction(
                tr,
                "unimplemented API-37 ISurfaceComposerClient method",
            );
        }
        // `CreateSurfaceResult createSurface(@utf8InCpp String name, int flags,
        //   @nullable IBinder parent, in LayerMetadata metadata)`
        //
        // The reply is `[Status][CreateSurfaceResult]` and the parcelable is
        // written by `android::gui::CreateSurfaceResult::writeToParcel`
        // (disassembled from the shipped `libgui.so`):
        //
        //   int32    size prefix
        //   binder   handle    (+ stability word)
        //   int32    layerId
        //   String16 layerName
        //   int32    transformHint
        //
        // `Parcel::readData(Parcelable*)` reads the `kNonNullParcelableFlag`
        // word first and returns `UNEXPECTED_NULL` when it is not 1, which the
        // proxy then turns into `PERMISSION_DENIED`.
        let data = if tr.data_size > 0 && tr.data_ptr != 0 {
            std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
        } else {
            &[]
        };
        let Some((layer, name)) = surface_control::create(data) else {
            return Reply::unknown_transaction(tr, "invalid API-37 createSurface arguments");
        };
        parcel.extend_from_slice(&1i32.to_ne_bytes()); // kNonNullParcelableFlag
        let size_at = parcel.len();
        parcel.extend_from_slice(&0i32.to_ne_bytes()); // size placeholder
        push_flat_handle(&mut parcel, &mut objects, layer.id);
        parcel.extend_from_slice(&layer.id.to_ne_bytes());
        parcel.extend_from_slice(&string16(&name)); // layerName
        parcel.extend_from_slice(&0u32.to_ne_bytes()); // transformHint
        let size = (parcel.len() - size_at) as u32;
        parcel[size_at..size_at + 4].copy_from_slice(&size.to_ne_bytes());
        if trace_enabled() {
            diag("[binder]   -> CreateSurfaceResult\n");
        }
    }

    if is_display_event_connection(tr.target_handle) {
        if let Err(error) = require_api37() {
            return Reply::unknown_transaction(tr, &error);
        }
        if !matches!(
            tr.code,
            IDEC_STEAL_RECEIVE_CHANNEL
                | IDEC_SET_VSYNC_RATE
                | IDEC_REQUEST_NEXT_VSYNC
                | IDEC_GET_LATEST_VSYNC_EVENT_DATA
        ) {
            return Reply::unknown_transaction(tr, "unimplemented IDisplayEventConnection method");
        }
    }
    if is_display_event_connection(tr.target_handle) && tr.code == IDEC_STEAL_RECEIVE_CHANNEL {
        // `[present=1][BitTube]` — the status word was already written above.
        // The presence int is `Parcel::readData(Parcelable*)`, which returns
        // UNEXPECTED_NULL unless it reads `kNonNullParcelableFlag` (1) before
        // the parcelable body: the AIDL runtime writes it in `writeParcelable`
        // and reads it back here, so it is part of the wire format even though
        // `BitTube` itself only serialises two descriptors.
        parcel.extend_from_slice(&1u32.to_ne_bytes());
        match vsync_channel(tr.target_handle) {
            Some((recv, send)) => {
                push_flat_fd(&mut parcel, &mut objects, recv);
                push_flat_fd(&mut parcel, &mut objects, send);
                if trace_enabled() {
                    diag(&format!("[binder]   -> BitTube fds {recv},{send}\n"));
                }
            }
            None => {
                // `BitTube::readFromParcel` needs both descriptors; a null one
                // makes it return BAD_TYPE, which is what the client reports
                // as a failed `nativeInit`.
                push_flat_fd(&mut parcel, &mut objects, -1);
                push_flat_fd(&mut parcel, &mut objects, -1);
            }
        }
    }
    if is_display_event_connection(tr.target_handle) && tr.code == IDEC_GET_LATEST_VSYNC_EVENT_DATA
    {
        // `VsyncEventData` wire layout, from `ParcelableVsyncEventData::
        // writeToParcel`/`readFromParcel` in the shipped libgui.so:
        // `[presence int][int64][uint32][uint32 count][count x {int64,int64,int64}]`.
        // The proxy reads it with `Parcel::readParcelable` (presence must be
        // kNonNullParcelableFlag = 1) after the AIDL status word written above.
        // Answer with one frame timeline whose deadline is the next configured pulse,
        // so `Choreographer` sees a sane vsync instead of garbage.
        let now = monotonic_ns();
        let deadline = now + frame_interval_ns();
        parcel.extend_from_slice(&1u32.to_ne_bytes()); // kNonNullParcelableFlag
        parcel.extend_from_slice(&0i64.to_ne_bytes()); // preferredFrameTimelineIndex
        parcel.extend_from_slice(&0u32.to_ne_bytes());
        parcel.extend_from_slice(&1u32.to_ne_bytes()); // one frame timeline
        parcel.extend_from_slice(&1i64.to_ne_bytes()); // vsyncId
        parcel.extend_from_slice(&deadline.to_ne_bytes()); // deadlineTimestamp
        parcel.extend_from_slice(&deadline.to_ne_bytes()); // expectedPresentationTime
        if trace_enabled() {
            diag(&format!(
                "[binder]   -> VsyncEventData deadline={deadline}\n"
            ));
        }
    }
    if is_display_event_connection(tr.target_handle) && tr.code == IDEC_REQUEST_NEXT_VSYNC {
        if let Err(error) = send_requested_vsync_to(tr.target_handle) {
            unsafe {
                diag(&format!(
                    "[binder] targeted display request failed: {error}\n"
                ))
            };
        }
    }
    if is_display_event_connection(tr.target_handle) {
        // Only the measured setVsyncRate/requestNextVsync operations are known.
        // Other methods must not receive a fabricated empty success reply.
        if tr.code != IDEC_STEAL_RECEIVE_CHANNEL && tr.code != IDEC_GET_LATEST_VSYNC_EVENT_DATA {
            parcel.extend_from_slice(&0u32.to_ne_bytes());
        }
        if matches!(tr.code, IDEC_REQUEST_NEXT_VSYNC | IDEC_SET_VSYNC_RATE) {
            if std::env::var_os("PENGUDROID_TRACE_VSYNC").is_some() {
                unsafe { diag(&format!("[binder]   <- display event code={}\n", tr.code)) };
            }
            if tr.code != IDEC_REQUEST_NEXT_VSYNC {
                if let Err(error) = send_vsync() {
                    return Reply::unknown_transaction(tr, &error);
                }
            }
            // requestNextVsync was already answered through its unique target
            // handle above; never repeat it as a broadcast here.
        }
    }
    if tr.target_handle == handle_for("window") && tr.code == IWM_OPEN_SESSION {
        // `IWindowManager.openSession` returns the `IWindowSession` the client
        // keeps for the life of the window.
        push_flat_handle(&mut parcel, &mut objects, handle_for("window_session"));
        if trace_enabled() {
            diag("[binder]   -> window_session handle\n");
        }
    }
    if tr.target_handle == handle_for("window_session") {
        if window_session_method(tr.code) == Some(WS_UPDATE_REQUESTED_VISIBLE_TYPES)
            && tr.data_ptr != 0
            && tr.data_size > 0
        {
            let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
            if let Some(visible) = parse_requested_ime_visibility(data) {
                note_ime_event(ImeEvent::Visibility(visible));
            }
        }
        // The first argument of `relayout` is the app's own `IWindow`, i.e. a
        // local binder, so its cookie identifies the window. Two windows exist
        // in a typical app (an activity and a dialog), and a reply that lands
        // for one but not the other is invisible without this.
        if trace_enabled()
            && window_session_method(tr.code) == Some(WS_ADD_TO_DISPLAY_AS_USER)
            && tr.data_size > 0
            && tr.data_ptr != 0
        {
            let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
            let win = find_local_binder(data)
                .map(|(_, cookie, _)| cookie)
                .unwrap_or(0);
            diag(&format!(
                "[binder]   addToDisplay win={win:#x} data={}\n",
                data.len()
            ));
        }
        // Pair each relayout with its reply by a tick number. Two relayouts that
        // overlap across threads then show up as a `begin` without a matching
        // `end` before the next `begin` — which is what a shared reply buffer
        // would break, and what the old non-atomic bump pointer allowed.
        static RELAYOUT_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let mut relayout_tick: Option<(u64, u64)> = None;
        if trace_enabled()
            && window_session_method(tr.code) == Some(WS_RELAYOUT_ASYNC)
            && tr.data_size > 0
            && tr.data_ptr != 0
        {
            // Dump the raw `relayoutAsync` parcel so its field layout can be read
            // off real bytes instead of being reconstructed by hand. Offset 0 is
            // the `TSYS` header, so the window's `seq` sits right after the
            // `IWindow` object; with this the *actual* requested width/height are
            // known and can be replayed to the window manager side.
            let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
            let win = find_local_binder(data)
                .map(|(_, cookie, _)| cookie)
                .unwrap_or(0);
            let mut dump = format!(
                "[binder]   relayoutAsync dump win={win:#x} data={} offsets={}\n",
                data.len(),
                tr.offsets_size
            );
            for (i, chunk) in data.chunks(32).enumerate() {
                let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
                dump.push_str(&format!("      {:04x}: {}\n", i * 32, hex.join(" ")));
            }
            diag(&dump);
        }
        if trace_enabled()
            && window_session_method(tr.code) == Some(WS_RELAYOUT)
            && tr.data_size > 0
            && tr.data_ptr != 0
        {
            let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
            let win = find_local_binder(data)
                .map(|(_, cookie, _)| cookie)
                .unwrap_or(0);
            // Everything after the `IWindow` object is the rest of the call:
            // `seq, requestedWidth, requestedHeight, viewVisibility, flags, …`.
            // The object is 24 bytes (type/flags/binder/cookie) plus a stability
            // word on Android 12+, so dump both candidate alignments rather than
            // guess which one this framework writes.
            let at = find_local_binder(data).map(|(_, _, at)| at).unwrap_or(0);
            let mut ints = Vec::new();
            for off in [at + 24, at + 28] {
                if off + 20 <= data.len() {
                    let v: Vec<i32> = (0..5)
                        .map(|i| {
                            i32::from_ne_bytes(
                                data[off + 4 * i..off + 4 * i + 4].try_into().unwrap(),
                            )
                        })
                        .collect();
                    ints.push(format!("@{off}:{v:?}"));
                }
            }
            let tick = RELAYOUT_TICK.fetch_add(1, Ordering::Relaxed);
            relayout_tick = Some((tick, win));
            diag(&format!(
                "[binder]   relayout#{tick} begin win={win:#x} tid={:?} data={} {}\n",
                std::thread::current().id(),
                data.len(),
                ints.join(" ")
            ));
        }
        let data = if tr.data_size > 0 && tr.data_ptr != 0 {
            std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
        } else {
            &[]
        };
        let reply_start = parcel.len();
        window_session_reply(tr.code, data, &mut parcel, &mut objects);
        if let Some((tick, win)) = relayout_tick {
            diag(&format!(
                "[binder]   relayout#{tick} end win={win:#x} tid={:?} reply={} byte(s)\n",
                std::thread::current().id(),
                parcel.len() - reply_start
            ));
        }
        if window_session_method(tr.code) == Some(WS_RELAYOUT_ASYNC) {
            // `relayoutAsync` has no reply: the client expects the window manager
            // to call `IWindow.resized`, and it uses that call as the "layout is
            // settled" signal.
            //
            // Measured: replaying `IWindow.resized` through the emulated binder
            // does *not* work here — the app's `IWindow.Stub.onTransact` answers
            // `UNKNOWN_TRANSACTION` for every code (even
            // `INTERFACE_TRANSACTION`), so the replay reaches a binder node that
            // does not run the stub. The host therefore plays the window manager
            // directly (`PENGUDROID_PUMP_RESIZED` calls
            // `ViewRootImpl.dispatchResized` through JNI); this path stays behind
            // an opt-in flag for whoever wants to keep digging.
            let interface_probe = std::env::var_os("PENGUDROID_INTERFACE_PROBE").is_some();
            let binder_resized = std::env::var_os("PENGUDROID_BINDER_RESIZED").is_some();
            if !interface_probe && !binder_resized {
                if trace_enabled() {
                    diag("[binder]   relayoutAsync: host-side resized pump is authoritative\n");
                }
            } else if tr.data_size > 0 && tr.data_ptr != 0 {
                let data =
                    std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
                match find_local_binder(data) {
                    Some((weak, cookie, at)) => {
                        let payload = RESIZED_PAYLOAD
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        if payload.is_empty() && !interface_probe {
                            diag(
                                "[binder]   relayoutAsync: no IWindow.resized payload installed\n",
                            );
                        } else {
                            let mut body = string16(IWINDOW_DESCRIPTOR);
                            if !interface_probe {
                                body.extend_from_slice(&payload);
                            }
                            // `PENGUDROID_RESIZED_CODE` and
                            // `PENGUDROID_INTERFACE_PROBE` exist to prove the
                            // delivery path itself. `INTERFACE_TRANSACTION`
                            // (1598968902) is answered by every `Binder` with its
                            // descriptor, so a *synchronous* delivery of it either
                            // returns "android.view.IWindow" (the node is the
                            // app's window stub and delivery works) or an
                            // exception (it is not).
                            let override_code = std::env::var("PENGUDROID_RESIZED_CODE")
                                .ok()
                                .and_then(|v| v.trim().parse::<u32>().ok());
                            let (code, flags) = if interface_probe {
                                (override_code.unwrap_or(IBINDER_INTERFACE_TRANSACTION), 0)
                            } else {
                                (override_code.unwrap_or(IWINDOW_RESIZED), TF_ONE_WAY)
                            };
                            APP_TX_QUEUE
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push_back(PendingAppTransaction {
                                    weak,
                                    cookie,
                                    code,
                                    flags,
                                    parcel: body,
                                });
                            if trace_enabled() {
                                diag(&format!(
                                    "[binder]   relayoutAsync win={cookie:#x} (object at {at}): queued code {code} flags={flags:#x}\n"
                                ));
                            }
                        }
                    }
                    None => {
                        if trace_enabled() {
                            diag("[binder]   relayoutAsync: no IWindow object in the request\n");
                        }
                    }
                }
            }
        }
    }
    if tr.target_handle == handle_for("locale")
        && (tr.code == ILM_GET_APPLICATION_LOCALES || tr.code == ILM_GET_SYSTEM_LOCALES)
    {
        // `[presence=1][LocaleList]`, and a `LocaleList` is a string array of
        // language tags — empty means "no per-app override".
        parcel.extend_from_slice(&1u32.to_ne_bytes());
        parcel.extend_from_slice(&0u32.to_ne_bytes());
        if trace_enabled() {
            diag("[binder]   -> empty LocaleList\n");
        }
    }
    if tr.target_handle == handle_for("thermalservice") {
        let Some(codes) = *THERMAL_TRANSACTION_CODES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        else {
            return Reply::unknown_transaction(
                tr,
                "API-37 IThermalService Stub transactions not installed",
            );
        };
        let Some(operation) = codes.iter().position(|&code| code == tr.code) else {
            return Reply::unknown_transaction(tr, "unimplemented IThermalService method");
        };
        // Semantic table positions, not wire codes. The hosted model has no
        // thermal zones or status changes; registrations remain inert. Return
        // types are pinned by frameworks/base 94b4c16 IThermalService.aidl.
        match operation {
            0 | 1 | 2 | 5 | 6 => {
                parcel.extend_from_slice(&1u32.to_ne_bytes()); // register/unregister: true
            }
            3 | 4 | 8 | 9 => {
                parcel.extend_from_slice(&0u32.to_ne_bytes()); // empty typed array
            }
            7 => parcel.extend_from_slice(&0u32.to_ne_bytes()), // THERMAL_STATUS_NONE
            10 => parcel.extend_from_slice(&0.0f32.to_ne_bytes()),
            _ => unreachable!(),
        }
        if trace_enabled() {
            diag(&format!(
                "[binder]   -> thermal code {} operation={operation}\n",
                tr.code
            ));
        }
    }
    if tr.target_handle == handle_for("package") {
        let entries = SERVICE_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        if entries.0 != 0 && tr.code == entries.0 && tr.data_size > 0 && tr.data_ptr != 0 {
            let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
            if let Some((_, entry)) = entries
                .1
                .iter()
                .find(|(name, _)| parcel_contains_string16(data, name))
            {
                parcel.extend_from_slice(&1u32.to_ne_bytes());
                parcel.extend_from_slice(&entry.bytes);
            }
        }
    }
    let mut provider_answered = false;
    {
        let empty_lists = EMPTY_LIST_SERVICES
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(codes) = empty_lists.get(&tr.target_handle) {
            if !codes.contains(&tr.code) {
                return Reply::unknown_transaction(tr, "unimplemented empty-list service method");
            }
            // AIDL Parcelable return: `[presence=1]` then
            // `ParceledListSlice.writeToParcel` = `writeTypedList` =
            // `[count=0]`. The status word is already in the reply.
            parcel.extend_from_slice(&1u32.to_ne_bytes());
            parcel.extend_from_slice(&0u32.to_ne_bytes());
            if trace_enabled() {
                diag(&format!(
                    "[binder]   -> empty ParceledListSlice for {} code {}\n",
                    name_for_handle(tr.target_handle).unwrap_or_default(),
                    tr.code
                ));
            }
        }
    }
    {
        let fd_services = FD_SERVICES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(codes) = fd_services.get(&tr.target_handle) {
            if !codes.contains(&tr.code) {
                return Reply::unknown_transaction(tr, "unimplemented fd service method");
            }
            drop(fd_services);
            // AIDL Parcelable return: `[presence=1]` then
            // `ParcelFileDescriptor.writeToParcel` = `[hasComm=0]` +
            // `Parcel::writeFileDescriptor` flat object. The status word is
            // already in the reply.
            let fd = match crate::create_ashmem("pengudroid-gfxstats", GFXSTATS_ASHMEM_SIZE) {
                Ok(fd) => fd,
                Err(_) => return Reply::unknown_transaction(tr, "ashmem alloc failed"),
            };
            FD_REPLY_FDS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(fd);
            parcel.extend_from_slice(&1u32.to_ne_bytes()); // presence
            parcel.extend_from_slice(&0u32.to_ne_bytes()); // hasComm
            push_flat_fd(&mut parcel, &mut objects, fd);
            if trace_enabled() {
                diag(&format!(
                    "[binder]   -> ParcelFileDescriptor fd={fd} for {} code {}\n",
                    name_for_handle(tr.target_handle).unwrap_or_default(),
                    tr.code
                ));
            }
        }
    }
    if tr.target_handle == handle_for("package")
        && (tr.code == IPM_GET_PROVIDER_INFO || tr.code == IPM_RESOLVE_CONTENT_PROVIDER)
    {
        // The request is `[interface token][ComponentName or authority][flags][userId]`,
        // so the key is not the last thing in the parcel. Match the parcel
        // against the keys we installed instead of trying to parse it. Keys are
        // plain class names for `getProviderInfo` (code 15) and `auth:`-prefixed
        // authorities for `resolveContentProvider` (code 41); the host installs
        // both, and the prefix keeps a class name that happens to be a
        // substring of an authority from matching the wrong transaction.
        let want_authority = tr.code == IPM_RESOLVE_CONTENT_PROVIDER;
        let data = if tr.data_size > 0 && tr.data_ptr != 0 {
            Some(std::slice::from_raw_parts(
                tr.data_ptr as *const u8,
                tr.data_size as usize,
            ))
        } else {
            None
        };
        let entry = data.and_then(|data| {
            let entries = PROVIDER_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
            entries
                .iter()
                .find(|(name, _)| {
                    if let Some(auth) = name.strip_prefix("auth:") {
                        want_authority && parcel_contains_either(data, auth)
                    } else {
                        !want_authority && parcel_contains_either(data, name)
                    }
                })
                .map(|(_, bytes)| bytes.clone())
        });
        if let Some(bytes) = entry {
            provider_answered = true;
            // `readTypedObject` on the caller side: presence word, then the
            // marshalled `ProviderInfo` body.
            parcel.extend_from_slice(&1u32.to_ne_bytes());
            parcel.extend_from_slice(&bytes);
            if trace_enabled() {
                diag(&format!(
                    "[binder]   -> ProviderInfo code={} ({} bytes)\n",
                    tr.code,
                    bytes.len()
                ));
            }
        }
    }
    if tr.target_handle == handle_for("activity") && tr.data_ptr != 0 {
        let sticky = STICKY_BROADCASTS.lock().unwrap_or_else(|e| e.into_inner());
        if sticky.codes.contains(&tr.code) {
            let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
            if let Some(body) = sticky.matching(tr.code, data) {
                parcel.extend_from_slice(body);
            }
        }
    }
    if let Some(mut body) = installed_reply(tr.target_handle, tr.code) {
        if tr.target_handle == handle_for("package") && tr.code == package_query::GET_INSTALL_SOURCE_INFO {
            let data = if tr.data_ptr == 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
            };
            match package_query::install_source_visible(data) {
                Some(true) => {}
                Some(false) => body = 0u32.to_le_bytes().to_vec(), // null typed object
                None => return Reply::unknown_transaction(tr, "invalid install source arguments"),
            }
        }
        parcel.extend_from_slice(&body);
        if trace_enabled() {
            diag(&format!(
                "[binder]   -> installed reply for {} code {} ({} bytes)\n",
                name_for_handle(tr.target_handle).unwrap_or_default(),
                tr.code,
                body.len()
            ));
        }
    }
    {
        let volumes = STORAGE_VOLUMES.lock().unwrap_or_else(|e| e.into_inner());
        if tr.code == volumes.0 && tr.target_handle == handle_for("mount") {
            parcel.extend_from_slice(&volumes.1);
            if trace_enabled() {
                diag(&format!(
                    "[binder]   -> StorageVolume[] ({} bytes)\n",
                    volumes.1.len()
                ));
            }
        }
    }
    let resolve_code = *RESOLVE_CONTENT_PROVIDER_CODE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // The `auth:` entries above answer first; this authority map (installed
    // with the code read from the API-37 Stub) covers the remaining case.
    if !provider_answered
        && tr.target_handle == handle_for("package")
        && tr.code == resolve_code
        && tr.data_size > 0
        && tr.data_ptr != 0
    {
        let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
        let entry = provider_for_authority(data).and_then(|name| {
            PROVIDER_ENTRIES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&name)
                .cloned()
        });
        // No entry: an empty reply reads as null, i.e. "no such provider",
        // which is the truthful answer for an authority this app does not own.
        if let Some(bytes) = entry {
            parcel.extend_from_slice(&1u32.to_ne_bytes());
            parcel.extend_from_slice(&bytes);
            if trace_enabled() {
                diag(&format!(
                    "[binder]   -> resolveContentProvider ProviderInfo ({} bytes)\n",
                    bytes.len()
                ));
            }
        }
    }
    if tr.target_handle == handle_for("package") && tr.code == IPM_GET_ACTIVITY_INFO {
        let cached = ACTIVITY_INFO.lock().unwrap_or_else(|e| e.into_inner());
        if !cached.is_empty() {
            parcel.extend_from_slice(&1u32.to_ne_bytes());
            parcel.extend_from_slice(&cached);
            if trace_enabled() {
                diag(&format!(
                    "[binder]   -> ActivityInfo ({} bytes)\n",
                    cached.len()
                ));
            }
        }
    }
    if tr.target_handle == handle_for("package")
        && (tr.code == package_query::GET_NAME_FOR_UID
            || tr.code == *IPM_GET_PACKAGES_FOR_UID.lock().unwrap_or_else(|e| e.into_inner()))
    {
        let uid = if tr.data_ptr != 0 && tr.data_size > 0 {
            let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
            after_interface_token(data, "android.content.pm.IPackageManager")
                .filter(|args| args.len() == 4)
                .and_then(|args| u32_at(args, 0))
        } else {
            None
        };
        let android_uid = HOSTED_ANDROID_UID.load(Ordering::Acquire);
        let hosted = HOSTED_PACKAGE.lock().unwrap_or_else(|e| e.into_inner());
        // Java Process.myUid() reports the virtual app UID; local Binder calls
        // such as MediaSession validation still report the kernel effective UID.
        let package = hosted.as_deref().filter(|_| {
            let kernel_uid = if cfg!(target_os = "android") { libc::getuid() } else { libc::geteuid() };
            uid == Some(kernel_uid) || (android_uid != u32::MAX && uid == Some(android_uid))
        });
        // The reply already has its AIDL status word. A second zero before
        // the array length makes createStringArray() return an empty array.
        if let Some(package) = package {
            if tr.code != package_query::GET_NAME_FOR_UID {
                parcel.extend_from_slice(&1i32.to_ne_bytes());
            }
            parcel.extend_from_slice(&string16(package));
        } else {
            parcel.extend_from_slice(&(-1i32).to_ne_bytes());
        }
    }
    {
        let view = WEBVIEW_REPLIES.lock().unwrap_or_else(|e| e.into_inner());
        if !view.response.is_empty() {
            if tr.target_handle == handle_for("package") && tr.code == view.codes[0] {
                let data = if tr.data_ptr != 0 {
                    std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize)
                } else {
                    &[]
                };
                parcel.extend_from_slice(
                    &(parcel_contains_string16(data, "android.software.webview") as u32)
                        .to_ne_bytes(),
                );
            }
            if tr.target_handle == handle_for("webviewupdate") {
                if tr.code == view.codes[1] {
                    parcel.extend_from_slice(&1u32.to_ne_bytes());
                    parcel.extend_from_slice(&view.response);
                } else if tr.code == view.codes[2] {
                    parcel.extend_from_slice(&string16("com.android.webview"));
                } else if tr.code == view.codes[3] {
                    parcel.extend_from_slice(&1u32.to_ne_bytes());
                    parcel.extend_from_slice(&view.package);
                }
            }
        }
    }
    let _ = pid;
    // Pad to 8 bytes: binder's parcel buffers are 8-byte aligned and some
    // readers are stricter about the size than about trailing zero bytes.
    while parcel.len() % 8 != 0 {
        parcel.push(0);
    }
    Reply {
        parcel,
        objects,
        flags: 0,
    }
}

/// Find a `flat_binder_object` describing a binder that lives in this process.
///
/// The parcel layout libbinder writes is `[u32 type][u32 flags][u64 binder or
/// handle][u64 cookie]`, followed by the stability word for handle objects.
/// Returns the object's address and its offset in the parcel.
fn find_local_binders(data: &[u8]) -> Vec<(u64, u64, usize)> {
    let mut found = Vec::new();
    let mut at = 0usize;
    while at + 32 <= data.len() {
        let ty = u32::from_ne_bytes(data[at..at + 4].try_into().unwrap());
        if ty == BINDER_TYPE_BINDER {
            let weak = u64::from_ne_bytes(data[at + 8..at + 16].try_into().unwrap());
            let cookie = u64::from_ne_bytes(data[at + 16..at + 24].try_into().unwrap());
            if weak != 0 && cookie != 0 {
                found.push((weak, cookie, at));
            }
        }
        at += 4;
    }
    found
}

fn find_local_binder(data: &[u8]) -> Option<(u64, u64, usize)> {
    find_local_binders(data).into_iter().next()
}

/// Encode the complete native `Parcel.writeInterfaceToken` prefix used for an
/// incoming AIDL transaction: strict-mode policy, work-source uid, TSYS magic,
/// then the String16 interface descriptor.
fn aidl_interface_token(descriptor: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + descriptor.len() * 2 + 8);
    out.extend_from_slice(&0u32.to_ne_bytes());
    out.extend_from_slice(&(-1i32).to_ne_bytes());
    out.extend_from_slice(b"TSYS");
    out.extend_from_slice(&string16(descriptor));
    out
}

/// Build an incoming `BR_TRANSACTION` command addressed to the app's binder node.
///
/// `code` is the AIDL transaction the caller wants to invoke and `parcel` its
/// body. Returns the command bytes and the object-offset table.
///
/// `flags` carries `TF_ONE_WAY` for oneway AIDL methods. A synchronous delivery
/// makes the client call `sendReply`, which waits for `BR_TRANSACTION_COMPLETE`;
/// the broker emits that when it parses the resulting `BC_REPLY`.
unsafe fn incoming_transaction(
    target_weak: u64,
    cookie: u64,
    code: u32,
    flags: u32,
    parcel: &[u8],
) -> Option<Vec<u8>> {
    let reply = Reply {
        parcel: parcel.to_vec(),
        objects: Vec::new(),
        flags: 0,
    };
    let (addr, offsets_addr) = place_reply(&reply)?;
    let tr = TransactionData {
        target_handle: target_weak as u32,
        _pad0: (target_weak >> 32) as u32,
        cookie,
        code,
        flags,
        sender_pid: libc::getpid(),
        sender_euid: 0,
        data_size: parcel.len() as u64,
        offsets_size: 0,
        data_ptr: addr,
        offsets_ptr: offsets_addr,
    };
    let mut out = Vec::new();
    push_u32(&mut out, BR_TRANSACTION);
    push_transaction(&mut out, &tr);
    Some(out)
}

/// Read `(data_ptr, data_size)` from the command at `off`, for `BC_REPLY`.
unsafe fn tr_reply_data(buf: u64, off: u64) -> Option<(u64, u64)> {
    let tr = transaction_at(buf, off);
    Some((tr.data_ptr, tr.data_size))
}

/// Encode a `String16` the way `Parcel::writeString16` does: a `u32` char
/// count, the UTF-16LE code units, a terminating NUL, padded to 4 bytes.
pub(crate) fn string16(s: &str) -> Vec<u8> {
    let units: Vec<u16> = s.encode_utf16().collect();
    let mut out = Vec::with_capacity(4 + units.len() * 2 + 4);
    out.extend_from_slice(&(units.len() as u32).to_ne_bytes());
    for u in units {
        out.extend_from_slice(&u.to_ne_bytes());
    }
    out.extend_from_slice(&0u16.to_ne_bytes());
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

/// AIDL interface descriptor of `IApplicationThread`.
const IAPPLICATIONTHREAD: &str = "android.app.IApplicationThread";

/// Body of a probe transaction: just the interface token.
fn probe_parcel() -> Vec<u8> {
    string16(IAPPLICATIONTHREAD)
}

/// Place a reply parcel in the guest's transfer area.
///
/// Returns the address of the parcel and of the object-offset table.
unsafe fn place_reply(reply: &Reply) -> Option<(u64, u64)> {
    let parcel_len = reply.parcel.len();
    let offsets_len = reply.objects.len().checked_mul(8)?;
    let parcel_span = parcel_len.checked_next_multiple_of(8)?;
    let mut area = TRANSFER.lock().unwrap_or_else(|e| e.into_inner());
    let addr = area.reserve(parcel_span.checked_add(offsets_len)?)?;
    let p = addr as *mut u8;
    std::ptr::copy_nonoverlapping(reply.parcel.as_ptr(), p, parcel_len);
    let offsets_addr = if offsets_len > 0 {
        let o = p.add(parcel_span);
        for (i, v) in reply.objects.iter().enumerate() {
            std::ptr::copy_nonoverlapping(v.to_ne_bytes().as_ptr(), o.add(i * 8), 8);
        }
        o as u64
    } else {
        0
    };
    drop(area);
    if trace_enabled() {
        let mut verify = String::from("[binder]   verify:");
        for i in 0..parcel_len.min(32) {
            verify.push_str(&format!(" {:02x}", *p.add(i)));
        }
        verify.push('\n');
        diag(&verify);
    }
    Some((addr as u64, offsets_addr))
}

/// Read a `TransactionData` from a binder command stream.
///
/// Binder writes a 4-byte command code followed by the struct, so the struct is
/// only 4-byte aligned even though it contains `u64` fields. A plain pointer
/// dereference is undefined behaviour and Rust's `debug_assertions` abort on it
/// ("misaligned pointer dereference"), which killed the guest the first time a
/// real transaction arrived.
///
/// # Safety
/// `buf + off` must point to at least `size_of::<TransactionData>()` readable
/// bytes within the write buffer.
unsafe fn transaction_at(buf: u64, off: u64) -> TransactionData {
    std::ptr::read_unaligned((buf + off) as *const TransactionData)
}

/// Emulate `BINDER_WRITE_READ`.
///
/// Consumes the queued commands and, for every synchronous transaction,
/// produces `BR_TRANSACTION_COMPLETE` followed by a `BR_REPLY` whose parcel
/// lives in the guest's transfer area.
unsafe fn handle_write_read(wr: *mut WriteRead) -> c_int {
    let wr = &mut *wr;
    if trace_enabled() {
        trace_write_read(wr as *const WriteRead);
    }

    let pid = libc::getpid();
    // `None` marks a one-way transaction. libbinder still waits for
    // `BR_TRANSACTION_COMPLETE` for those (`waitForResponse(nullptr, nullptr)`)
    // but never for a `BR_REPLY`; emitting nothing leaves the caller spinning in
    // `talkWithDriver` forever.
    let mut pending: Vec<Option<Reply>> = Vec::new();
    let mut back_callbacks = Vec::new();
    // Set when the app replied to a transaction we delivered; `sendReply` waits
    // for a completion even though nobody reads the reply's contents.
    let mut answered_transaction = false;
    let mut off = 0u64;
    while off + 4 <= wr.write_size {
        let cmd = std::ptr::read_unaligned((wr.write_buffer + off) as *const u32);
        off += 4;
        let Some(size) = command_payload(cmd) else {
            break;
        };
        if off + size > wr.write_size {
            break;
        }
        if cmd == BC_FREE_BUFFER {
            let addr = std::ptr::read_unaligned((wr.write_buffer + off) as *const u64);
            if let Ok(addr) = usize::try_from(addr) {
                TRANSFER.lock().unwrap_or_else(|e| e.into_inner()).live.remove(&addr);
            }
        }
        if cmd == BC_TRANSACTION || cmd == BC_TRANSACTION_SG {
            // The command stream is only 4-byte aligned (a `u32` command code
            // followed by the struct), so this must not be read through a
            // `*const TransactionData` — Rust's alignment check aborts. Copy
            // the bytes out and reinterpret them with `read_unaligned`.
            let tr = transaction_at(wr.write_buffer, off);
            if tr.flags & TF_ONE_WAY == 0 {
                pending.push(Some(make_reply(&tr, pid)));
            } else {
                // A oneway call still has to run: `requestNextVsync` is oneway
                // and its whole point is the side effect (delivering a pulse).
                // The caller never reads a reply, so the parcel is discarded.
                if let Some(callback) = activity_back_callback(&tr) {
                    back_callbacks.push(callback);
                } else {
                    let _ = make_reply(&tr, pid);
                }
                pending.push(None);
            }
        }
        if cmd == BC_REPLY || cmd == BC_REPLY_SG {
            // The app answering a transaction we sent it. `sendReply` waits for
            // `BR_TRANSACTION_COMPLETE` before it returns, so the reply must be
            // acknowledged even though the broker has nothing to do with its
            // contents.
            answered_transaction = true;
            if trace_enabled() {
                // Dump the parcel so a Java exception (if any) is readable.
                let (ptr, size) = tr_reply_data(wr.write_buffer, off).unwrap_or((0, 0));
                if ptr != 0 && size > 0 {
                    let n = (size as usize).min(120);
                    let bytes = std::slice::from_raw_parts(ptr as *const u8, n);
                    let mut hex = format!("[binder]   app reply ({size} bytes):");
                    for b in bytes {
                        hex.push_str(&format!(" {b:02x}"));
                    }
                    hex.push('\n');
                    diag(&hex);
                    let text: String = bytes
                        .iter()
                        .map(|b| {
                            if b.is_ascii_graphic() || *b == b' ' {
                                *b as char
                            } else {
                                '.'
                            }
                        })
                        .collect();
                    diag(&format!("[binder]   app reply text: {text}\n"));
                }
            }
        }
        off += size;
    }
    // The driver consumes the whole write buffer even for commands we do not
    // interpret; leaving it unconsumed makes libbinder report -EINVAL.
    wr.write_consumed = wr.write_size;

    let mut out: Vec<u8> = Vec::new();
    if answered_transaction {
        push_u32(&mut out, BR_TRANSACTION_COMPLETE);
    }

    // Reserve room before lending any buffers. An undelivered transaction
    // can't ever send BC_FREE_BUFFER, including on an undersized read.
    let transaction_size = 4 + std::mem::size_of::<TransactionData>() as u64;
    let replies_size = pending.len() as u64 * 4
        + pending.iter().flatten().count() as u64 * transaction_size;
    let back_size = back_callbacks.len() as u64 * transaction_size;
    if out.len() as u64 + replies_size + back_size > wr.read_size {
        #[cfg(target_os = "android")]
        let errno = libc::__errno();
        #[cfg(not(target_os = "android"))]
        let errno = libc::__errno_location();
        *errno = libc::ENOSPC;
        return -1;
    }
    let callback_limit = wr.read_size - replies_size;

    // Activity.RequestFinishCallback is owned by this outbound Parcel.
    // Dispatch before completion, not via a global queue after the reference
    // may have been released. requestFinish only posts to the UI Handler.
    for tx in back_callbacks {
        let Some(bytes) = incoming_transaction(tx.weak, tx.cookie, tx.code, tx.flags, &tx.parcel) else {
            diag("[binder] no transfer space for Back callback\n");
            continue;
        };
        out.extend_from_slice(&bytes);
    }

    // Deliver a queued transaction to the app's own binder node *before* the
    // reply that this call is waiting for.
    //
    // That is what a real driver does when `system_server` calls back inside a
    // transaction, and it is what makes this work without a binder thread pool:
    // `IPCThreadState::waitForResponse` handles `BR_TRANSACTION` in its `default:`
    // arm (dispatching it) and only then reads the `BR_REPLY` it was after. Put
    // the transaction *after* the reply and it is silently dropped.
    if APP_THREAD_PROBE.load(Ordering::Relaxed) {
        let weak = APP_THREAD_WEAK.load(Ordering::Relaxed);
        let cookie = APP_THREAD_COOKIE.load(Ordering::Relaxed);
        if weak != 0 && out.len() as u64 + transaction_size <= callback_limit {
            // One code per read call; stop when the list is exhausted.
            if let Some(code) = next_probe_code() {
                if let Some(bytes) =
                    unsafe { incoming_transaction(weak, cookie, code, 0, &probe_parcel()) }
                {
                    diag(&format!(
                        "[binder] delivering code={code:#x} to app node weak={weak:#x} cookie={cookie:#x} (read_size={}, cmd_len={}, before {} reply/replies)\n",
                        wr.read_size,
                        bytes.len(),
                        pending.len()
                    ));
                    out.extend_from_slice(&bytes);
                }
            } else {
                APP_THREAD_PROBE.store(false, Ordering::Relaxed);
            }
        }
    }

    // Deliver queued callbacks to the app's own binder nodes. A synchronous
    // request can receive an incoming oneway callback before its BR_REPLY:
    // IPCThreadState.waitForResponse dispatches that callback and then resumes
    // parsing the reply it was waiting for. This is required for the initial
    // sticky CONNECTIVITY_CHANGE during registerReceiver.
    //
    // Keep one-way producers on a *pure read* only. Attaching IWindow.resized
    // to the same oneway relayoutAsync deadlocks: its completion can never be
    // parsed while resized runs on the caller (measured in
    // IWindowSession$Stub$Proxy.relayoutAsync).
    let synchronous_reply = pending.len() == 1 && pending.first().is_some_and(Option::is_some);
    if (wr.write_size == 0 || synchronous_reply) && wr.read_size > 0 {
        loop {
            if out.len() as u64 + transaction_size > callback_limit {
                break;
            }
            let Some(tx) = APP_TX_QUEUE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
            else {
                break;
            };
            let Some(bytes) = (unsafe {
                incoming_transaction(tx.weak, tx.cookie, tx.code, tx.flags, &tx.parcel)
            }) else {
                if trace_enabled() {
                    diag("[binder]   queued callback could not be placed\n");
                }
                break;
            };
            if trace_enabled() {
                diag(&format!(
                    "[binder]   delivering code={} to app node cookie={:#x} ({} byte parcel)\n",
                    tx.code,
                    tx.cookie,
                    tx.parcel.len()
                ));
            }
            out.extend_from_slice(&bytes);
        }
    }

    for entry in &pending {
        push_u32(&mut out, BR_TRANSACTION_COMPLETE);
        let Some(reply) = entry else { continue };
        let Some((data_ptr, offsets_ptr)) = place_reply(reply) else {
            push_u32(&mut out, BR_FAILED_REPLY);
            continue;
        };
        push_u32(&mut out, BR_REPLY);
        let tr = TransactionData {
            data_ptr,
            offsets_ptr,
            flags: reply.flags,
            sender_pid: pid,
            data_size: reply.parcel.len() as u64,
            offsets_size: (reply.objects.len() * 8) as u64,
            ..TransactionData::default()
        };
        push_transaction(&mut out, &tr);
        if trace_enabled() {
            let mut hex = String::from("[binder]   reply parcel:");
            for b in &reply.parcel {
                hex.push_str(&format!(" {b:02x}"));
            }
            hex.push_str(&format!(
                " objects={:?} buf={:#x} offs={:#x}\n",
                reply.objects, tr.data_ptr, tr.offsets_ptr
            ));
            diag(&hex);
        }
    }

    if !out.is_empty() {
        debug_assert!(out.len() as u64 <= wr.read_size);
        std::ptr::copy_nonoverlapping(out.as_ptr(), wr.read_buffer as *mut u8, out.len());
        wr.read_consumed = out.len() as u64;
        if trace_enabled() {
            diag(&format!("[binder]   -> {} bytes, rc=0\n", out.len()));
        }
        return 0;
    }

    wr.read_consumed = 0;
    if wr.write_size == 0 && wr.read_size > 0 {
        // A looper thread waiting for incoming transactions. Nothing can arrive
        // yet, so sleep briefly instead of returning immediately: a busy loop
        // here would spin a core.
        let ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 20_000_000,
        };
        libc::nanosleep(&ts, std::ptr::null_mut());
    }
    0
}

/// Record the transfer area mapped by `libbinder` for the emulated device.
pub fn record_mapping(fd: RawFd, addr: usize, len: usize) {
    if is_device(fd) && addr != usize::MAX {
        *TRANSFER.lock().unwrap_or_else(|e| e.into_inner()) = TransferArea::new(addr, len);
        if trace_enabled() {
            let mut line = format!("[binder] mapped {:#x} len {:#x}\n", addr, len);
            line.retain(|c| c != '\0');
            unsafe { diag(&line) };
        }
    }
}

/// Dump the commands a `BINDER_WRITE_READ` carries.
unsafe fn trace_write_read(wr: *const WriteRead) {
    let wr = &*wr;
    let mut line = format!(
        "[binder] WRITE_READ write={} read={}\n",
        wr.write_size, wr.read_size
    );
    diag(&line);
    // Raw dump: the command stream is the ground truth for the ABI layout.
    let n = (wr.write_size as usize).min(128);
    if n > 0 && wr.write_buffer != 0 {
        let bytes = std::slice::from_raw_parts(wr.write_buffer as *const u8, n);
        let mut hex = String::from("[binder]   raw:");
        for b in bytes {
            hex.push_str(&format!(" {b:02x}"));
        }
        hex.push('\n');
        diag(&hex);
    }
    let mut off = 0u64;
    while off + 4 <= wr.write_size {
        let cmd_ptr = (wr.write_buffer + off) as *const u32;
        let cmd = *cmd_ptr;
        off += 4;
        if cmd == BC_TRANSACTION || cmd == BC_REPLY {
            if off + std::mem::size_of::<TransactionData>() as u64 > wr.write_size {
                break;
            }
            let tr = transaction_at(wr.write_buffer, off);
            line = format!(
                "[binder]   cmd={:#x} target={} code={} flags={:#x} data={} offsets={}\n",
                cmd, tr.target_handle, tr.code, tr.flags, tr.data_size, tr.offsets_size
            );
            diag(&line);
            if tr.data_size > 0 && tr.data_ptr != 0 {
                let show = (tr.data_size as usize).min(400);
                let bytes = std::slice::from_raw_parts(tr.data_ptr as *const u8, show);
                let mut hex = String::from("[binder]   parcel:");
                for b in bytes {
                    hex.push_str(&format!(" {b:02x}"));
                }
                hex.push('\n');
                diag(&hex);
                if tr.offsets_size > 0 && tr.offsets_ptr != 0 {
                    let n = (tr.offsets_size as usize / 8).min(8);
                    let offs = std::slice::from_raw_parts(tr.offsets_ptr as *const u64, n);
                    let mut s = String::from("[binder]   offsets:");
                    for o in offs {
                        s.push_str(&format!(" {o}"));
                    }
                    s.push('\n');
                    diag(&s);
                }
            }
            off += std::mem::size_of::<TransactionData>() as u64;
        } else {
            line = format!("[binder]   cmd={cmd:#x} (stop)\n");
            diag(&line);
            break;
        }
    }
}

/// `int __pengudroid_binder_open(const char *path)`
///
/// Called from the C `open`/`openat` shims before ordinary path handling.
/// Returns a fd for a binder device, or `-1` when the path is something else.
///
/// # Safety
/// `path` must be a valid NUL-terminated string or `NULL`.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_open(path: *const libc::c_char) -> c_int {
    if path.is_null() {
        return -1;
    }
    let bytes = CStr::from_ptr(path).to_bytes();
    if bytes.starts_with(b"/dev/dma_heap/") {
        // Only the native EGL presenter may request a real host dma-buf.
        // Guest codec queues retain the emulated, CPU-readable allocator.
        if bytes == b"/dev/dma_heap/system" && host_gl_call_active() {
            return -1;
        }
        return open_dma_heap().unwrap_or(-1);
    }
    if is_binder_device(bytes) && host_gl_call_active() {
        // Hybris loads the phone's real Android EGL/HIDL stack. Its
        // configstore and allocator services live behind the kernel hwbinder;
        // only the guest ART framework should use our emulated device.
        return -1;
    }
    match open_device(bytes) {
        Some(fd) => fd,
        None => -1,
    }
}

fn host_gl_call_active() -> bool {
    type Active = unsafe extern "C" fn() -> c_int;
    static ACTIVE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let address = *ACTIVE.get_or_init(|| {
        let name = b"__pengudroid_host_gl_active\0";
        // SAFETY: static NUL-terminated symbol name. A missing gleshim simply
        // means every call belongs to the ordinary guest binder path.
        (unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr().cast()) }) as usize
    });
    if address == 0 {
        return false;
    }
    // SAFETY: gleshim exports this exact nullary function signature.
    let active: Active = unsafe { std::mem::transmute(address) };
    (unsafe { active() }) > 0
}

// --- dma-buf heaps ---------------------------------------------------------
//
// `libdmabufheap` opens `/dev/dma_heap/system` and allocates with
// `DMA_HEAP_IOCTL_ALLOC`. There is no such device on a desktop kernel, and
// without it `CCodecBufferChannel::start` fails with "cannot allocate memory at
// all". A memfd is a perfectly good dma-buf for our purposes: it is mappable,
// shareable and the GL shim already treats dma-bufs as memfds.

/// `_IOWR('H', 0, struct dma_heap_allocation_data)`.
const DMA_HEAP_IOCTL_ALLOC: c_ulong = 0xC018_4800;

/// Fds we handed out for `/dev/dma_heap/*`.
static DMA_HEAP_FDS: Mutex<Vec<c_int>> = Mutex::new(Vec::new());

unsafe fn memfd(name: &[u8]) -> c_int {
    libc::memfd_create(name.as_ptr() as *const libc::c_char, libc::MFD_CLOEXEC)
}

unsafe fn open_dma_heap() -> Option<c_int> {
    let fd = memfd(b"pengudroid-dma-heap\0");
    if fd < 0 {
        return None;
    }
    DMA_HEAP_FDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(fd);
    if trace_enabled() {
        diag(&format!("[binder]   dma_heap fd {fd}\n"));
    }
    Some(fd)
}

/// `struct dma_heap_allocation_data { u64 len; u32 fd; u32 fd_flags; u64 heap_flags; }`.
unsafe fn dma_heap_ioctl(fd: c_int, request: c_ulong, arg: *mut c_void) -> Option<i64> {
    let known = DMA_HEAP_FDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&fd);
    if !known {
        return None;
    }
    if request != DMA_HEAP_IOCTL_ALLOC || arg.is_null() {
        return Some(-(libc::EINVAL as i64));
    }
    let len = *(arg as *const u64);
    let buf = memfd(b"pengudroid-dmabuf\0");
    if buf < 0 {
        return Some(-(libc::ENOMEM as i64));
    }
    if libc::ftruncate(buf, len as libc::off_t) != 0 {
        libc::close(buf);
        return Some(-(libc::ENOMEM as i64));
    }
    *((arg as *mut u32).add(2)) = buf as u32;
    if trace_enabled() {
        diag(&format!("[binder]   dma_heap alloc {len} -> fd {buf}\n"));
    }
    Some(0)
}

/// `long __pengudroid_binder_ioctl(int fd, unsigned long request, void *arg)`
///
/// `PD_IOCTL_NOT_HANDLED` (`-4096`) tells the C shim to forward the request.
///
/// # Safety
/// `arg` must be valid for `request`.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_ioctl(
    fd: c_int,
    request: c_ulong,
    arg: *mut c_void,
) -> i64 {
    match ioctl(fd, request, arg) {
        Some(result) => result as i64,
        None => match dma_heap_ioctl(fd, request, arg) {
            Some(result) => result,
            None => -4096,
        },
    }
}

/// `void __pengudroid_binder_mapping(int fd, void *addr, unsigned long len)`
///
/// Called by the C `mmap` shim so replies can be placed in libbinder's
/// transfer area.
///
/// # Safety
/// Called from C with the result of the `mmap` syscall.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_mapping(fd: c_int, addr: *mut c_void, len: usize) {
    if !addr.is_null() {
        record_mapping(fd, addr as usize, len);
    }
}

/// `void __pengudroid_binder_set_package_info(const uint8_t *bytes, size_t len)`
///
/// Installs the serialized `PackageInfo` the broker answers
/// `IPackageManager.getPackageInfo` with.
///
/// # Safety
/// `ptr` must point to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_package_info(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
    *PACKAGE_INFO.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
}

/// `void __pengudroid_binder_set_application_info(const uint8_t *bytes, size_t len)`
///
/// Installs the serialized `ApplicationInfo` the broker answers
/// `IPackageManager.getApplicationInfo` with.
///
/// # Safety
/// `ptr` must point to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_application_info(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
    *APPLICATION_INFO.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
}

/// `void __pengudroid_binder_set_provider_entry(const char *name, size_t name_len,
///                                            const uint8_t *bytes, size_t len)`
///
/// `name` is a class name, or an `auth:`-prefixed authority when the entry is
/// meant for `resolveContentProvider` (IPM code 41).
///
/// # Safety
/// Both pointers must be readable for their stated lengths.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_provider_entry(
    name: *const u8,
    name_len: usize,
    bytes: *const u8,
    len: usize,
) {
    if name.is_null() || bytes.is_null() || name_len == 0 || len == 0 {
        return;
    }
    let key = String::from_utf8_lossy(std::slice::from_raw_parts(name, name_len)).into_owned();
    let value = std::slice::from_raw_parts(bytes, len).to_vec();
    PROVIDER_ENTRIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, value);
}

/// Publish a manifest ServiceInfo and its framework-provided transaction code.
///
/// # Safety
/// Both pointers must be readable for their stated lengths.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_service_entry_v2(
    code: u32,
    name: *const u8,
    name_len: usize,
    bytes: *const u8,
    len: usize,
    isolated_process: bool,
) {
    if code == 0 || name.is_null() || bytes.is_null() || name_len == 0 || len == 0 {
        return;
    }
    let key = String::from_utf8_lossy(std::slice::from_raw_parts(name, name_len)).into_owned();
    let entry = PackageServiceEntry {
        bytes: std::slice::from_raw_parts(bytes, len).to_vec(),
        isolated_process,
    };
    let mut entries = SERVICE_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    if entries.0 != code {
        entries.1.clear();
    }
    entries.0 = code;
    entries.1.insert(key, entry);
}

/// Install replies built from a framework-verified WebView provider APK.
/// # Safety
/// `codes` addresses four words; other pointers address their stated byte lengths.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_webview(
    codes: *const u32,
    package: *const u8,
    package_len: usize,
    application: *const u8,
    application_len: usize,
    response: *const u8,
    response_len: usize,
) {
    if codes.is_null()
        || package.is_null()
        || application.is_null()
        || response.is_null()
        || package_len == 0
        || application_len == 0
        || response_len == 0
    {
        return;
    }
    let codes: [u32; 4] = std::slice::from_raw_parts(codes, 4).try_into().unwrap();
    if codes.iter().any(|code| *code == 0) {
        return;
    }
    *WEBVIEW_REPLIES.lock().unwrap_or_else(|e| e.into_inner()) = WebViewReplies {
        codes,
        package: std::slice::from_raw_parts(package, package_len).to_vec(),
        application: std::slice::from_raw_parts(application, application_len).to_vec(),
        response: std::slice::from_raw_parts(response, response_len).to_vec(),
    };
}

/// `void __pengudroid_binder_set_window_relayout_result(const uint8_t *bytes, size_t len)`
///
/// # Safety
/// `ptr` must point to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_window_relayout_result(
    ptr: *const u8,
    len: usize,
) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
    *WINDOW_RELAYOUT_RESULT
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = bytes;
}

thread_local! {
    // Binder's synchronous write runs on the Java caller's thread. Nested
    // calls restore the previous route in ServiceConnections.invoke's finally.
    static SERVICE_ROUTE: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
}

/// Registered as ServiceConnections.swapRoute(int). No Java object addresses
/// or borrowed Binder cookies survive the transaction.
#[no_mangle]
pub extern "system" fn __pengudroid_binder_swap_service_route(
    _env: *mut c_void,
    _class: *mut c_void,
    route: i32,
) -> i32 {
    SERVICE_ROUTE.with(|slot| slot.replace(route))
}

struct ServiceRequest {
    package: String,
    class: String,
    /// Zero for startService, otherwise the single-use IServiceConnection key.
    route: i32,
    parcel: Vec<u8>,
    intent_offset: usize,
}

const SERVICE_RECORD_CAP: usize = 8192;
static SERVICE_REQUESTS: Mutex<Vec<ServiceRequest>> = Mutex::new(Vec::new());

fn service_record_fits(package: &str, class: &str, data: &[u8]) -> bool {
    20 + package.len() + class.len() + data.len() <= SERVICE_RECORD_CAP
}

fn note_service_request(package: String, class: String, route: i32, data: &[u8], intent_offset: usize) {
    let mut queue = SERVICE_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    // Each binding, including a rebind to the same component, has its own route.
    if !queue.iter().any(|r| {
        r.package == package && r.class == class && (r.route == 0) == (route == 0)
    }) {
        unsafe {
            diag(&format!(
                "[binder] service request: {} {package}/{class}\n",
                if route == 0 { "start" } else { "bind" }
            ));
        }
    }
    queue.push(ServiceRequest {
        package,
        class,
        route,
        parcel: data.to_vec(),
        intent_offset,
    });
}

/// Pop the oldest recorded service request.
///
/// Writes one record into `out` and returns `0`; `-1` when the queue is empty
/// or the record does not fit `cap`.
///
/// Record layout (all integers little-endian):
/// ```text
/// [i32 route][u32 pkg_len][u32 cls_len][u32 intent_offset][u32 parcel_len]
/// [pkg bytes][class bytes][parcel bytes]
/// ```
/// The host calls this from its service thread; see
/// `apphost::spawn_service_host`.
///
/// # Safety
/// `out` must point at `cap` writable bytes and `out_len` at a writable
/// `usize`.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_take_service_request_v2(
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i32 {
    if out.is_null() || out_len.is_null() {
        return -1;
    }
    let request = {
        let mut queue = SERVICE_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
        if queue.is_empty() {
            return -1;
        }
        queue.remove(0)
    };
    let pkg = request.package.as_bytes();
    let cls = request.class.as_bytes();
    let total = 20 + pkg.len() + cls.len() + request.parcel.len();
    if total > cap {
        unsafe {
            diag(&format!(
                "[binder] dropping an oversized service request: {}/{}\n",
                request.package, request.class
            ));
        }
        return -1;
    }
    let mut record = Vec::with_capacity(total);
    record.extend_from_slice(&request.route.to_ne_bytes());
    record.extend_from_slice(&(pkg.len() as u32).to_ne_bytes());
    record.extend_from_slice(&(cls.len() as u32).to_ne_bytes());
    record.extend_from_slice(&(request.intent_offset as u32).to_ne_bytes());
    record.extend_from_slice(&(request.parcel.len() as u32).to_ne_bytes());
    record.extend_from_slice(pkg);
    record.extend_from_slice(cls);
    record.extend_from_slice(&request.parcel);
    std::ptr::copy_nonoverlapping(record.as_ptr(), out, record.len());
    *out_len = record.len();
    0
}

/// One hosted activity transition recorded by the broker.
///
/// The activity itself must be created on the main Looper thread, so the
/// broker never calls into the framework: it records the transaction and lets
/// `apphost` replay it as `ActivityThread.handleLaunchActivity` /
/// `handlePauseActivity` / `handleDestroyActivity`.
#[derive(Clone)]
pub struct ActivityRequest {
    /// `0` = start, `1` = finish.
    pub op: u8,
    /// Result code on finish, request code on start for result.
    pub result: i32,
    /// Finishing token, or original result recipient (zero for ordinary starts).
    pub token: u64,
    pub result_who: Option<String>,
    pub package: String,
    pub class: String,
    /// The transaction buffer, verbatim.
    pub parcel: Vec<u8>,
    /// Offset of the `Intent` inside `parcel`, or 0 when it was not located.
    pub intent_offset: usize,
}

/// Binder transactions can carry a whole `PlayQueue` intent. 512 KiB leaves
/// room for that while keeping the bounded queue's worst case predictable.
pub const ACTIVITY_REQUEST_CAP: usize = 512 * 1024;
/// Requests are only generated by user actions; eight pending transitions is
/// already more than the host can meaningfully present.
const ACTIVITY_REQUEST_QUEUE_CAP: usize = 8;

static ACTIVITY_REQUESTS: Mutex<Vec<ActivityRequest>> = Mutex::new(Vec::new());

/// One file-selection request issued by the guest through an implicit
/// `Intent` (`ACTION_OPEN_DOCUMENT`, `ACTION_GET_CONTENT`, `ACTION_PICK`).
///
/// Such intents carry no `ComponentName`, so the ordinary activity path
/// cannot host them. The broker records the action and MIME type and lets the
/// Qt host open the system file picker; the selected file is later copied
/// into the guest's storage and delivered as the activity result.
#[derive(Clone, Debug)]
pub struct FilePickRequest {
    pub action: String,
    pub mime: String,
    pub activity_token: u64,
    pub request_code: i32,
    pub result_who: Option<String>,
}

static FILE_PICK_REQUESTS: Mutex<Vec<FilePickRequest>> = Mutex::new(Vec::new());

/// The file-picker actions the host answers with the system picker.
const FILE_PICK_ACTIONS: [&str; 4] = [
    "android.intent.action.OPEN_DOCUMENT",
    "android.intent.action.GET_CONTENT",
    "android.intent.action.PICK",
    "android.provider.action.PICK_IMAGES",
];

/// Find the registered resultTo binder after the Intent. Using the Parcel's
/// object offsets avoids guessing the length of the Intent's extras.
fn activity_result_caller(data: &[u8], at: usize, offsets: &[u64]) -> Option<(u64, i32, Option<String>)> {
    let tokens = ACTIVITY_TOKENS.lock().unwrap_or_else(|e| e.into_inner());
    for &offset in offsets.iter().rev() {
        let offset = usize::try_from(offset).ok()?;
        if offset <= at {
            continue;
        }
        let Some(identity) = activity_token_at(data, offset) else {
            continue;
        };
        let Some(&token) = tokens.get(&identity) else {
            continue;
        };
        let (who, next) = read_string16(data, offset + 28)?;
        let code = u32_at(data, next)? as i32;
        return (code >= 0).then_some((token, code, who));
    }
    None
}

/// Parse the implicit Intent and the original startActivityForResult caller.
fn file_pick_intent(data: &[u8], at: usize, offsets: &[u64]) -> Option<FilePickRequest> {
    let (action, after_action) = read_string8(data, at)?;
    let action = action?;
    if !FILE_PICK_ACTIONS.contains(&action.as_str()) {
        return None;
    }
    let after_uri = intent_uri_end(data, after_action)?;
    let (mime, _) = read_string8(data, after_uri)?;
    let mime = mime.unwrap_or_else(|| {
        if action == "android.provider.action.PICK_IMAGES" {
            "image/*".into()
        } else {
            String::new()
        }
    });
    let (activity_token, request_code, result_who) = activity_result_caller(data, at, offsets)?;
    Some(FilePickRequest {
        action,
        mime,
        activity_token,
        request_code,
        result_who,
    })
}

/// Queue a file-selection request. Returns `false` when the queue is full.
fn note_file_pick(request: FilePickRequest) -> bool {
    let mut queue = FILE_PICK_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    if queue.len() >= 4 {
        unsafe {
            diag("[binder] file pick rejected: request queue is full\n");
        }
        return false;
    }
    queue.push(request);
    ACTIVITY_WAKEUP.store(true, Ordering::Release);
    unsafe {
        diag(&format!(
            "[binder] file pick request queued: action={} mime={}\n",
            queue.last().map(|r| r.action.as_str()).unwrap_or_default(),
            queue.last().map(|r| r.mime.as_str()).unwrap_or_default()
        ));
    }
    true
}

/// Pop the oldest file-selection request.
///
/// Writes `[u64 token][i32 request_code][u32 action_len][u32 mime_len]
/// [u32 who_len][action][mime][who]` (`u32::MAX` for a null resultWho).
/// Returns `0` on success and `-1` when empty or the record does not fit.
///
/// # Safety
/// `out` must point at `cap` writable bytes and `out_len` at a writable
/// `usize`.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_take_file_pick_request(
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i32 {
    if out.is_null() || out_len.is_null() {
        return -1;
    }
    let request = {
        let mut queue = FILE_PICK_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
        if queue.is_empty() {
            return -1;
        }
        queue.remove(0)
    };
    let who = request.result_who.as_deref().unwrap_or_default();
    let total = 24 + request.action.len() + request.mime.len() + who.len();
    if total > cap {
        return -1;
    }
    let mut record = Vec::with_capacity(total);
    record.extend_from_slice(&request.activity_token.to_ne_bytes());
    record.extend_from_slice(&request.request_code.to_ne_bytes());
    record.extend_from_slice(&(request.action.len() as u32).to_ne_bytes());
    record.extend_from_slice(&(request.mime.len() as u32).to_ne_bytes());
    let who_len = request.result_who.as_ref().map_or(u32::MAX, |s| s.len() as u32);
    record.extend_from_slice(&who_len.to_ne_bytes());
    record.extend_from_slice(request.action.as_bytes());
    record.extend_from_slice(request.mime.as_bytes());
    record.extend_from_slice(who.as_bytes());
    std::ptr::copy_nonoverlapping(record.as_ptr(), out, record.len());
    *out_len = record.len();
    0
}

/// Record an activity start. Returns `false` when the request cannot be hosted
/// (unknown package, oversized buffer, or a full queue); the caller must not
/// report success in that case.
fn note_activity_start(package: &str, class: &str, data: &[u8], intent_offset: usize, offsets: &[u64]) -> bool {
    if data.len() > ACTIVITY_REQUEST_CAP
        || package.len() > 1024
        || class.len() > 1024
        || intent_offset == 0
        || intent_offset >= data.len()
    {
        unsafe {
            diag(&format!(
                "[binder] startActivity rejected: {package}/{class} needs {} bytes (cap {ACTIVITY_REQUEST_CAP})\n",
                data.len()
            ));
        }
        return false;
    }
    let hosted = HOSTED_PACKAGE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if hosted.as_deref() != Some(package) {
        unsafe {
            diag(&format!(
                "[binder] startActivity rejected: {package}/{class} is outside the hosted package {:?}\n",
                hosted
            ));
        }
        return false;
    }
    if !HOSTED_ACTIVITIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(class)
    {
        return false;
    }
    let mut queue = ACTIVITY_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    if queue.len() >= ACTIVITY_REQUEST_QUEUE_CAP {
        unsafe {
            diag("[binder] startActivity rejected: activity request queue is full\n");
        }
        return false;
    }
    // Only the paired host that registered the Back handshake knows the
    // extended request format. Legacy consumers require the original size.
    let results_supported = ACTIVITY_BACK_CODES.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let (token, result, result_who) = if results_supported {
        activity_result_caller(data, intent_offset, offsets).unwrap_or_default()
    } else {
        (0, 0, None)
    };
    if data.len() + result_who.as_ref().map_or(0, |who| who.len() + 4) > ACTIVITY_REQUEST_CAP {
        return false;
    }
    queue.push(ActivityRequest {
        op: 0,
        result,
        token,
        result_who,
        package: package.to_string(),
        class: class.to_string(),
        parcel: data.to_vec(),
        intent_offset,
    });
    ACTIVITY_WAKEUP.store(true, Ordering::Release);
    unsafe {
        diag(&format!(
            "[binder] activity request: start {package}/{class}\n"
        ));
    }
    true
}

fn note_activity_finish(token: u64, result: i32, data: &[u8], intent_offset: usize) -> bool {
    let mut queue = ACTIVITY_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    if queue.len() >= ACTIVITY_REQUEST_QUEUE_CAP {
        unsafe {
            diag("[binder] finishActivity rejected: activity request queue is full\n");
        }
        return false;
    }
    queue.push(ActivityRequest {
        op: 1,
        result,
        token,
        result_who: None,
        package: String::new(),
        class: String::new(),
        parcel: data.to_vec(),
        intent_offset,
    });
    ACTIVITY_WAKEUP.store(true, Ordering::Release);
    unsafe {
        diag(&format!(
            "[binder] activity request: finish token={token}\n"
        ));
    }
    true
}

/// Pop the oldest recorded activity transition.
///
/// Record layout (all integers little-endian):
/// ```text
/// [u32 op][i32 result][u64 token][u32 pkg_len][u32 cls_len][u32 intent_offset][u32 parcel_len]
/// [pkg bytes][class bytes][parcel bytes][optional resultWho: u32 length + UTF-8]
/// ```
/// Returns `0` on success and `-1` when the queue is empty or the record does
/// not fit `cap`.
///
/// # Safety
/// `out` must point at `cap` writable bytes and `out_len` at a writable
/// `usize`.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_take_activity_request(
    out: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i32 {
    if out.is_null() || out_len.is_null() {
        return -1;
    }
    let request = {
        let mut queue = ACTIVITY_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(first) = queue.first() else {
            return -1;
        };
        let total = 32 + first.package.len() + first.class.len() + first.parcel.len()
            + first.result_who.as_ref().map_or(0, |who| 4 + who.len());
        if total > cap {
            return -1;
        }
        queue.remove(0)
    };
    let pkg = request.package.as_bytes();
    let cls = request.class.as_bytes();
    let total = 32 + pkg.len() + cls.len() + request.parcel.len();
    let mut record = Vec::with_capacity(total);
    record.extend_from_slice(&(request.op as u32).to_ne_bytes());
    record.extend_from_slice(&request.result.to_ne_bytes());
    record.extend_from_slice(&request.token.to_ne_bytes());
    record.extend_from_slice(&(pkg.len() as u32).to_ne_bytes());
    record.extend_from_slice(&(cls.len() as u32).to_ne_bytes());
    record.extend_from_slice(&(request.intent_offset as u32).to_ne_bytes());
    record.extend_from_slice(&(request.parcel.len() as u32).to_ne_bytes());
    record.extend_from_slice(pkg);
    record.extend_from_slice(cls);
    record.extend_from_slice(&request.parcel);
    if let Some(who) = request.result_who {
        record.extend_from_slice(&(who.len() as u32).to_ne_bytes());
        record.extend_from_slice(who.as_bytes());
    }
    std::ptr::copy_nonoverlapping(record.as_ptr(), out, record.len());
    *out_len = record.len();
    0
}

/// # Safety
/// `ptr` must point to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_activity_info(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
    *ACTIVITY_INFO.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
}

/// `void __pengudroid_binder_set_provider_info(const uint8_t *bytes, size_t len)`
///
/// # Safety
/// `ptr` must point to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_provider_info(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
    *PROVIDER_INFO.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
}

/// `void __pengudroid_binder_set_empty_bundle(const uint8_t *bytes, size_t len)`
///
/// # Safety
/// `ptr` must point to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_empty_bundle(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
    *EMPTY_BUNDLE.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
}

/// `void __pengudroid_binder_set_setting(const char *key, size_t key_len,
///                                      const uint8_t *bytes, size_t len)`
///
/// # Safety
/// `key` must point to `key_len` readable bytes and `bytes` to `len` readable
/// bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_setting(
    key: *const u8,
    key_len: usize,
    ptr: *const u8,
    len: usize,
) {
    if key.is_null() || key_len == 0 || ptr.is_null() || len == 0 {
        return;
    }
    let Ok(name) = std::str::from_utf8(std::slice::from_raw_parts(key, key_len)) else {
        return;
    };
    let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
    let mut entries = SETTING_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    match entries.iter_mut().find(|(k, _)| k == name) {
        Some(slot) => slot.1 = bytes,
        None => entries.push((name.to_string(), bytes)),
    }
}

/// Install the virtual keyboard's framework-written InputDevice parcel.
/// # Safety
/// `ptr` must reference `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_input_device(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    *VIRTUAL_INPUT_DEVICE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = std::slice::from_raw_parts(ptr, len).to_vec();
}

/// Install the virtual Xbox 360 gamepad's framework-written InputDevice parcel.
/// # Safety
/// `ptr` must reference `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_gamepad_device(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    *VIRTUAL_GAMEPAD_DEVICE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = std::slice::from_raw_parts(ptr, len).to_vec();
}

/// `void __pengudroid_binder_set_display_info(const uint8_t *bytes, size_t len)`
///
/// # Safety
/// `ptr` must point to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_display_info(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
    *DISPLAY_INFO.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
}

/// `void __pengudroid_binder_set_resized_payload(const uint8_t *bytes, size_t len)`
///
/// Installs the body of `IWindow.resized` after the interface token. The host
/// marshals it, because `ClientWindowFrames`/`InsetsState` are framework types
/// whose field order is a framework detail.
///
/// # Safety
/// `ptr` must point to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_resized_payload(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
    *RESIZED_PAYLOAD.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
}

/// `int __pengudroid_binder_mmap_prot(int fd, int prot)`
///
/// libbinder maps the driver read-only; the emulated device must also be
/// writable so replies can be placed in the transfer area.
///
/// # Safety
/// Pure computation.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_mmap_prot(fd: c_int, prot: c_int) -> c_int {
    if is_device(fd) {
        prot | libc::PROT_WRITE
    } else {
        prot
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static CONTRACT_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct RestoreTable<'a, T> {
        table: &'a Mutex<T>,
        previous: Option<T>,
    }

    fn reset_table<T>(table: &Mutex<T>, value: T) -> RestoreTable<'_, T> {
        let previous =
            std::mem::replace(&mut *table.lock().unwrap_or_else(|e| e.into_inner()), value);
        RestoreTable {
            table,
            previous: Some(previous),
        }
    }

    impl<T> Drop for RestoreTable<'_, T> {
        fn drop(&mut self) {
            *self.table.lock().unwrap_or_else(|e| e.into_inner()) = self.previous.take().unwrap();
        }
    }

    #[test]
    fn input_method_list_reply_matches_the_framework_empty_safe_list() {
        for code in [3, 4] {
            let tr = TransactionData {
                target_handle: handle_for("input_method"),
                code,
                ..Default::default()
            };
            let mut parcel = Vec::new();
            let mut objects = Vec::new();
            assert!(input_method_transaction(&tr, &mut parcel, &mut objects));
            assert_eq!(parcel, [0i32, 1, -1].map(i32::to_ne_bytes).concat());
            assert!(objects.is_empty());
        }
    }

    #[test]
    fn requested_ime_visibility_reads_the_mask_after_the_window_binder() {
        let mut data = aidl_interface_token("android.view.IWindowSession");
        data.extend_from_slice(&BINDER_TYPE_BINDER.to_ne_bytes());
        data.resize(data.len() + 24, 0); // remainder of the 28-byte v8 object
        assert_eq!(parse_requested_ime_visibility(&data), None);
        let mask_at = data.len();
        data.extend_from_slice(&0b1011u32.to_ne_bytes());
        assert_eq!(parse_requested_ime_visibility(&data), Some(true));
        data[mask_at..].copy_from_slice(&0b0011u32.to_ne_bytes());
        assert_eq!(parse_requested_ime_visibility(&data), Some(false));
    }

    #[test]
    fn restarting_an_editor_does_not_apply_its_window_entry_ime_policy() {
        let mut data = aidl_interface_token("com.android.internal.view.IInputMethodManager");
        let reason_at = data.len();
        data.extend_from_slice(&4i32.to_ne_bytes()); // restartInput
        data.resize(data.len() + 56, 0); // two v8 objects with stability
        for word in [3i32, 0, 0, 1, 2_097_155] {
            data.extend_from_slice(&word.to_ne_bytes());
        }
        let (reason, input_type, mode) = parse_start_input(&data).unwrap();
        assert_eq!((reason, input_type, mode), (4, 2_097_155, 3));
        assert!(!start_input_requests_ime_policy(reason, input_type, mode));
        for reason in [3i32, 5] {
            assert!(!start_input_requests_ime_policy(reason, input_type, mode));
            assert!(start_input_requests_ime_policy(reason, -1, mode));
            assert!(start_input_requests_ime_policy(reason, input_type, 7));
        }
        for reason in [1i32, 2] {
            data[reason_at..reason_at + 4].copy_from_slice(&reason.to_ne_bytes());
            let (reason, input_type, mode) = parse_start_input(&data).unwrap();
            assert!(start_input_requests_ime_policy(reason, input_type, mode));
        }
        assert_eq!(parse_start_input(&data[..data.len() - 1]), None);
    }

    fn assert_required_transaction_table<const N: usize>(
        table: &Mutex<Option<[u32; N]>>,
        setter: unsafe extern "C" fn(*const u32, usize) -> bool,
        codes: [u32; N],
    ) {
        assert!(!unsafe { setter(std::ptr::null(), N) });
        for len in [0, N - 1, N + 1] {
            assert!(!unsafe { setter(codes.as_ptr(), len) });
        }
        assert_eq!(*table.lock().unwrap(), None);
        assert!(unsafe { setter(codes.as_ptr(), N) });
        for i in 0..N {
            for invalid in [0, 0x00ff_fffe, 0x00ff_ffff, 0x0100_0000] {
                let mut bad = codes;
                bad[i] = invalid;
                assert!(!unsafe { setter(bad.as_ptr(), N) });
                assert_eq!(*table.lock().unwrap(), Some(codes));
            }
            for j in 0..i {
                let mut bad = codes;
                bad[i] = bad[j];
                assert!(!unsafe { setter(bad.as_ptr(), N) });
                assert_eq!(*table.lock().unwrap(), Some(codes));
            }
        }
    }

    fn transaction(target_handle: u32, code: u32, data: &[u8]) -> TransactionData {
        TransactionData {
            target_handle,
            code,
            data_size: data.len() as u64,
            data_ptr: data.as_ptr() as u64,
            ..TransactionData::default()
        }
    }

    fn assert_unknown_transaction(reply: Reply) {
        assert_eq!(reply.flags, TF_STATUS_CODE);
        assert_eq!(reply.parcel, UNKNOWN_TRANSACTION.to_ne_bytes());
        assert!(reply.objects.is_empty());
    }

    fn assert_handle_reply(reply: Reply, name: &str) {
        assert_eq!(reply.flags, 0);
        assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
        assert_eq!(reply.objects, [4]);
        assert_eq!(&reply.parcel[4..8], &BINDER_TYPE_HANDLE.to_ne_bytes());
        assert_eq!(&reply.parcel[12..16], &handle_for(name).to_ne_bytes());
    }

    #[test]
    fn recognises_the_binder_devices() {
        for p in [
            b"/dev/binder".as_slice(),
            b"/dev/binderfs/binder",
            b"/dev/hwbinder",
            b"/dev/vndbinder",
        ] {
            assert!(is_binder_device(p), "{p:?}");
        }
        for p in [
            b"/dev/ashmem".as_slice(),
            b"/system/binder",
            b"/dev/binderx",
        ] {
            assert!(!is_binder_device(p), "{p:?}");
        }
    }

    #[test]
    fn the_version_ioctl_reports_protocol_8() {
        if open_device(b"/dev/binder").is_none() {
            return; // memfd unavailable on this host
        }
        let fd = BINDER_FD.load(Ordering::Relaxed);
        assert!(is_device(fd));
        let mut version: c_int = 0;
        let r = unsafe {
            ioctl(
                fd,
                BINDER_VERSION,
                &mut version as *mut c_int as *mut c_void,
            )
        };
        assert_eq!(r, Some(0));
        assert_eq!(version, BINDER_CURRENT_PROTOCOL_VERSION);
    }

    #[test]
    fn ioctls_on_other_fds_are_not_handled() {
        assert!(unsafe { ioctl(0, BINDER_VERSION, std::ptr::null_mut()) }.is_none());
    }

    #[test]
    fn command_sizes_match_the_binder_abi() {
        assert_eq!(command_payload(BC_TRANSACTION), Some(64));
        assert_eq!(command_payload(BC_REPLY), Some(64));
        assert_eq!(command_payload(BC_FREE_BUFFER), Some(8));
        assert_eq!(command_payload(BC_ENTER_LOOPER), Some(0));
        assert_eq!(command_payload(0xdead_beef), None);
        assert_eq!(command_payload(0x0000_720c), None);
        assert_eq!(command_payload(0x8004_6302), None);
        assert_eq!(command_payload(0x0004_6302), None);
        assert_eq!(command_payload(BC_INCREFS_DONE), Some(16));
        assert_eq!(command_payload(BC_ATTEMPT_ACQUIRE), Some(8));
    }

    /// Compile the reference UAPI, rather than comparing two handwritten tables.
    #[test]
    fn android17_kernel_uapi_matches() {
        use std::process::Command;
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let kernel = std::env::var_os("PENGUDROID_TEST_KERNEL_SOURCE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| root.join(".toolchain/references/kernel-android17-6.18-2026-06_r1"));
        let header = kernel.join("include/uapi/linux/android/binder.h");
        if !header.exists() {
            eprintln!(
                "reference kernel absent; set PENGUDROID_TEST_KERNEL_SOURCE for UAPI verification"
            );
            return;
        }
        let temp = std::env::temp_dir().join(format!("pd-binder-uapi-{}", std::process::id()));
        std::fs::create_dir_all(&temp).unwrap();
        let source = temp.join("probe.c");
        let executable = temp.join("probe");
        let mut c = format!(
            "#include <stdio.h>\n#include \"{}\"\nint main(void) {{\n",
            header.display()
        );
        c.push_str("printf(\"%u\\n\", (unsigned)BC_TRANSACTION);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_REPLY);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_ACQUIRE_RESULT);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_FREE_BUFFER);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_INCREFS);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_ACQUIRE);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_RELEASE);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_DECREFS);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_INCREFS_DONE);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_ACQUIRE_DONE);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_ATTEMPT_ACQUIRE);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_REGISTER_LOOPER);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_ENTER_LOOPER);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_EXIT_LOOPER);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_REQUEST_DEATH_NOTIFICATION);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_CLEAR_DEATH_NOTIFICATION);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_DEAD_BINDER_DONE);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_TRANSACTION_SG);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BC_REPLY_SG);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BR_TRANSACTION_COMPLETE);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BR_REPLY);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)BR_TRANSACTION);\n");
        c.push_str("printf(\"%u\\n\", (unsigned)TF_STATUS_CODE);\n");
        c.push_str("printf(\"%zu\\n%zu\\n\", sizeof(struct binder_transaction_data), sizeof(struct binder_write_read));\nreturn 0;}\n");
        std::fs::write(&source, c).unwrap();
        assert!(Command::new("cc")
            .arg(&source)
            .arg("-o")
            .arg(&executable)
            .status()
            .unwrap()
            .success());
        let output = Command::new(&executable).output().unwrap();
        assert!(output.status.success());
        let actual: Vec<u64> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|s| s.parse().unwrap())
            .collect();
        let expected: Vec<u64> = vec![
            BC_TRANSACTION as u64,
            BC_REPLY as u64,
            BC_ACQUIRE_RESULT as u64,
            BC_FREE_BUFFER as u64,
            BC_INCREFS as u64,
            BC_ACQUIRE as u64,
            BC_RELEASE as u64,
            BC_DECREFS as u64,
            BC_INCREFS_DONE as u64,
            BC_ACQUIRE_DONE as u64,
            BC_ATTEMPT_ACQUIRE as u64,
            BC_REGISTER_LOOPER as u64,
            BC_ENTER_LOOPER as u64,
            BC_EXIT_LOOPER as u64,
            BC_REQUEST_DEATH_NOTIFICATION as u64,
            BC_CLEAR_DEATH_NOTIFICATION as u64,
            BC_DEAD_BINDER_DONE as u64,
            BC_TRANSACTION_SG as u64,
            BC_REPLY_SG as u64,
            BR_TRANSACTION_COMPLETE as u64,
            BR_REPLY as u64,
            BR_TRANSACTION as u64,
            TF_STATUS_CODE as u64,
            std::mem::size_of::<TransactionData>() as u64,
            std::mem::size_of::<WriteRead>() as u64,
        ];
        assert_eq!(actual, expected);
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn android17_display_info_has_sized_nested_parcelables() {
        let word =
            |bytes: &[u8], at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap());
        let mut parcel = Vec::new();
        push_static_display_info(&mut parcel);
        assert_eq!(parcel.len(), 36);
        assert_eq!((word(&parcel, 0), word(&parcel, 4)), (1, 32));
        assert_eq!(word(&parcel, 16), 2.0f32.to_bits());
        parcel.clear();
        push_dynamic_display_info(&mut parcel);
        assert_eq!(parcel.len(), 112);
        for (offset, expected) in [
            (0, 1),
            (4, 108),
            (8, 1),
            (12, 1),
            (16, 76),
            (20, 1),
            (24, 1),
            (28, 12),
            (32, 720),
            (36, 1280),
            (92, 1),
            (96, 60.0f32.to_bits()),
            (100, 1),
            (104, 0),
            (108, 0),
        ] {
            assert_eq!(word(&parcel, offset), expected, "field at {offset}");
        }
    }

    #[test]
    fn display_contract_requires_the_shared_api37_property() {
        const CHILD: &str = "PENGUDROID_BINDER_TEST_PLATFORM_FAILURES";
        if std::env::var_os(CHILD).is_some() {
            // Isolate property mutations from the other host unit tests. This
            // process never loads an Android framework or runtime.
            for sdk in [None, Some(""), Some("33"), Some("36"), Some("38")] {
                {
                    let mut props = crate::props_lock();
                    if let Some(sdk) = sdk {
                        props.insert("ro.build.version.sdk".to_string(), sdk.to_string());
                    } else {
                        props.remove("ro.build.version.sdk");
                    }
                }
                assert!(send_vsync().is_err());
                for (name, code, descriptor) in [
                    (
                        "SurfaceFlinger",
                        ISC_CREATE_CONNECTION,
                        "android.gui.ISurfaceComposer",
                    ),
                    (
                        "SurfaceFlingerAIDL",
                        ISC_GET_PHYSICAL_DISPLAY_IDS,
                        "android.gui.ISurfaceComposer",
                    ),
                    (
                        "surface_composer_client",
                        ISCC_CREATE_SURFACE,
                        "android.gui.ISurfaceComposerClient",
                    ),
                    (
                        "display_event_connection",
                        IDEC_STEAL_RECEIVE_CHANNEL,
                        "android.gui.IDisplayEventConnection",
                    ),
                    (
                        "display_event_connection",
                        IDEC_REQUEST_NEXT_VSYNC,
                        "android.gui.IDisplayEventConnection",
                    ),
                ] {
                    let data = service_request(descriptor, "");
                    assert_unknown_transaction(unsafe {
                        make_reply(&transaction(handle_for(name), code, &data), 1)
                    });
                }
                assert!(VSYNC_SEND_FDS.lock().unwrap().is_empty());
            }
            return;
        }
        assert!(check_api37_sdk(Some("37")).is_ok());
        for sdk in [None, Some(""), Some("33"), Some("36"), Some("38")] {
            let error = check_api37_sdk(sdk).unwrap_err();
            assert!(error.contains("ro.build.version.sdk must be 37"));
        }
        // The emitter reads the shared property store, not an environment-only
        // SDK selector or a default for a missing property.
        require_api37().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "binder::tests::display_contract_requires_the_shared_api37_property",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env_remove("PENGUDROID_ROOT")
            .env_remove("BIONIC_APPCOMPAT_OVERRIDE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn compositor_edges_are_fresh_one_shot_hints_not_a_backlog() {
        let mut clock = CompositorClock::default();
        clock.edge = 10_000_000;
        assert_eq!(clock.timestamp(11_000_000), 10_000_000);
        assert_eq!(clock.timestamp(11_500_000), 11_500_000);
        clock.edge = 11_000_000; // late relative to another connection
        assert_eq!(clock.timestamp(12_000_000), 12_000_000);
        clock.edge = 13_000_000; // app was paused
        assert_eq!(clock.timestamp(900_000_000), 900_000_000);
        clock.edge = 950_000_000; // future clock
        assert_eq!(clock.timestamp(910_000_000), 910_000_000);
    }

    #[test]
    fn display_period_paces_requests_unless_explicitly_overridden() {
        for period in [41_666_667, 16_666_667, 11_111_111, 8_333_333, 4_166_667] {
            let timing = vsync_timing(None, Some(period));
            assert_eq!(timing.interval, period);
            assert_eq!(timing.request_spacing, period);
        }
        let manual = vsync_timing(Some(33_333), Some(8_333_333));
        assert_eq!(manual.interval, 33_333_000);
        assert_eq!(manual.request_spacing, 16_666_500);
        assert_eq!(vsync_timing(Some(i64::MAX), Some(0)).interval, VSYNC_FRAME_INTERVAL_NS);
        assert_eq!(vsync_timing(None, None).request_spacing, VSYNC_FRAME_INTERVAL_NS / 2);
    }

    #[test]
    fn vsync_timer_rechecks_the_earliest_connection_without_losing_other_requests() {
        let mut requests = VsyncRequests::new();
        for (id, interval) in [(7, 30), (8, 10), (9, 10)] {
            let request = requests.entry(id).or_default();
            request.complete(100);
            assert_eq!(request.schedule(101, interval), VsyncDelivery::At(100 + interval));
            assert_eq!(request.schedule(102, 50), VsyncDelivery::Pending);
        }
        for (deadline, id) in [(110, 8), (110, 9), (130, 7)] {
            assert_eq!(next_vsync_request(&requests), Some((deadline, id)));
            requests.get_mut(&id).unwrap().complete(deadline);
        }
        assert_eq!(next_vsync_request(&requests), None);
    }

    #[test]
    fn vsync_timer_rearms_after_delivery_to_two_display_connections() {
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixDatagram;
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let clients = [0xff00_0011, 0xff00_0012].map(|id| {
            let (tx, rx) = UnixDatagram::pair().unwrap();
            rx.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
            VSYNC_SEND_FDS.lock().unwrap().push((id, tx.as_raw_fd()));
            (id, tx, rx)
        });
        for _ in 0..8 {
            for (id, _, _) in &clients {
                send_requested_vsync_to(*id).unwrap();
            }
            for (_, _, rx) in &clients {
                let mut event = [0; DISPLAY_EVENT_SIZE];
                assert_eq!(rx.recv(&mut event).unwrap(), event.len());
                assert_eq!(&event[..4], &DISPLAY_EVENT_VSYNC.to_ne_bytes());
            }
        }
        let mut requests = VSYNC_REQUESTS.lock().unwrap();
        let mut fds = VSYNC_SEND_FDS.lock().unwrap();
        for (id, _, _) in &clients {
            assert_eq!(requests.remove(id).unwrap().pending, None);
            fds.retain(|(owner, _)| owner != id);
        }
    }

    #[test]
    fn request_after_deferred_vsync_schedules_another_event() {
        let mut request = VsyncRequest::default();
        assert_eq!(request.schedule(100, 10), VsyncDelivery::Now);
        request.complete(100);
        assert_eq!(request.schedule(104, 10), VsyncDelivery::At(110));
        assert_eq!(request.schedule(109, 10), VsyncDelivery::Pending);
        // A request made by the consumer of the deferred pulse belongs to
        // the next frame, even when it arrives in the same clock tick.
        request.complete(111);
        assert_eq!(request.schedule(111, 10), VsyncDelivery::At(121));
        request.complete(121);
        assert_eq!(request.schedule(150, 10), VsyncDelivery::Now);
    }

    #[test]
    fn android17_vsync_is_always_the_measured_224_byte_layout() {
        let time = 1_000_000_000i64;
        let event = vsync_event(time, 42);
        let word = |at| u32::from_ne_bytes(event[at..at + 4].try_into().unwrap());
        let long = |at| i64::from_ne_bytes(event[at..at + 8].try_into().unwrap());
        assert_eq!(event.len(), 224);
        assert_eq!(word(0), DISPLAY_EVENT_VSYNC);
        assert_eq!(long(8), 0); // display ID
        assert_eq!(long(16), time);
        assert_eq!(word(24), 42);
        assert_eq!(long(32), 16_666_666);
        assert_eq!(word(40), 0); // preferred timeline
        assert_eq!(word(44), 1); // timeline count, not the old timeline offset
        assert_eq!(word(48), 0); // numberQueuedBuffers
        assert_eq!(word(52), 0); // alignment
        assert_eq!(long(56), 42);
        assert_eq!(long(64), time + 16_666_666);
        assert_eq!(long(72), time + 16_666_666);
        assert!(event[80..].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn surface_composer_preserves_measured_api37_aidl_replies_for_both_aliases() {
        let data = service_request("android.gui.ISurfaceComposer", "");
        for alias in ["SurfaceFlinger", "SurfaceFlingerAIDL"] {
            let target = handle_for(alias);
            for (code, result) in [
                (2, "display_event_connection"),
                (3, "surface_composer_client"),
                (7, "display_token"),
            ] {
                assert!(reply_has_status(target, code));
                let reply = unsafe { make_reply(&transaction(target, code, &data), 1) };
                if code == 2 {
                    let handle = u32::from_ne_bytes(reply.parcel[12..16].try_into().unwrap());
                    assert_ne!(handle, handle_for("display_event_connection"));
                    assert!(is_display_event_connection(handle));
                } else {
                    assert_handle_reply(reply, result);
                }
            }
            let reply = unsafe { make_reply(&transaction(target, 6, &data), 1) };
            assert_eq!(reply.flags, 0);
            assert_eq!(reply.parcel.len(), 16);
            assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
            assert_eq!(&reply.parcel[4..8], &1i32.to_ne_bytes());
            assert_eq!(&reply.parcel[8..16], &0i64.to_ne_bytes());
            for (code, size) in [(12, 40), (13, 116), (34, 28), (69, 8)] {
                let reply = unsafe { make_reply(&transaction(target, code, &data), 1) };
                assert_eq!(reply.flags, 0);
                assert_eq!(reply.parcel.len(), size);
                assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
                assert!(reply.objects.is_empty());
                if code == 69 {
                    assert_eq!(&reply.parcel[4..8], &2i32.to_ne_bytes());
                } else {
                    assert_eq!(&reply.parcel[4..8], &1i32.to_ne_bytes()); // sized parcelable
                }
            }
        }
    }

    #[test]
    fn surface_composer_rejects_legacy_tokens_and_unknown_contracts() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let aidl = service_request("android.gui.ISurfaceComposer", "");
        let cpp = service_request("android.ui.ISurfaceComposer", "");
        let headerless = string16("android.gui.ISurfaceComposer");
        for alias in ["SurfaceFlinger", "SurfaceFlingerAIDL"] {
            let target = handle_for(alias);
            for code in [0, 2, 3, 4, 5, 6, 7, 9, 12, 13, 27, 34, 54, 55, 69] {
                assert_unknown_transaction(unsafe {
                    make_reply(&transaction(target, code, &cpp), 1)
                });
            }
            for code in [0, 4, 5, 8, 9, 27, 54, 55, 9999] {
                assert_unknown_transaction(unsafe {
                    make_reply(&transaction(target, code, &aidl), 1)
                });
            }
            for data in [&[][..], headerless.as_slice()] {
                assert_unknown_transaction(unsafe { make_reply(&transaction(target, 6, data), 1) });
            }
        }
        for name in ["surface_composer_client", "display_event_connection"] {
            assert_unknown_transaction(unsafe {
                make_reply(&transaction(handle_for(name), 9999, &[]), 1)
            });
        }
    }

    /// `getLatestVsyncEventData` (native-only AIDL code 4) answers the
    /// `VsyncEventData` wire layout measured in the shipped libgui.so:
    /// status, parcelable presence 1, preferred index 0, one frame timeline
    /// whose deadline/expected time are the next 60 Hz pulse on
    /// CLOCK_MONOTONIC. Unlike setVsyncRate/requestNextVsync it must not
    /// push a vsync event into the stolen channel.
    #[test]
    fn display_event_connection_answers_vsync_event_data_without_sending() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let target = handle_for("display_event_connection");
        let data = service_request("android.gui.IDisplayEventConnection", "");
        VSYNC_SEND_FDS.lock().unwrap().clear();
        let before = monotonic_ns();
        let reply = unsafe {
            make_reply(
                &transaction(target, IDEC_GET_LATEST_VSYNC_EVENT_DATA, &data),
                1,
            )
        };
        let after = monotonic_ns();
        assert_eq!(reply.flags, 0);
        assert!(reply.objects.is_empty());
        assert_eq!(reply.parcel.len(), 48);
        assert_eq!(&reply.parcel[0..4], &0u32.to_ne_bytes()); // AIDL status OK
        assert_eq!(&reply.parcel[4..8], &1u32.to_ne_bytes()); // parcelable presence
        assert_eq!(&reply.parcel[8..16], &0i64.to_ne_bytes()); // preferred index
        assert_eq!(&reply.parcel[16..20], &0u32.to_ne_bytes());
        assert_eq!(&reply.parcel[20..24], &1u32.to_ne_bytes()); // one timeline
        let vsync_id = i64::from_ne_bytes(reply.parcel[24..32].try_into().unwrap());
        let deadline = i64::from_ne_bytes(reply.parcel[32..40].try_into().unwrap());
        let expected = i64::from_ne_bytes(reply.parcel[40..48].try_into().unwrap());
        assert_eq!(vsync_id, 1);
        assert!(
            deadline >= before + VSYNC_FRAME_INTERVAL_NS
                && deadline <= after + VSYNC_FRAME_INTERVAL_NS
        );
        assert_eq!(deadline, expected);
        assert!(VSYNC_SEND_FDS.lock().unwrap().is_empty());
        // Codes outside the measured set still refuse instead of inventing a reply.
        for code in [0, 5, 6, 9999] {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, code, &data), 1) });
        }
    }

    /// The API-37 C++ `ISurfaceComposer` descriptor shares the SurfaceFlinger
    /// handle with the AIDL one. Its accepted tags answer with an empty body (the
    /// `status_t` travels in the reply header, not in a body status word), which
    /// is what a measured `libgui` caller expects for `SET_TRANSACTION_STATE`.
    #[test]
    fn cpp_surface_composer_accepts_its_own_tags_without_a_body_status() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let cpp = service_request("android.ui.ISurfaceComposer", "");
        for alias in ["SurfaceFlinger", "SurfaceFlingerAIDL"] {
            for code in [ISC_CPP_BOOT_FINISHED, ISC_CPP_SET_TRANSACTION_STATE] {
                let reply = unsafe { make_reply(&transaction(handle_for(alias), code, &cpp), 1) };
                assert_eq!(reply.flags, 0, "{alias} code={code}");
                assert!(reply.parcel.is_empty(), "{alias} code={code}");
                assert!(reply.objects.is_empty(), "{alias} code={code}");
            }
        }
    }

    #[test]
    fn surface_composer_client_keeps_the_api37_create_surface_parcelable() {
        let request = |parent| {
            let mut data = service_request("android.gui.ISurfaceComposerClient", "same name");
            data.extend_from_slice(&0x100u32.to_ne_bytes());
            if let Some(parent) = parent {
                push_flat_handle(&mut data, &mut Vec::new(), parent);
            } else {
                data.extend_from_slice(&BINDER_TYPE_BINDER.to_ne_bytes());
                data.extend_from_slice(&[0; 24]); // null parent + stability
            }
            data
        };
        let create = |data: &[u8]| unsafe {
            make_reply(&transaction(handle_for("surface_composer_client"), 1, data), 1)
        };
        let parent = u32_at(&create(&request(None)).parcel, 20).unwrap();
        let reply = create(&request(Some(parent)));
        let other = create(&request(Some(parent)));
        assert_eq!(reply.flags, 0);
        assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
        assert_eq!(&reply.parcel[4..8], &1i32.to_ne_bytes());
        assert_eq!(reply.objects, [12]); // Status, presence, self-size, then binder
        assert_eq!(&reply.parcel[12..16], &BINDER_TYPE_HANDLE.to_ne_bytes());
        let id = u32_at(&reply.parcel, 20).unwrap();
        assert_ne!(id, parent);
        assert_ne!(Some(id), u32_at(&other.parcel, 20));
        assert_eq!(u32_at(&reply.parcel, 40), Some(id));
        assert_eq!(surface_control::lookup(id).unwrap().parent, Some(parent));
    }

    /// Build the parcel shape `writeInterfaceToken` + `writeString(name)`
    /// produces: three header words, the descriptor, then the name.
    fn service_request(descriptor: &str, name: &str) -> Vec<u8> {
        fn string16(out: &mut Vec<u8>, s: &str) {
            out.extend_from_slice(&(s.len() as u32).to_ne_bytes());
            for c in s.encode_utf16() {
                out.extend_from_slice(&c.to_ne_bytes());
            }
            out.extend_from_slice(&[0, 0]);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        let mut p = Vec::new();
        p.extend_from_slice(&0x8000_0000u32.to_ne_bytes()); // strict mode
        p.extend_from_slice(&u32::MAX.to_ne_bytes()); // work source uid
        p.extend_from_slice(&0x5359_5354u32.to_ne_bytes()); // token magic
        string16(&mut p, descriptor);
        string16(&mut p, name);
        p
    }

    #[test]
    fn finds_the_service_name_at_the_end_of_a_request() {
        let parcel = service_request("android.os.IServiceManager", "activity");
        assert_eq!(last_string16(&parcel).as_deref(), Some("activity"));
        let parcel = service_request("android.os.IServiceManager", "package");
        assert_eq!(last_string16(&parcel).as_deref(), Some("package"));
    }

    fn write_string16(out: &mut Vec<u8>, value: Option<&str>) {
        match value {
            None => out.extend_from_slice(&u32::MAX.to_ne_bytes()),
            Some(value) => {
                out.extend_from_slice(&(value.len() as u32).to_ne_bytes());
                for unit in value.encode_utf16() {
                    out.extend_from_slice(&unit.to_ne_bytes());
                }
                out.extend_from_slice(&[0, 0]);
                while out.len() % 4 != 0 {
                    out.push(0);
                }
            }
        }
    }

    fn write_string8(out: &mut Vec<u8>, value: Option<&str>) {
        match value {
            None => out.extend_from_slice(&u32::MAX.to_ne_bytes()),
            Some(value) => {
                out.extend_from_slice(&(value.len() as u32).to_ne_bytes());
                out.extend_from_slice(value.as_bytes());
                out.push(0);
                while out.len() % 4 != 0 {
                    out.push(0);
                }
            }
        }
    }

    fn api37_intent(action: Option<&str>, package: &str, class: &str) -> Vec<u8> {
        let mut intent = Vec::new();
        write_string8(&mut intent, action);
        intent.extend_from_slice(&0u32.to_ne_bytes()); // null Uri type id
        write_string8(&mut intent, None); // type
        write_string8(&mut intent, None); // identifier
        intent.extend_from_slice(&0u32.to_ne_bytes()); // flags
        intent.extend_from_slice(&0u32.to_ne_bytes()); // extended flags
        write_string8(&mut intent, None); // package
        write_string16(&mut intent, Some(package));
        write_string16(&mut intent, Some(class));
        intent
    }

    #[test]
    fn package_service_query_uses_the_action_and_explicit_package() {
        let mut data = vec![0; 8];
        data.extend_from_slice(b"TSYS");
        write_string16(&mut data, Some("android.content.pm.IPackageManager"));
        data.extend_from_slice(&1u32.to_ne_bytes()); // typed Intent
        let action = "androidx.media3.session.MediaSessionService";
        write_string8(&mut data, Some(action));
        let uri = data.len();
        data.extend_from_slice(&0u32.to_ne_bytes());
        write_string8(&mut data, None); // MIME type
        write_string8(&mut data, None); // identifier
        data.extend_from_slice(&[0; 8]); // flags, extended flags
        write_string8(&mut data, Some("com.example.app"));
        write_string16(&mut data, None); // component
        let categories = data.len() + 4;
        data.extend_from_slice(&[0; 16]); // source bounds, categories, selector, clip data
        data.extend_from_slice(&(-2i32).to_ne_bytes()); // content user hint
        data.extend_from_slice(&(-1i32).to_ne_bytes()); // no extras
        write_string16(&mut data, None); // resolvedType
        let flags = data.len();
        data.extend_from_slice(&128u64.to_ne_bytes());
        data.extend_from_slice(&0u32.to_ne_bytes()); // user id
        assert_eq!(service_query(&data), Some(("com.example.app".into(), action.into())));
        for (at, value) in [(uri, 1u32), (categories, 1), (flags, 0x10000)] {
            let mut other = data.clone();
            other[at..at + 4].copy_from_slice(&value.to_ne_bytes());
            assert_eq!(service_query(&other), None);
        }
        assert_eq!(service_query(&data[..flags]), None);
    }

    #[test]
    fn all_files_access_is_denied_without_changing_other_ops_or_permissions() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _config = reset_table(&ALL_FILES_ACCESS, None);
        assert!(!__pengudroid_binder_set_all_files_access_transactions(
            92, 0, 23, 55, 54, 18, 264
        ));
        assert!(__pengudroid_binder_set_all_files_access_transactions(
            92, 1, 23, 55, 54, 18, 264
        ));
        let appops = handle_for("appops");
        let activity = handle_for("activity");
        let mut op = aidl_interface_token("com.android.internal.app.IAppOpsService");
        let op_at = op.len();
        op.extend_from_slice(&92u32.to_ne_bytes());
        op.extend_from_slice(&10000u32.to_ne_bytes());
        write_string16(&mut op, Some("com.example.app"));
        write_string16(&mut op, None);
        op.extend_from_slice(&0u32.to_ne_bytes());
        for code in [1, 23, 55, 54] {
            let reply = unsafe { make_reply(&transaction(appops, code, &op), 1) };
            assert_eq!(reply.parcel, [0i32, 1].map(i32::to_ne_bytes).concat());
        }
        assert!(unsafe { all_files_access_reply(&transaction(activity, 55, &op)) }.is_none());
        assert!(unsafe { all_files_access_reply(&transaction(appops, 55, &op[..op_at])) }.is_none());
        op[op_at..op_at + 4].copy_from_slice(&59u32.to_ne_bytes());
        assert!(unsafe { all_files_access_reply(&transaction(appops, 55, &op)) }.is_none());
        let permission = |name| {
            let mut data = aidl_interface_token("android.app.IActivityManager");
            write_string16(&mut data, Some(name));
            data.extend_from_slice(&[0; 12]);
            data
        };
        let access = permission("android.permission.MANAGE_EXTERNAL_STORAGE");
        for code in [18, 264] {
            let reply = unsafe { make_reply(&transaction(activity, code, &access), 1) };
            assert_eq!(reply.parcel, [0i32, -1].map(i32::to_ne_bytes).concat());
        }
        let photos = permission("android.permission.READ_MEDIA_IMAGES");
        assert!(unsafe { all_files_access_reply(&transaction(activity, 264, &photos)) }.is_none());
    }

    fn service_parcel(bind: bool, pkg: &str, cls: &str) -> (Vec<u8>, usize) {
        let mut data = vec![0; 8];
        data.extend_from_slice(b"TSYS");
        write_string16(&mut data, Some("android.app.IActivityManager"));
        for i in 0..if bind { 2 } else { 1 } {
            data.extend_from_slice(&BINDER_TYPE_BINDER.to_ne_bytes());
            data.extend_from_slice(&[0; 20]);
            data.extend_from_slice(&(if i == 0 { 0xcu32 } else { 0u32 }).to_ne_bytes());
        }
        data.extend_from_slice(&1u32.to_ne_bytes());
        let at = data.len();
        data.extend_from_slice(&api37_intent(Some("session"), pkg, cls));
        (data, at)
    }

    #[test]
    fn service_requests_keep_their_own_connection_across_threads_and_rebinds() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let package = "com.example.app";
        let names = ["com.example.Messages", "com.example.Database"];
        let _host = reset_table(&HOSTED_PACKAGE, Some(package.into()));
        let entries = names.map(|class| {
            (class.into(), PackageServiceEntry { bytes: Vec::new(), isolated_process: false })
        });
        let _services = reset_table(&SERVICE_ENTRIES, (1, entries.into()));
        let _codes = reset_table(&APPLICATION_TRANSACTION_CODES, [101, 203, 307, 409, 503]);
        let _queue = reset_table(&SERVICE_REQUESTS, Vec::new());
        let activity = handle_for("activity");
        let swap = |route| {
            __pengudroid_binder_swap_service_route(std::ptr::null_mut(), std::ptr::null_mut(), route)
        };
        let send = |code, bytes: &[u8]| unsafe {
            make_reply(&transaction(activity, code, bytes), 1).parcel
        };
        let (first, _) = service_parcel(true, package, names[0]);
        let (second, _) = service_parcel(true, package, names[1]);
        let (start, _) = service_parcel(false, package, names[0]);
        let success = [0i32.to_ne_bytes(), 1i32.to_ne_bytes()].concat();
        // An unscoped transaction must never be broadcast to all clients.
        assert_eq!(send(409, &first), [0; 8]);
        assert_eq!(swap(71), 0);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert_eq!(swap(72), 0);
                assert_eq!(send(503, &second), success);
                assert_eq!(swap(0), 0);
            });
        });
        // A nested bind must restore its caller; startService has no connection.
        let previous = swap(73);
        assert_eq!(previous, 71);
        assert_eq!(send(409, &first), success);
        assert_eq!(swap(previous), 0);
        send(307, &start);
        assert_eq!(send(503, &first), success);
        assert_eq!(send(503, &first), [0; 8]);
        let mut too_large = second.clone();
        too_large.resize(SERVICE_RECORD_CAP, 0);
        assert_eq!(swap(74), 0);
        assert_eq!(send(409, &too_large), [0; 8]);
        assert_eq!(swap(0), 0);

        let mut buf = [0u8; SERVICE_RECORD_CAP];
        let mut len = 0;
        for (route, class) in [(72, names[1]), (73, names[0]), (0, names[0]), (71, names[0])] {
            let rc = unsafe {
                __pengudroid_binder_take_service_request_v2(buf.as_mut_ptr(), buf.len(), &mut len)
            };
            assert_eq!(rc, 0);
            assert_eq!(i32::from_ne_bytes(buf[..4].try_into().unwrap()), route);
            let at = 20 + package.len();
            assert_eq!(&buf[at..at + class.len()], class.as_bytes());
        }
        assert!(SERVICE_REQUESTS.lock().unwrap().is_empty());
    }

    #[test]
    fn hosted_services_must_be_declared_and_must_not_require_isolation() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let package = "com.example.app";
        let class = "org.example.player.SessionService";
        let isolated = "com.example.app.IsolatedService";
        let _host = reset_table(&HOSTED_PACKAGE, Some(package.into()));
        let entries = [(class, false), (isolated, true)].map(|(name, isolated_process)| {
            (name.into(), PackageServiceEntry { bytes: Vec::new(), isolated_process })
        });
        let _services = reset_table(&SERVICE_ENTRIES, (1, entries.into()));
        for bind in [false, true] {
            let (data, at) = service_parcel(bind, package, class);
            assert_eq!(service_component(&data, bind), Some((package.into(), class.into(), at)));
            assert!(service_component(&service_parcel(bind, "com.other.app", class).0, bind).is_none());
            assert!(service_component(&service_parcel(bind, package, "com.example.app.Undeclared").0, bind).is_none());
            assert!(service_component(&service_parcel(bind, package, isolated).0, bind).is_none());
        }

        let _codes = reset_table(&APPLICATION_TRANSACTION_CODES, [101, 203, 307, 409, 503]);
        let _queue = reset_table(&SERVICE_REQUESTS, Vec::new());
        for (code, bind) in [(307, false), (409, true), (503, true)] {
            let (data, _) = service_parcel(bind, package, isolated);
            let reply = unsafe { make_reply(&transaction(handle_for("activity"), code, &data), 1) };
            // No exception, followed by null ComponentName (start) or zero (bind).
            assert_eq!(reply.parcel.as_slice(), &[0u8; 8]);
        }
        assert!(SERVICE_REQUESTS.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    }

    fn api37_start_activity(package: &str, class: &str) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(&0x8000_0000u32.to_ne_bytes()); // strict mode
        data.extend_from_slice(&u32::MAX.to_ne_bytes()); // work source uid
        data.extend_from_slice(b"TSYS");
        write_string16(&mut data, Some("android.app.IActivityTaskManager"));
        // `IApplicationThread caller`: flat_binder_object + stability.
        data.extend_from_slice(&BINDER_TYPE_BINDER.to_ne_bytes());
        data.extend_from_slice(&0x7fu32.to_ne_bytes());
        data.extend_from_slice(&0x1234u64.to_ne_bytes());
        data.extend_from_slice(&0x5678u64.to_ne_bytes());
        data.extend_from_slice(&0xcu32.to_ne_bytes());
        write_string16(&mut data, Some("org.schabi.newpipe")); // callingPackage
        write_string16(&mut data, None); // callingFeatureId
        data.extend_from_slice(&1u32.to_ne_bytes()); // typed Intent present
        data.extend_from_slice(&api37_intent(None, package, class));
        data
    }

    #[test]
    fn api37_activity_intent_is_located_after_the_calling_package() {
        let data = api37_start_activity("org.schabi.newpipe", "org.schabi.newpipe.PlayerActivity");
        let (offset, package, class) = activity_intent(&data).expect("activity Intent not located");
        assert_eq!(package, "org.schabi.newpipe");
        assert_eq!(class, "org.schabi.newpipe.PlayerActivity");
        assert_eq!(
            intent_component_at(&data, offset),
            Some((
                "org.schabi.newpipe".to_string(),
                "org.schabi.newpipe.PlayerActivity".to_string(),
                offset + 28,
            ))
        );
    }

    #[test]
    fn api37_activity_intent_requires_header_and_typed_object_presence() {
        let data = api37_start_activity("org.schabi.newpipe", "org.schabi.newpipe.PlayerActivity");
        let (intent, _, _) = activity_intent(&data).expect("API-37 activity Intent");
        let mut missing_magic = data.clone();
        missing_magic.drain(8..12);
        assert!(activity_intent(&missing_magic).is_none());
        for presence in [0u32, 2, u32::MAX] {
            let mut invalid = data.clone();
            invalid[intent - 4..intent].copy_from_slice(&presence.to_ne_bytes());
            assert!(activity_intent(&invalid).is_none(), "presence={presence}");
        }
    }

    #[test]
    fn api37_web_views_are_implicit_browser_intents() {
        let make = |action, uri_kind: u32, uri, mime, flags: u32, package, component,
                    category: Option<&str>, selector: u32| {
            let mut data = api37_start_activity("unused", "unused.Activity");
            let at = start_activity_intent_at(&data).unwrap();
            data.truncate(at);
            write_string8(&mut data, Some(action));
            data.extend_from_slice(&uri_kind.to_ne_bytes());
            write_string8(&mut data, Some(uri));
            write_string8(&mut data, mime);
            write_string8(&mut data, None); // identifier
            data.extend_from_slice(&flags.to_ne_bytes());
            data.extend_from_slice(&0u32.to_ne_bytes()); // extended flags
            write_string8(&mut data, package);
            write_string16(&mut data, component);
            if component.is_some() {
                write_string16(&mut data, Some("test.Activity"));
            }
            data.extend_from_slice(&0u32.to_ne_bytes()); // source bounds
            data.extend_from_slice(&u32::from(category.is_some()).to_ne_bytes());
            if let Some(category) = category {
                write_string8(&mut data, Some(category));
            }
            data.extend_from_slice(&selector.to_ne_bytes());
            (data, at)
        };
        let view = "android.intent.action.VIEW";
        let browsable = Some("android.intent.category.BROWSABLE");
        let url = "https://example.org/путь?a=%2F&b=1#test";
        for kind in [1, 3] {
            let (data, at) = make(view, kind, url, None, 0, None, None, browsable, 0);
            assert_eq!(activity_intent(&data), None);
            assert_eq!(web_view_intent(&data, at), Some(url));
            assert_eq!(web_view_intent(&data[..data.len() - 1], at), None);
        }
        for (data, at) in [
            make(view, 1, "content://example.org/page", None, 0, None, None, None, 0),
            make(view, 1, url, Some("application/pdf"), 0, None, None, None, 0),
            make(view, 1, url, None, 0x400, None, None, None, 0),
            make(view, 1, url, None, 0, Some("test"), None, None, 0),
            make(view, 1, url, None, 0, None, Some("test"), None, 0),
            make(view, 1, url, None, 0, None, None, Some("test.category"), 0),
            make(view, 1, url, None, 0, None, None, browsable, 1),
            make("android.intent.action.SEND", 1, url, None, 0, None, None, None, 0),
        ] {
            assert_eq!(web_view_intent(&data, at), None);
        }
    }

    #[test]
    fn string8_length_divisible_by_four_keeps_the_intent_aligned() {
        // Eight-byte action: `writeString8` advances by the padded length of
        // `len + 1`, which the old `align(len)` rule got wrong by four bytes.
        let intent = api37_intent(
            Some("abcdefgh"),
            "org.schabi.newpipe",
            "org.schabi.newpipe.MainActivity",
        );
        let component = intent_component_at(&intent, 0).expect("component");
        assert_eq!(component.0, "org.schabi.newpipe");
        assert_eq!(component.2, 40);
        assert_eq!(component.1, "org.schabi.newpipe.MainActivity");
    }

    #[test]
    fn start_activity_is_admitted_only_for_the_hosted_package() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _queue = reset_table(&ACTIVITY_REQUESTS, Vec::new());
        let _codes = reset_table(&ACTIVITY_LIFECYCLE_CODES, [1, 2, 3, 4]);
        let _results = reset_table(&ACTIVITY_START_RESULTS, Some([0, -101, -102, -103]));
        let _package = reset_table(&HOSTED_PACKAGE, Some("org.schabi.newpipe".to_string()));
        let _activities = reset_table(
            &HOSTED_ACTIVITIES,
            ["org.schabi.newpipe.PlayerActivity".to_string()]
                .into_iter()
                .collect(),
        );
        let target = handle_for("activity_task");

        let accepted =
            api37_start_activity("org.schabi.newpipe", "org.schabi.newpipe.PlayerActivity");
        let reply = unsafe { make_reply(&transaction(target, 1, &accepted), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(&reply.parcel[..8], &[0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(ACTIVITY_REQUESTS.lock().unwrap().len(), 1);

        let rejected = api37_start_activity("com.example.other", "com.example.other.Activity");
        let reply = unsafe { make_reply(&transaction(target, 1, &rejected), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(&reply.parcel[4..8], &(-102i32).to_ne_bytes());
        let undeclared = api37_start_activity("org.schabi.newpipe", "org.schabi.newpipe.Missing");
        let reply = unsafe { make_reply(&transaction(target, 1, &undeclared), 1) };
        assert_eq!(&reply.parcel[4..8], &(-102i32).to_ne_bytes());
        assert_eq!(ACTIVITY_REQUESTS.lock().unwrap().len(), 1);
        let reply = unsafe { make_reply(&transaction(target, 1, &[]), 1) };
        assert_eq!(&reply.parcel[4..8], &(-101i32).to_ne_bytes());

        for _ in 1..ACTIVITY_REQUEST_QUEUE_CAP {
            assert!(note_activity_start(
                "org.schabi.newpipe",
                "org.schabi.newpipe.PlayerActivity",
                &accepted,
                4,
                &[],
            ));
        }
        let reply = unsafe { make_reply(&transaction(target, 1, &accepted), 1) };
        assert_eq!(&reply.parcel[4..8], &(-103i32).to_ne_bytes());
        assert!(__pengudroid_binder_take_activity_wakeup());
        assert!(!__pengudroid_binder_take_activity_wakeup());
        let mut out = [0u8; 1];
        let mut len = 0;
        assert_eq!(
            unsafe {
                __pengudroid_binder_take_activity_request(out.as_mut_ptr(), out.len(), &mut len)
            },
            -1
        );
        assert_eq!(
            ACTIVITY_REQUESTS.lock().unwrap().len(),
            ACTIVITY_REQUEST_QUEUE_CAP
        );
    }

    #[test]
    fn file_picker_keeps_the_callers_request_code_and_fragment() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _tokens = reset_table(&ACTIVITY_TOKENS, [(ActivityToken::Local(7, 9), 23)].into_iter().collect());
        let mut data = api37_start_activity("org.schabi.newpipe", "org.schabi.newpipe.PlayerActivity");
        let at = start_activity_intent_at(&data).unwrap();
        data.truncate(at);
        write_string8(&mut data, Some("android.intent.action.GET_CONTENT"));
        data.extend_from_slice(&0u32.to_ne_bytes()); // null data URI
        write_string8(&mut data, Some("image/*"));
        let binder = data.len() as u64;
        data.extend_from_slice(&BINDER_TYPE_BINDER.to_ne_bytes());
        data.extend_from_slice(&0x7fu32.to_ne_bytes());
        data.extend_from_slice(&7u64.to_ne_bytes());
        data.extend_from_slice(&9u64.to_ne_bytes());
        data.extend_from_slice(&0xcu32.to_ne_bytes());
        write_string16(&mut data, Some("fragment:picker"));
        data.extend_from_slice(&4242i32.to_ne_bytes());
        assert!(file_pick_intent(&data, at, &[]).is_none());
        let request = file_pick_intent(&data, at, &[binder]).unwrap();
        assert_eq!(request.activity_token, 23);
        assert_eq!(request.request_code, 4242);
        assert_eq!(request.result_who.as_deref(), Some("fragment:picker"));
        assert_eq!(request.mime, "image/*");
    }

    #[test]
    fn task_manager_proxy_identifies_finish_and_file_picker_until_release() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _tokens = reset_table(&ACTIVITY_TOKENS, Default::default());
        let host = handle_for("pengudroid.activity_host");
        let allocate = |id: u64| {
            let mut request = aidl_interface_token(ACTIVITY_HOST_DESCRIPTOR);
            request.extend(id.to_ne_bytes());
            unsafe { make_reply(&transaction(host, 2, &request), 1) }
        };
        let a = allocate(11);
        let b = allocate(12);
        assert_eq!(a.objects, [4]);
        assert_eq!(u32_at(&a.parcel, 4), Some(BINDER_TYPE_HANDLE));
        assert_ne!(u32_at(&a.parcel, 12), u32_at(&b.parcel, 12));
        assert!(allocate(11).objects.is_empty());

        let descriptor = "android.app.IActivityClientController";
        let mut finish = aidl_interface_token(descriptor);
        finish.extend_from_slice(&a.parcel[4..]);
        finish.extend([0; 12]); // result code, no result Intent, ordinary finish
        assert_eq!(activity_finish_token(&finish, descriptor), Some((11, 0, 0)));
        let mut picker = b.parcel;
        write_string16(&mut picker, None);
        picker.extend(42i32.to_ne_bytes());
        assert_eq!(activity_result_caller(&picker, 0, &[4]), Some((12, 42, None)));
        __pengudroid_binder_forget_activity_token(11);
        assert_eq!(activity_finish_token(&finish, descriptor), None);
        assert_eq!(activity_result_caller(&picker, 0, &[4]), Some((12, 42, None)));
    }

    #[test]
    fn activity_finish_with_result_intent_preserves_code_and_rejects_task_removal() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _tokens = reset_table(&ACTIVITY_TOKENS, [(ActivityToken::Remote(42), 7)].into());
        let descriptor = "android.app.IActivityClientController";
        let mut data = aidl_interface_token(descriptor);
        push_flat_handle(&mut data, &mut Vec::new(), 42);
        data.extend((-1i32).to_ne_bytes()); // RESULT_OK
        data.extend(1u32.to_ne_bytes());
        let at = data.len();
        data.extend(api37_intent(None, "test.app", "test.app.Result"));
        data.extend(0u32.to_ne_bytes());
        assert_eq!(activity_finish_token(&data, descriptor), Some((7, -1, at)));
        let task = data.len() - 4;
        data[task..].copy_from_slice(&1u32.to_ne_bytes());
        assert!(activity_finish_token(&data, descriptor).is_none());
    }

    #[test]
    fn back_keeps_only_the_launcher_root_and_allows_explicit_finish() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _tokens = reset_table(
            &ACTIVITY_TOKENS,
            [(ActivityToken::Remote(42), 7), (ActivityToken::Remote(43), 9)].into(),
        );
        let descriptor = "android.app.IActivityClientController";
        let back = |handle| {
            let mut data = aidl_interface_token(descriptor);
            let mut offsets = Vec::new();
            push_flat_handle(&mut data, &mut offsets, handle);
            offsets.push(data.len() as u64);
            data.extend(BINDER_TYPE_BINDER.to_ne_bytes());
            data.extend(0x7fu32.to_ne_bytes());
            data.extend(71u64.to_ne_bytes());
            data.extend(91u64.to_ne_bytes());
            data.extend(BINDER_STABILITY_SYSTEM.to_ne_bytes());
            back_callback(&data, &offsets, 19)
        };
        assert!(back(42).is_some());
        __pengudroid_binder_keep_launcher_on_back(7);
        assert!(back(42).is_none());
        assert!(back(43).is_some());
        let mut finish = aidl_interface_token(descriptor);
        push_flat_handle(&mut finish, &mut Vec::new(), 42);
        finish.extend([0; 12]);
        assert_eq!(activity_finish_token(&finish, descriptor), Some((7, 0, 0)));
        __pengudroid_binder_forget_activity_token(7);
        assert_eq!(KEEP_ON_BACK.load(Ordering::Acquire), 0);
        assert!(back(43).is_some());
    }

    #[test]
    fn back_calls_only_the_registered_activity_callback_before_completion() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _codes = reset_table(&ACTIVITY_BACK_CODES, Some((81, 19)));
        let _tokens = reset_table(&ACTIVITY_TOKENS, [(ActivityToken::Remote(42), 7)].into());
        let mut mapping = [0u64; 64];
        let _restore = reset_table(
            &TRANSFER,
            TransferArea::new(mapping.as_mut_ptr() as usize, std::mem::size_of_val(&mapping)),
        );
        let mut data = aidl_interface_token("android.app.IActivityClientController");
        let mut offsets = Vec::new();
        push_flat_handle(&mut data, &mut offsets, 42);
        offsets.push(data.len() as u64);
        data.extend(BINDER_TYPE_BINDER.to_ne_bytes());
        data.extend(0x7fu32.to_ne_bytes());
        data.extend(71u64.to_ne_bytes());
        data.extend(91u64.to_ne_bytes());
        data.extend(BINDER_STABILITY_SYSTEM.to_ne_bytes());
        assert!(back_callback(&data, &offsets[..1], 19).is_none());
        assert!(back_callback(&data, &[offsets[0], offsets[1] + 4], 19).is_none());
        let mut tr = transaction(handle_for("activity_client_controller"), 81, &data);
        tr.flags = TF_ONE_WAY;
        tr.offsets_ptr = offsets.as_ptr() as u64;
        tr.offsets_size = 16;
        let mut write = BC_TRANSACTION.to_ne_bytes().to_vec();
        push_transaction(&mut write, &tr);
        let mut read = [0u8; 128];
        let mut wr = WriteRead {
            write_size: write.len() as u64,
            write_buffer: write.as_ptr() as u64,
            read_size: read.len() as u64,
            read_buffer: read.as_mut_ptr() as u64,
            ..WriteRead::default()
        };
        wr.read_size = 4; // Room for completion alone must not drop the callback.
        assert_eq!(unsafe { handle_write_read(&mut wr) }, -1);
        assert!(TRANSFER.lock().unwrap().live.is_empty());
        wr.write_consumed = 0;
        wr.read_size = read.len() as u64;
        assert_eq!(unsafe { handle_write_read(&mut wr) }, 0);
        let end = 4 + std::mem::size_of::<TransactionData>();
        assert_eq!(wr.read_consumed as usize, end + 4);
        assert_eq!(u32_at(&read, 0), Some(BR_TRANSACTION));
        assert_eq!(u32_at(&read, end), Some(BR_TRANSACTION_COMPLETE));
        let callback = unsafe { transaction_at(wr.read_buffer, 4) };
        assert_eq!((callback.target_handle, callback.cookie), (71, 91));
        assert_eq!((callback.code, callback.flags), (19, TF_ONE_WAY));
        let body = unsafe {
            std::slice::from_raw_parts(callback.data_ptr as *const u8, callback.data_size as usize)
        };
        assert_eq!(body, aidl_interface_token("android.app.IRequestFinishCallback"));
        __pengudroid_binder_forget_activity_token(7);
        assert!(back_callback(&data, &offsets, 19).is_none());
    }

    #[test]
    fn activity_finish_resolves_the_requested_token_not_the_top_activity() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _tokens = reset_table(
            &ACTIVITY_TOKENS,
            [(ActivityToken::Local(0x1234, 0x5678), 1), (ActivityToken::Local(0x2345, 0x6789), 2)]
                .into_iter()
                .collect(),
        );
        let _queue = reset_table(&ACTIVITY_REQUESTS, Vec::new());
        let descriptor = "android.app.IActivityClientController";
        let data = |weak: u64, cookie: u64| {
            let mut out = service_request(descriptor, "");
            out.truncate(out.len() - 8); // omit service_request's extra empty String16
            out.extend_from_slice(&BINDER_TYPE_BINDER.to_ne_bytes());
            out.extend_from_slice(&0x7fu32.to_ne_bytes());
            out.extend_from_slice(&weak.to_ne_bytes());
            out.extend_from_slice(&cookie.to_ne_bytes());
            out.extend_from_slice(&0xcu32.to_ne_bytes());
            out.extend_from_slice(&0i32.to_ne_bytes()); // result code
            out.extend_from_slice(&0i32.to_ne_bytes()); // null typed Intent
            out.extend_from_slice(&0i32.to_ne_bytes()); // no task-wide finish
            out
        };
        assert_eq!(
            activity_finish_token(&data(0x1234, 0x5678), descriptor),
            Some((1, 0, 0))
        );
        assert_eq!(
            activity_finish_token(&data(0x2345, 0x6789), descriptor),
            Some((2, 0, 0))
        );
        assert_eq!(
            activity_finish_token(&data(0x1234, 0x6789), descriptor),
            None
        );
        __pengudroid_binder_forget_activity_token(1);
        assert_eq!(
            activity_finish_token(&data(0x1234, 0x5678), descriptor),
            None
        );
        assert_eq!(ACTIVITY_TOKENS.lock().unwrap().len(), 1);
    }

    #[test]
    fn service_manager_requires_all_four_installed_stub_codes() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&SERVICE_MANAGER_CODES, [0; 4]);
        let data = service_request("android.os.IServiceManager", "activity");
        for code in [0, 1, 2, 101, 203, 307, 409] {
            assert_eq!(service_manager_shape([0; 4], code), None);
            assert_unknown_transaction(unsafe { make_reply(&transaction(0, code, &data), 1) });
        }
        assert_eq!(service_manager_shape([101, 203, 0, 0], 101), None);
        assert_eq!(service_manager_shape([101, 203, 307, 409], 0), None);

        // Synthetic, deliberately remapped codes, not API-37 wire-number claims.
        let codes = [101, 203, 307, 409];
        assert!(__pengudroid_binder_set_service_manager_codes(
            codes[0], codes[1], codes[2], codes[3]
        ));
        for i in 0..4 {
            for invalid in [0, 0x00ff_fffe, 0x00ff_ffff, 0x0100_0000] {
                let mut bad = codes;
                bad[i] = invalid;
                assert!(!__pengudroid_binder_set_service_manager_codes(
                    bad[0], bad[1], bad[2], bad[3]
                ));
            }
            for j in 0..i {
                let mut bad = codes;
                bad[i] = bad[j];
                assert!(!__pengudroid_binder_set_service_manager_codes(
                    bad[0], bad[1], bad[2], bad[3]
                ));
            }
        }
        assert!(!__pengudroid_binder_set_service_manager_codes(
            101, 203, 0, 0
        ));
        assert_eq!(*SERVICE_MANAGER_CODES.lock().unwrap(), codes);
        for (i, code) in codes.into_iter().enumerate() {
            let metadata = i >= 2;
            assert_eq!(service_manager_shape(codes, code), Some(metadata));
            let reply = unsafe { make_reply(&transaction(0, code, &data), 1) };
            assert_eq!(reply.flags, 0);
            assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
            let object_at = if metadata { 20 } else { 4 };
            assert_eq!(reply.objects, [object_at as u64]);
            assert_eq!(
                &reply.parcel[object_at..object_at + 4],
                &BINDER_TYPE_HANDLE.to_ne_bytes()
            );
        }
        for code in [0, 1, 2, 9999] {
            assert_unknown_transaction(unsafe { make_reply(&transaction(0, code, &data), 1) });
        }
    }

    #[test]
    fn absent_autofill_does_not_advertise_a_binder_that_never_calls_back() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&SERVICE_MANAGER_CODES, [0; 4]);
        assert!(__pengudroid_binder_set_service_manager_codes(
            101, 203, 307, 409
        ));
        let data = service_request("android.os.IServiceManager", "autofill");
        let reply = unsafe { make_reply(&transaction(0, 101, &data), 1) };
        assert_eq!(reply.flags, 0);
        assert!(reply.objects.is_empty());
        assert_eq!(&reply.parcel[4..8], &BINDER_TYPE_BINDER.to_ne_bytes());
        assert_eq!(&reply.parcel[12..28], &[0u8; 16]);
    }

    #[test]
    fn handles_are_stable_per_name() {
        let a = handle_for("activity");
        let b = handle_for("activity");
        assert_eq!(a, b);
        assert!(a >= 1);
    }

    /// `Binder.onTransact` answers the interface-descriptor transaction before
    /// any method dispatch. A caller that probes a hosted interface must get the
    /// descriptor, not a transport rejection (measured as
    /// `UNKNOWN_TRANSACTION ... code=1598968902` against `SurfaceFlingerAIDL`).
    #[test]
    fn interface_descriptor_transaction_names_each_hosted_interface() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for (name, descriptor) in [
            ("SurfaceFlinger", "android.gui.ISurfaceComposer"),
            ("SurfaceFlingerAIDL", "android.gui.ISurfaceComposer"),
            (
                "surface_composer_client",
                "android.gui.ISurfaceComposerClient",
            ),
            (
                "display_event_connection",
                "android.gui.IDisplayEventConnection",
            ),
        ] {
            let reply = unsafe {
                make_reply(
                    &transaction(handle_for(name), IBINDER_INTERFACE_TRANSACTION, &[]),
                    1,
                )
            };
            assert_eq!(reply.flags, 0, "{name}");
            assert!(reply.objects.is_empty(), "{name}");
            // No status word: the descriptor is the whole reply.
            assert_eq!(reply.parcel, string16(descriptor), "{name}");
        }
        // A handle this broker does not host is not given an invented identity.
        assert_eq!(hosted_interface_descriptor(handle_for("netstats")), None);
    }

    #[test]
    fn package_installer_exposes_empty_sessions_without_install_support() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&PACKAGE_INSTALLER_CODES, None);
        let manager = handle_for("package");
        let installer = handle_for(PACKAGE_INSTALLER);
        let call = |target, code| unsafe { make_reply(&transaction(target, code, &[]), 1) };
        let set = __pengudroid_binder_set_package_installer_transactions;

        assert_unknown_transaction(call(installer, 503));
        // The same code can denote different methods on the two interfaces.
        assert!(set(503, 503, 507, 509, 511, 513, 515));
        assert!(!set(0, 503, 507, 509, 511, 513, 515));
        assert!(!set(504, 503, 507, 509, 511, 513, 513));
        assert_handle_reply(call(manager, 503), PACKAGE_INSTALLER);
        assert!(call(manager, 507).objects.is_empty());
        assert_eq!(
            call(installer, IBINDER_INTERFACE_TRANSACTION).parcel,
            string16("android.content.pm.IPackageInstaller")
        );
        for code in [503, 507, 509] {
            let reply = call(installer, code);
            assert!(reply.objects.is_empty());
            assert_eq!(
                &reply.parcel[..12],
                [0u32, 1, 0].map(u32::to_ne_bytes).concat()
            );
        }
        assert_eq!(call(installer, 511).parcel, [0; 8]); // null SessionInfo
        for code in [513, 515] {
            assert_eq!(&call(installer, code).parcel[..4], &[0; 4]);
        }
        assert_eq!(&call(installer, 1).parcel[..4], &(-7i32).to_ne_bytes());
    }

    #[test]
    fn user_unlock_queries_require_installed_codes_and_never_alias_code_71() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&USER_TRANSACTION_CODES, None);
        let target = handle_for("user");
        let codes = [403, 907]; // synthetic remapping, not framework wire numbers
        for code in [0, 71, 79, codes[0], codes[1], 9999] {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, code, &[]), 1) });
        }
        assert_required_transaction_table(
            &USER_TRANSACTION_CODES,
            __pengudroid_binder_set_user_transactions,
            codes,
        );
        for code in codes {
            let reply = unsafe { make_reply(&transaction(target, code, &[]), 1) };
            assert_eq!(reply.flags, 0);
            assert_eq!(
                reply.parcel,
                [0u32, 1]
                    .into_iter()
                    .flat_map(u32::to_ne_bytes)
                    .collect::<Vec<_>>()
            );
            assert!(reply.objects.is_empty());
        }
        // In the pinned API-37 Stub, 71 is clearSeedAccountData, not an unlock
        // query. Neither it nor the other old default may return true.
        for code in [0, 1, 2, 71, 79, 9999] {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, code, &[]), 1) });
        }
    }

    #[test]
    fn thermal_methods_require_installed_codes_and_preserve_semantic_reply_types() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&THERMAL_TRANSACTION_CODES, None);
        let target = handle_for("thermalservice");
        // Deliberately nonsequential and reordered; positions select methods.
        let codes = [503, 101, 907, 307, 809, 203, 1103, 409, 1009, 607, 709];
        for code in (0..=11).chain([codes[5], 9999]) {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, code, &[]), 1) });
        }
        assert_required_transaction_table(
            &THERMAL_TRANSACTION_CODES,
            __pengudroid_binder_set_thermal_transactions,
            codes,
        );
        // register/unregister booleans, empty arrays, THERMAL_STATUS_NONE, and
        // zero headroom (float bits) from the hosted no-thermal-zone model.
        let results = [1u32, 1, 1, 0, 0, 1, 1, 0, 0, 0, 0.0f32.to_bits()];
        for (code, result) in codes.into_iter().zip(results) {
            let reply = unsafe { make_reply(&transaction(target, code, &[]), 1) };
            assert_eq!(reply.flags, 0);
            assert_eq!(
                reply.parcel,
                [0u32, result]
                    .into_iter()
                    .flat_map(u32::to_ne_bytes)
                    .collect::<Vec<_>>()
            );
            assert!(reply.objects.is_empty());
        }
        for code in (0..=11).chain([9999]) {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, code, &[]), 1) });
        }
    }

    /// `shortcut`/`jobscheduler` methods returning `ParceledListSlice` must
    /// answer `[presence=1][count=0]` once their codes are installed; before
    /// installation, and for any other code, they refuse instead of letting a
    /// status-only fallthrough decode as a null slice (the caller NPEs on
    /// `getList()`).
    #[test]
    fn empty_list_services_answer_presence_one_count_zero_only_for_installed_codes() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let target = handle_for("shortcut");
        let jobsched = handle_for("jobscheduler");
        {
            let mut table = EMPTY_LIST_SERVICES
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            table.remove(&target);
            table.remove(&jobsched);
        }
        let name = std::ffi::CString::new("shortcut").unwrap();
        let codes = [23u32, 20];
        // Uninstalled: the bare status-only fallthrough (presence decodes as
        // 0 = null slice — the NPE the installation exists to prevent).
        for code in codes {
            let reply = unsafe { make_reply(&transaction(target, code, &[]), 1) };
            assert_eq!(reply.flags, 0);
            assert_eq!(reply.parcel.len(), 8);
            assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
        }
        assert!(!unsafe {
            __pengudroid_binder_set_empty_list_transactions(std::ptr::null(), codes.as_ptr(), 2)
        });
        assert!(!unsafe {
            __pengudroid_binder_set_empty_list_transactions(name.as_ptr(), std::ptr::null(), 2)
        });
        assert!(!unsafe {
            __pengudroid_binder_set_empty_list_transactions(name.as_ptr(), codes.as_ptr(), 0)
        });
        assert!(!unsafe {
            __pengudroid_binder_set_empty_list_transactions(name.as_ptr(), [0, 20].as_ptr(), 2)
        });
        assert!(!unsafe {
            __pengudroid_binder_set_empty_list_transactions(name.as_ptr(), [23, 23].as_ptr(), 2)
        });
        assert!(unsafe {
            __pengudroid_binder_set_empty_list_transactions(name.as_ptr(), codes.as_ptr(), 2)
        });
        for code in codes {
            let reply = unsafe { make_reply(&transaction(target, code, &[]), 1) };
            assert_eq!(reply.flags, 0);
            let mut expected: Vec<u8> = [0u32, 1, 0]
                .into_iter()
                .flat_map(u32::to_ne_bytes)
                .collect();
            expected.resize((expected.len() + 7) & !7, 0);
            assert_eq!(reply.parcel, expected);
            assert!(reply.objects.is_empty());
        }
        for code in [0, 1, 21, 9999] {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, code, &[]), 1) });
        }
        // The other service is untouched until its own installation.
        let reply = unsafe { make_reply(&transaction(jobsched, 8, &[]), 1) };
        assert_eq!(reply.parcel.len(), 8);
        assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
        let name = std::ffi::CString::new("jobscheduler").unwrap();
        assert!(unsafe {
            __pengudroid_binder_set_empty_list_transactions(name.as_ptr(), [8, 17].as_ptr(), 2)
        });
        let reply = unsafe { make_reply(&transaction(jobsched, 8, &[]), 1) };
        let mut expected: Vec<u8> = [0u32, 1, 0]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect();
        expected.resize((expected.len() + 7) & !7, 0);
        assert_eq!(reply.parcel, expected);
        {
            let mut table = EMPTY_LIST_SERVICES
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            table.remove(&target);
            table.remove(&jobsched);
        }
    }

    /// The hosted Play Billing interface answers installed codes with their
    /// int or marshalled-Bundle body behind the status word, answers
    /// `isBillingSupported` with RESPONSE_OK for `inapp`/`subs` and
    /// BILLING_UNAVAILABLE otherwise (echoing apiVersion back made every
    /// probe look unsupported, so BillingClient disconnected and retried
    /// forever), and leaves unknown codes as a status-only fallthrough
    /// (traced, never UNKNOWN_TRANSACTION: BillingClient retries forever on
    /// a transport error).
    #[test]
    fn billing_service_answers_installed_codes_and_is_supported_by_type() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let target = handle_for(BILLING_SERVICE);
        {
            BILLING_REPLIES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            *BILLING_IS_SUPPORTED
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = 0;
        }
        // The interface descriptor answers the INTERFACE_TRANSACTION.
        let reply =
            unsafe { make_reply(&transaction(target, IBINDER_INTERFACE_TRANSACTION, &[]), 1) };
        assert_eq!(reply.flags, 0);
        let descriptor = "com.android.vending.billing.IInAppBillingService";
        let mut expected = (descriptor.len() as u32).to_ne_bytes().to_vec();
        for unit in descriptor.encode_utf16() {
            expected.extend_from_slice(&unit.to_ne_bytes());
        }
        expected.extend_from_slice(&[0, 0]);
        expected.resize((expected.len() + 3) & !3, 0);
        assert_eq!(reply.parcel, expected);
        // Unknown code with nothing installed: status + exception-code
        // fallthrough (proxies read the exception code unconditionally).
        let reply = unsafe { make_reply(&transaction(target, 3, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(reply.parcel.len(), 8);
        assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
        assert_eq!(&reply.parcel[4..8], &0u32.to_ne_bytes());
        // Install isBillingSupported (code 1) plus an int (5) and a Bundle (2).
        assert!(__pengudroid_binder_set_billing_is_supported(1));
        assert!(__pengudroid_binder_set_billing_int(5, 0));
        let bundle: Vec<u8> = vec![0x0a, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04];
        assert!(unsafe {
            __pengudroid_binder_set_billing_bundle(2, bundle.as_ptr(), bundle.len())
        });
        assert!(!__pengudroid_binder_set_billing_is_supported(0));
        assert!(!__pengudroid_binder_set_billing_int(0, 0));
        assert!(unsafe { !__pengudroid_binder_set_billing_bundle(2, std::ptr::null(), 4) });
        // Build a request parcel: [len][token utf16][NUL][pad][apiVersion=3]
        // [String16 packageName][String16 type].
        let descriptor = "com.android.vending.billing.IInAppBillingService";
        let write_string16 = |data: &mut Vec<u8>, s: &str| {
            data.extend_from_slice(&(s.len() as u32).to_ne_bytes());
            for unit in s.encode_utf16() {
                data.extend_from_slice(&unit.to_ne_bytes());
            }
            data.extend_from_slice(&[0, 0]);
            while data.len() % 4 != 0 {
                data.push(0);
            }
        };
        let mut data = Vec::new();
        data.extend_from_slice(&(descriptor.len() as u32).to_ne_bytes());
        for unit in descriptor.encode_utf16() {
            data.extend_from_slice(&unit.to_ne_bytes());
        }
        data.extend_from_slice(&[0, 0]);
        while data.len() % 4 != 0 {
            data.push(0);
        }
        data.extend_from_slice(&3i32.to_ne_bytes());
        write_string16(&mut data, "com.example.game");
        let head = data.clone();
        write_string16(&mut data, "inapp");
        let reply = unsafe { make_reply(&transaction(target, 1, &data), 1) };
        assert_eq!(reply.flags, 0);
        // isBillingSupported("inapp") -> RESPONSE_OK (0) behind the
        // status word and the exception-code word.
        let mut expected: Vec<u8> = [0u32, 0u32, 0u32]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect();
        expected.resize((expected.len() + 7) & !7, 0);
        assert_eq!(reply.parcel, expected);
        // "subs" is supported too; an unknown type is BILLING_UNAVAILABLE (3).
        let mut sub_data = head.clone();
        write_string16(&mut sub_data, "subs");
        let reply = unsafe { make_reply(&transaction(target, 1, &sub_data), 1) };
        let mut expected: Vec<u8> = [0u32, 0u32, 0u32]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect();
        expected.resize((expected.len() + 7) & !7, 0);
        assert_eq!(reply.parcel, expected);
        let mut other_data = head;
        write_string16(&mut other_data, "other");
        let reply = unsafe { make_reply(&transaction(target, 1, &other_data), 1) };
        let mut expected: Vec<u8> = [0u32, 0u32, 3u32]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect();
        expected.resize((expected.len() + 7) & !7, 0);
        assert_eq!(reply.parcel, expected);
        // Int reply: status + exception-code words then the installed int.
        let reply = unsafe { make_reply(&transaction(target, 5, &data), 1) };
        let mut expected: Vec<u8> = [0u32, 0u32, 0u32]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect();
        expected.resize((expected.len() + 7) & !7, 0);
        assert_eq!(reply.parcel, expected);
        // Bundle reply: status + exception-code words then the marshalled
        // bytes verbatim, so readBundle's length read lands on the real
        // bundle length instead of the "BNDL" magic.
        let reply = unsafe { make_reply(&transaction(target, 2, &data), 1) };
        let mut expected: Vec<u8> = 0u32.to_ne_bytes().to_vec();
        expected.extend_from_slice(&0u32.to_ne_bytes());
        expected.extend_from_slice(&bundle);
        expected.resize((expected.len() + 7) & !7, 0);
        assert_eq!(reply.parcel, expected);
        // A code with no installed reply stays a status+exception fallthrough.
        let reply = unsafe { make_reply(&transaction(target, 9, &data), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(reply.parcel.len(), 8);
        assert_eq!(&reply.parcel[4..8], &0u32.to_ne_bytes());
        {
            BILLING_REPLIES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            *BILLING_IS_SUPPORTED
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = 0;
        }
    }

    /// `IPackageManager.queryIntentServices` answers vending-targeted probes
    /// with the installed `ParceledListSlice` body behind `[status][presence]`,
    /// but only when the request parcel names `com.android.vending`; other
    /// queries on the same code keep the status-only fallthrough.
    #[test]
    fn package_service_answers_vending_query_with_installed_slice() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let target = handle_for("package");
        *VENDING_QUERY.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // Setter validation: code 0 and null/empty payloads are rejected.
        let body: Vec<u8> = vec![1, 0, 0, 0, 2, 3, 4, 5];
        assert!(!unsafe {
            __pengudroid_binder_set_vending_query_reply(0, body.as_ptr(), body.len())
        });
        assert!(unsafe { !__pengudroid_binder_set_vending_query_reply(34, std::ptr::null(), 4) });
        assert!(unsafe { !__pengudroid_binder_set_vending_query_reply(34, body.as_ptr(), 0) });
        assert!(unsafe {
            __pengudroid_binder_set_vending_query_reply(34, body.as_ptr(), body.len())
        });
        // A request parcel whose Intent carries package com.android.vending.
        let mut data = Vec::new();
        data.extend_from_slice(&3i32.to_ne_bytes()); // interface token length placeholder
        let action = "com.android.vending.billing.IInAppBillingService.BIND";
        data.extend_from_slice(&(action.len() as u32).to_ne_bytes());
        for unit in action.encode_utf16() {
            data.extend_from_slice(&unit.to_ne_bytes());
        }
        data.extend_from_slice(&[0, 0]);
        while data.len() % 4 != 0 {
            data.push(0);
        }
        let pkg = "com.android.vending";
        data.extend_from_slice(&(pkg.len() as u32).to_ne_bytes());
        for unit in pkg.encode_utf16() {
            data.extend_from_slice(&unit.to_ne_bytes());
        }
        data.extend_from_slice(&[0, 0]);
        while data.len() % 4 != 0 {
            data.push(0);
        }
        let reply = unsafe { make_reply(&transaction(target, 34, &data), 1) };
        assert_eq!(reply.flags, 0);
        let mut expected: Vec<u8> = 0u32.to_ne_bytes().to_vec();
        expected.extend_from_slice(&1u32.to_ne_bytes());
        expected.extend_from_slice(&body);
        expected.resize((expected.len() + 7) & !7, 0);
        assert_eq!(reply.parcel, expected);
        // Same code but a different package in the Intent: fallthrough only.
        let other_action = "com.example.other.billing.IInAppBillingService.BIND";
        let mut other = Vec::new();
        other.extend_from_slice(&(other_action.len() as u32).to_ne_bytes());
        for unit in other_action.encode_utf16() {
            other.extend_from_slice(&unit.to_ne_bytes());
        }
        other.extend_from_slice(&[0, 0]);
        while other.len() % 4 != 0 {
            other.push(0);
        }
        let pkg = "com.example.other";
        other.extend_from_slice(&(pkg.len() as u32).to_ne_bytes());
        for unit in pkg.encode_utf16() {
            other.extend_from_slice(&unit.to_ne_bytes());
        }
        other.extend_from_slice(&[0, 0]);
        while other.len() % 4 != 0 {
            other.push(0);
        }
        let reply = unsafe { make_reply(&transaction(target, 34, &other), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(reply.parcel.len(), 8);
        assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
        // The same probe marshalled with 8-bit strings also matches.
        let mut data8 = Vec::new();
        data8.extend_from_slice(&(action.len() as u32).to_ne_bytes());
        data8.extend_from_slice(action.as_bytes());
        data8.push(0);
        while data8.len() % 4 != 0 {
            data8.push(0);
        }
        data8.extend_from_slice(&(pkg.len() as u32).to_ne_bytes());
        data8.extend_from_slice(pkg.as_bytes());
        data8.push(0);
        while data8.len() % 4 != 0 {
            data8.push(0);
        }
        assert!(unsafe {
            __pengudroid_binder_set_vending_query_reply(34, body.as_ptr(), body.len())
        });
        let reply = unsafe { make_reply(&transaction(target, 34, &data8), 1) };
        assert_eq!(reply.parcel.len(), 8 + body.len().div_ceil(8) * 8);
        // A different code on the package handle is untouched too.
        let reply = unsafe { make_reply(&transaction(target, 36, &data), 1) };
        assert_eq!(reply.parcel.len(), 8);
        *VENDING_QUERY.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // Without an installed reply the vending probe also falls through.
        let reply = unsafe { make_reply(&transaction(target, 34, &data), 1) };
        assert_eq!(reply.parcel.len(), 8);
    }

    /// `IPackageManager.resolveContentProvider` (code 41) answers with the
    /// installed `ProviderInfo` behind `[status][presence]` when the request
    /// parcel names an installed `auth:` authority, in either string encoding;
    /// class-name keys must NOT match code 41 and authority keys must NOT
    /// match `getProviderInfo` (code 15).
    #[test]
    fn package_service_answers_resolve_content_provider_by_authority() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let target = handle_for("package");
        PROVIDER_ENTRIES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let body: Vec<u8> = vec![9, 8, 7, 6, 5, 4, 3, 2, 1];
        let class_key = "com.combosdk.module.share.sora.ShareProvider";
        let auth_key = "auth:com.miHoYo.GenshinImpact.combosdk.ShareProvider";
        unsafe {
            __pengudroid_binder_set_provider_entry(
                class_key.as_ptr(),
                class_key.len(),
                body.as_ptr(),
                body.len(),
            )
        };
        unsafe {
            __pengudroid_binder_set_provider_entry(
                auth_key.as_ptr(),
                auth_key.len(),
                body.as_ptr(),
                body.len(),
            )
        };
        // Request parcel: [token][authority String16][flags:long][userId].
        let authority = "com.miHoYo.GenshinImpact.combosdk.ShareProvider";
        let mut data = Vec::new();
        data.extend_from_slice(&35u32.to_ne_bytes());
        let token = "android.content.pm.IPackageManager";
        for unit in token.encode_utf16() {
            data.extend_from_slice(&unit.to_ne_bytes());
        }
        data.extend_from_slice(&[0, 0]);
        while data.len() % 4 != 0 {
            data.push(0);
        }
        data.extend_from_slice(&(authority.len() as u32).to_ne_bytes());
        for unit in authority.encode_utf16() {
            data.extend_from_slice(&unit.to_ne_bytes());
        }
        data.extend_from_slice(&[0, 0]);
        while data.len() % 4 != 0 {
            data.push(0);
        }
        data.extend_from_slice(&0x8000u64.to_ne_bytes()); // GET_META_DATA
        data.extend_from_slice(&0u32.to_ne_bytes()); // userId
        let reply = unsafe { make_reply(&transaction(target, 41, &data), 1) };
        let mut expected: Vec<u8> = 0u32.to_ne_bytes().to_vec();
        expected.extend_from_slice(&1u32.to_ne_bytes());
        expected.extend_from_slice(&body);
        expected.resize((expected.len() + 7) & !7, 0);
        assert_eq!(reply.parcel, expected);
        // Same authority marshalled as String8 (8-bit) also matches.
        let mut data8 = Vec::new();
        data8.extend_from_slice(&(authority.len() as u32).to_ne_bytes());
        data8.extend_from_slice(authority.as_bytes());
        data8.push(0);
        while data8.len() % 4 != 0 {
            data8.push(0);
        }
        data8.extend_from_slice(&0x8000u64.to_ne_bytes());
        data8.extend_from_slice(&0u32.to_ne_bytes());
        let reply = unsafe { make_reply(&transaction(target, 41, &data8), 1) };
        assert_eq!(reply.parcel, expected);
        // getProviderInfo (code 15) with a ComponentName must NOT match the
        // authority key, and code 41 must NOT match the class-name key.
        let mut cn = Vec::new();
        let pkg = "com.miHoYo.GenshinImpact";
        cn.extend_from_slice(&(pkg.len() as u32).to_ne_bytes());
        for unit in pkg.encode_utf16() {
            cn.extend_from_slice(&unit.to_ne_bytes());
        }
        cn.extend_from_slice(&[0, 0]);
        while cn.len() % 4 != 0 {
            cn.push(0);
        }
        cn.extend_from_slice(&(class_key.len() as u32).to_ne_bytes());
        for unit in class_key.encode_utf16() {
            cn.extend_from_slice(&unit.to_ne_bytes());
        }
        cn.extend_from_slice(&[0, 0]);
        while cn.len() % 4 != 0 {
            cn.push(0);
        }
        cn.extend_from_slice(&0x8000u64.to_ne_bytes());
        cn.extend_from_slice(&0u32.to_ne_bytes());
        let reply = unsafe { make_reply(&transaction(target, 15, &cn), 1) };
        assert_eq!(reply.parcel, expected); // class-name key still matches code 15
                                            // Code 41 with a parcel that names only the class name (no authority
                                            // key present) falls through: class keys are excluded for code 41.
        let reply = unsafe { make_reply(&transaction(target, 41, &cn), 1) };
        assert_eq!(reply.parcel.len(), 8);
        assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
        PROVIDER_ENTRIES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// `graphicsstats.requestBufferForProcess` must answer with a present
    /// `ParcelFileDescriptor` (`[presence=1][hasComm=0][flat fd]`) so
    /// `HardwareRenderer` does not NPE on `getFd()`; the fd must name a real
    /// ashmem-sized region because the client checks
    /// "Ashmem region is too small".
    #[test]
    fn fd_services_answer_presence_one_hascomm_zero_flat_fd_only_for_installed_codes() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let target = handle_for("graphicsstats");
        {
            let mut table = FD_SERVICES.lock().unwrap_or_else(|e| e.into_inner());
            table.remove(&target);
        }
        let fds_before = FD_REPLY_FDS.lock().unwrap_or_else(|e| e.into_inner()).len();
        let name = std::ffi::CString::new("graphicsstats").unwrap();
        let codes = [1u32];
        // Uninstalled: bare status-only fallthrough (presence decodes as 0).
        let reply = unsafe { make_reply(&transaction(target, 1, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(reply.parcel.len(), 8);
        assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
        assert!(reply.objects.is_empty());
        assert!(!unsafe {
            __pengudroid_binder_set_fd_transactions(std::ptr::null(), codes.as_ptr(), 1)
        });
        assert!(!unsafe {
            __pengudroid_binder_set_fd_transactions(name.as_ptr(), std::ptr::null(), 1)
        });
        assert!(!unsafe {
            __pengudroid_binder_set_fd_transactions(name.as_ptr(), codes.as_ptr(), 0)
        });
        assert!(!unsafe {
            __pengudroid_binder_set_fd_transactions(name.as_ptr(), [0].as_ptr(), 1)
        });
        assert!(unsafe {
            __pengudroid_binder_set_fd_transactions(name.as_ptr(), codes.as_ptr(), 1)
        });
        let reply = unsafe { make_reply(&transaction(target, 1, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(reply.objects.len(), 1);
        let mut expected: Vec<u8> = [0u32, 1, 0]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect();
        // status + presence + hasComm, then the flat fd object (24 bytes).
        let flat_off = expected.len();
        expected.extend_from_slice(&BINDER_TYPE_FD.to_ne_bytes());
        expected.extend_from_slice(&0x7fu32.to_ne_bytes());
        let fd = {
            let fds = FD_REPLY_FDS.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(fds.len(), fds_before + 1);
            *fds.last().unwrap()
        };
        expected.extend_from_slice(&(fd as u32).to_ne_bytes());
        expected.extend_from_slice(&0u32.to_ne_bytes());
        expected.extend_from_slice(&0u64.to_ne_bytes());
        expected.resize((expected.len() + 7) & !7, 0);
        assert_eq!(reply.parcel, expected);
        assert_eq!(reply.objects, vec![flat_off as u64]);
        // The handed-out fd is a real region of nGetAshmemSize() bytes.
        let size = unsafe { libc::lseek(fd, 0, libc::SEEK_END) };
        assert_eq!(size, GFXSTATS_ASHMEM_SIZE as libc::off_t);
        for code in [0, 2, 9999] {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, code, &[]), 1) });
        }
        {
            let mut table = FD_SERVICES.lock().unwrap_or_else(|e| e.into_inner());
            table.remove(&target);
        }
    }

    #[test]
    fn input_requires_installed_codes_and_rejects_unknown_or_malformed_requests() {
        fn request(args: &[i32]) -> Vec<u8> {
            let mut data = vec![0; 8];
            data.extend_from_slice(b"TSYS");
            data.extend_from_slice(&string16("android.hardware.input.IInputManager"));
            data.extend(args.iter().flat_map(|word| word.to_ne_bytes()));
            data
        }
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&INPUT_TRANSACTION_CODES, None);
        let _device_restore =
            reset_table(&VIRTUAL_INPUT_DEVICE, 0x1234_5678u32.to_ne_bytes().to_vec());
        let target = handle_for("input");
        let data = request(&[-1]);
        for code in [0, 1, 2, 3, 4, 5, 6, 7, 22, 8, 101, 203, 9999] {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, code, &data), 1) });
        }
        // API 37 has no isInputDeviceEnabled method; its zero slot is not a code.
        let codes = [101, 203, 0, 409, 503, 607, 709, 809, 909];
        assert!(!unsafe { __pengudroid_binder_set_input_transactions(std::ptr::null(), 9) });
        for len in [0, 8, 10] {
            assert!(!unsafe { __pengudroid_binder_set_input_transactions(codes.as_ptr(), len) });
        }
        assert_eq!(*INPUT_TRANSACTION_CODES.lock().unwrap(), None);
        assert!(unsafe { __pengudroid_binder_set_input_transactions(codes.as_ptr(), codes.len()) });
        for i in 0..9 {
            for invalid in [0, 0x00ff_fffe, 0x00ff_ffff, 0x0100_0000] {
                if i == 2 && invalid == 0 {
                    continue;
                }
                let mut bad = codes;
                bad[i] = invalid;
                assert!(!unsafe {
                    __pengudroid_binder_set_input_transactions(bad.as_ptr(), bad.len())
                });
                assert_eq!(*INPUT_TRANSACTION_CODES.lock().unwrap(), Some(codes));
            }
            for j in 0..i {
                let mut bad = codes;
                bad[i] = bad[j];
                assert!(!unsafe {
                    __pengudroid_binder_set_input_transactions(bad.as_ptr(), bad.len())
                });
                assert_eq!(*INPUT_TRANSACTION_CODES.lock().unwrap(), Some(codes));
            }
        }
        for (code, args, body) in [
            (101, vec![-1], vec![1, 0x1234_5678]),
            (101, vec![0], vec![0]),
            (203, vec![], vec![1, -1]),
            (409, vec![-1], vec![]),
            (503, vec![-1], vec![]),
            (607, vec![-1, 0x101, 3, 29, 67, 200, 3], vec![1, 3, 1, 1, 0]),
            (709, vec![-1, 29], vec![29]),
        ] {
            let data = request(&args);
            let reply = unsafe { make_reply(&transaction(target, code, &data), 1) };
            let mut expected: Vec<u8> = [0i32]
                .into_iter()
                .chain(body)
                .flat_map(i32::to_ne_bytes)
                .collect();
            expected.resize((expected.len() + 7) & !7, 0);
            assert_eq!(reply.flags, 0);
            assert_eq!(reply.parcel, expected);
            assert!(reply.objects.is_empty());
        }
        // Op 8 (getVelocityTrackerStrategy, code 909) answers a parcelled
        // "default" string instead of an int; ops beyond the installed table
        // still refuse.
        let strategy = unsafe { make_reply(&transaction(target, 909, &request(&[-1])), 1) };
        let slen = u32::from_le_bytes(strategy.parcel[4..8].try_into().unwrap()) as usize;
        assert_eq!(slen, 7);
        assert_eq!(&strategy.parcel[8..8 + slen * 2], b"d\0e\0f\0a\0u\0l\0t\0");
        for code in [0, 1, 2, 3, 4, 5, 6, 7, 22, 8, 9999] {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, code, &data), 1) });
        }
        for args in [
            vec![],
            vec![-1, 0, -1],
            vec![-1, 0, 769],
            vec![-1, 0, 1, 29],
        ] {
            let data = request(&args);
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, 607, &data), 1) });
        }
        for data in [vec![], service_request("not.IInputManager", "")] {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, 203, &data), 1) });
        }
    }

    #[test]
    fn packages_for_uid_returns_array_after_one_status_word() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let name = "com.example.player";
        let _hosted = reset_table(&HOSTED_PACKAGE, Some(name.into()));
        let code = 20;
        let _transaction_code = reset_table(&IPM_GET_PACKAGES_FOR_UID, code);
        let reply = |uid: u32| {
            let mut request = aidl_interface_token("android.content.pm.IPackageManager");
            request.extend_from_slice(&uid.to_ne_bytes());
            unsafe { make_reply(&transaction(handle_for("package"), code, &request), 1) }.parcel
        };
        let uid = unsafe { libc::geteuid() };
        let own = reply(uid);
        assert_eq!(u32_at(&own, 0), Some(0)); // AIDL status
        assert_eq!(u32_at(&own, 4), Some(1)); // array length (not another status)
        assert_eq!(read_string16(&own, 8).unwrap().0.as_deref(), Some(name));
        assert_eq!(u32_at(&reply(uid ^ 0x4000_0000), 4), Some(u32::MAX));
    }

    #[test]
    fn install_source_is_scoped_to_the_published_package_and_user() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let name = "org.example";
        let _host = reset_table(&HOSTED_PACKAGE, Some(name.into()));
        let body = vec![1, 0, 0, 0, 42, 0, 0, 0];
        let _replies = reset_table(&SERVICE_REPLIES, vec![("package".into(), 55, body.clone())]);
        let query = |package: &str, user: Option<u32>| {
            let mut data = service_request("android.content.pm.IPackageManager", package);
            if let Some(user) = user {
                data.extend_from_slice(&user.to_le_bytes());
            }
            unsafe { make_reply(&transaction(handle_for("package"), 55, &data), 1) }.parcel
        };
        assert_eq!(&query(name, Some(0))[4..12], &body);
        assert_eq!(query("org.other", Some(0)), [0; 8]);
        assert_eq!(query(name, Some(1)), [0; 8]);
        assert_eq!(query(name, None), UNKNOWN_TRANSACTION.to_ne_bytes());
    }

    #[test]
    fn package_uid_and_name_round_trip() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let name = "org.example";
        let _host = reset_table(&HOSTED_PACKAGE, Some(name.into()));
        let target = handle_for("package");
        let uid = 10_021u32;
        let old = HOSTED_ANDROID_UID.swap(uid, Ordering::AcqRel);
        let token = || aidl_interface_token("android.content.pm.IPackageManager");
        let query = |package, user: u32| {
            let mut data = token();
            write_string16(&mut data, package);
            data.extend_from_slice(&(1u64 << 40).to_le_bytes());
            data.extend_from_slice(&user.to_le_bytes());
            unsafe { make_reply(&transaction(target, 5, &data), 1) }.parcel
        };
        let reverse = |id: u32| {
            let mut data = token();
            data.extend_from_slice(&id.to_le_bytes());
            unsafe { make_reply(&transaction(target, 21, &data), 1) }.parcel
        };
        let own = query(Some(name), 0);
        let absent = [query(None, 0), query(Some(name), 1), query(Some("org.other"), 0)];
        let found = reverse(uid);
        let unknown = reverse(u32::MAX);
        HOSTED_ANDROID_UID.store(old, Ordering::Release);
        assert_eq!(u32_at(&own, 4), Some(uid));
        for reply in absent {
            assert_eq!(u32_at(&reply, 4), Some(u32::MAX));
        }
        assert_eq!(read_string16(&found, 4).unwrap().0.as_deref(), Some(name));
        assert_eq!(read_string16(&unknown, 4).unwrap().0, None);
    }

    #[test]
    fn package_component_enabled_settings_round_trip() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(
            &COMPONENT_ENABLED_SETTINGS,
            std::collections::BTreeMap::new(),
        );
        let mut request = service_request("android.content.pm.IPackageManager", "");
        request.truncate(request.len() - 8); // remove the empty trailing String16
        request.extend_from_slice(&1u32.to_ne_bytes()); // ComponentName presence
        request.extend_from_slice(&string16("logo.com.mbanking"));
        request.extend_from_slice(&string16(
            "psb.com.mbanking.common.alias.CloneDefaultIconAlias",
        ));
        let after_component = request.len();
        let parsed = package_component_argument(&request).unwrap();
        assert_eq!(parsed.0, "logo.com.mbanking");
        assert_eq!(
            parsed.1,
            "psb.com.mbanking.common.alias.CloneDefaultIconAlias"
        );
        assert_eq!(parsed.2, after_component);

        let mut set = request.clone();
        set.extend_from_slice(&1u32.to_ne_bytes()); // COMPONENT_ENABLED_SETTING_ENABLED
        set.extend_from_slice(&1u32.to_ne_bytes()); // DONT_KILL_APP
        set.extend_from_slice(&0u32.to_ne_bytes()); // userId
        let reply = unsafe {
            make_reply(
                &transaction(
                    handle_for("package"),
                    IPM_SET_COMPONENT_ENABLED_SETTING,
                    &set,
                ),
                1,
            )
        };
        assert_eq!(reply.parcel.len(), 8); // Status word, padded to the parcel alignment
        let reply = unsafe {
            make_reply(
                &transaction(
                    handle_for("package"),
                    IPM_GET_COMPONENT_ENABLED_SETTING,
                    &request,
                ),
                1,
            )
        };
        assert_eq!(&reply.parcel[4..8], &1u32.to_ne_bytes());
    }

    #[test]
    fn package_query_flags_select_typed_replies_and_validate_the_entire_request() {
        use pengudroid_proto::package_query::{Parcel, COUNT, PACKAGE_FLAGS};
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _host = reset_table(&HOSTED_PACKAGE, Some("org.example".into()));
        let _cache = reset_table(&package_query::REPLIES, Default::default());
        let rows: Vec<_> = (1..=COUNT as u32).map(u32::to_le_bytes).collect();
        let mut views: Vec<_> = rows.iter().map(|b| Parcel { data: b.as_ptr(), len: b.len() }).collect();
        let install = |views: &[Parcel]| unsafe {
            let name = b"org.example";
            package_query::__pengudroid_binder_set_package_queries_v1(
                name.as_ptr(), name.len(), views.as_ptr(), views.len(),
            )
        };
        assert!(install(&views));
        views[0].len = 0;
        assert!(!install(&views));
        assert!(!install(&views[1..]));
        drop(rows); // the setter copied each parcel
        let query = |code, name: &str, flags: u64, user: u32, trim: usize| {
            let mut data = aidl_interface_token("android.content.pm.IPackageManager");
            write_string16(&mut data, Some(name));
            data.extend_from_slice(&flags.to_le_bytes());
            data.extend_from_slice(&user.to_le_bytes());
            data.truncate(data.len() - trim);
            unsafe { make_reply(&transaction(handle_for("package"), code, &data), 1) }
        };
        for (i, &flags) in PACKAGE_FLAGS.iter().enumerate() {
            for (code, slot) in [(IPM_GET_PACKAGE_INFO, i), (IPM_GET_APPLICATION_INFO, 8 + i % 2)] {
                let reply = query(code, "org.example", flags | (1 << 40) | 0x10000000, 0, 0);
                assert_eq!(&reply.parcel[0..8], &[0, 0, 0, 0, 1, 0, 0, 0]);
                assert_eq!(u32_at(&reply.parcel, 8), Some(slot as u32 + 1));
                assert_eq!(query(code, "org.example", flags, 1, 0).parcel, [0; 8]);
                assert_eq!(query(code, "org.example.other", flags, 0, 0).parcel, [0; 8]);
                for trim in [1, 4, 8, 12] {
                    let bad = query(code, "org.example", flags, 0, trim);
                    assert_eq!(bad.parcel, UNKNOWN_TRANSACTION.to_ne_bytes());
                }
            }
        }
    }

    #[test]
    fn webview_routes_verified_provider_metadata_without_replacing_host_package() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&WEBVIEW_REPLIES, WebViewReplies::default());
        let _hosted = reset_table(&HOSTED_PACKAGE, Some("host.app".into()));
        let _package_restore = reset_table(&PACKAGE_INFO, 0x11111111u32.to_ne_bytes().to_vec());
        let query = |name| {
            let mut request = aidl_interface_token("android.content.pm.IPackageManager");
            write_string16(&mut request, name);
            request.extend_from_slice(&0u64.to_ne_bytes()); // flags
            request.extend_from_slice(&0u32.to_ne_bytes()); // userId
            unsafe {
                make_reply(
                    &transaction(handle_for("package"), IPM_GET_PACKAGE_INFO, &request),
                    1,
                )
            }
        };
        let typed_null = [0; 8]; // status, presence
        assert_eq!(query(Some("com.android.webview")).parcel, typed_null);
        let codes = [1001, 1002, 1003, 1004];
        let package = 0x22222222u32.to_ne_bytes();
        let application = 0x33333333u32.to_ne_bytes();
        let response = 0x44444444u32.to_ne_bytes();
        unsafe {
            __pengudroid_binder_set_webview(
                codes.as_ptr(),
                package.as_ptr(),
                4,
                application.as_ptr(),
                4,
                response.as_ptr(),
                4,
            )
        };
        for (name, expected) in [
            ("com.android.webview", package),
            ("host.app", 0x11111111u32.to_ne_bytes()),
        ] {
            let reply = query(Some(name));
            assert_eq!(&reply.parcel[..4], &[0; 4]);
            assert_eq!(&reply.parcel[4..8], &1u32.to_ne_bytes());
            assert_eq!(&reply.parcel[8..12], &expected);
            assert_eq!(&reply.parcel[12..], &[0; 4]); // 8-byte parcel alignment
        }
        for name in [
            None,
            Some(""),
            Some("android"), // no platform PackageInfo is registered
            Some("host.app.other"),
            Some("com.android.webview.other"),
            Some("other.package"),
        ] {
            assert_eq!(query(name).parcel, typed_null, "package: {name:?}");
        }
        for (name, expected) in [
            ("android.software.webview", 1u32),
            ("android.hardware.camera", 0),
        ] {
            let request = service_request("android.content.pm.IPackageManager", name);
            let reply =
                unsafe { make_reply(&transaction(handle_for("package"), codes[0], &request), 1) };
            assert_eq!(&reply.parcel[4..8], &expected.to_ne_bytes());
        }
        let reply =
            unsafe { make_reply(&transaction(handle_for("webviewupdate"), codes[1], &[]), 1) };
        assert_eq!(&reply.parcel[4..8], &1u32.to_ne_bytes());
        assert_eq!(&reply.parcel[8..12], &response);
    }

    #[test]
    fn service_info_metadata_uses_framework_code_and_component_name() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&SERVICE_ENTRIES, (0, std::collections::BTreeMap::new()));
        let name = "com.google.firebase.components.ComponentDiscoveryService";
        let bytes = [0x12345678u32, 0x87654321]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect::<Vec<_>>();
        unsafe {
            __pengudroid_binder_set_service_entry_v2(
                123,
                name.as_ptr(),
                name.len(),
                bytes.as_ptr(),
                bytes.len(),
                true,
            )
        };
        let request = service_request("android.content.pm.IPackageManager", name);
        let reply = unsafe { make_reply(&transaction(handle_for("package"), 123, &request), 1) };
        assert_eq!(
            &reply.parcel[..8],
            &[0u32, 1]
                .into_iter()
                .flat_map(u32::to_ne_bytes)
                .collect::<Vec<_>>()
        );
        assert_eq!(&reply.parcel[8..16], bytes);
        let missing = service_request("android.content.pm.IPackageManager", "missing.Service");
        for (code, data) in [(123, &missing), (124, &request)] {
            let reply = unsafe { make_reply(&transaction(handle_for("package"), code, data), 1) };
            assert!(!reply
                .parcel
                .windows(bytes.len())
                .any(|window| window == bytes));
        }
    }

    #[test]
    fn content_provider_holder_wrapper_has_three_explicit_flags_at_both_alignments() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _codes_restore = reset_table(&APPLICATION_TRANSACTION_CODES, [u32::MAX; 5]);
        let _info_restore = reset_table(&PROVIDER_INFO, Vec::new());
        assert!(__pengudroid_binder_set_application_transactions(
            101, 203, 307, 409, 503
        ));
        for info_words in [vec![0x1234_5678u32], vec![0x1234_5678, 0x8765_4321]] {
            // ProviderInfo is an opaque, framework-marshalled body here. Vary
            // its alignment so final padding cannot masquerade as a flag.
            *PROVIDER_INFO.lock().unwrap() = info_words
                .iter()
                .flat_map(|word| word.to_ne_bytes())
                .collect();
            let reply = unsafe { make_reply(&transaction(handle_for("activity"), 203, &[]), 1) };
            let handle = handle_for("settings_provider");
            // Independent wrapper oracle: do not call any production writer.
            // ContentProviderHolder.java at frameworks/base 94b4c16 writes
            // info, provider, connection, noReleaseNeeded, mLocal, then
            // noReleaseNeededIfUnstable (three int32s, not alignment padding).
            let binder_words = [0x7368_2a85u32, 0x7f, handle, 0, 0, 0, 0x0c];
            let mut expected = vec![0u32, 1]; // AIDL status, readTypedObject presence
            expected.extend_from_slice(&info_words);
            let provider_at = (expected.len() * 4) as u64;
            expected.extend_from_slice(&binder_words);
            let connection_at = (expected.len() * 4) as u64;
            expected.extend_from_slice(&binder_words);
            expected.extend_from_slice(&[0, 0, 0]); // the three explicit false flags
            expected.resize((expected.len() + 1) & !1, 0); // transfer-area alignment
            let expected: Vec<u8> = expected.into_iter().flat_map(u32::to_ne_bytes).collect();
            assert_eq!(reply.flags, 0);
            assert_eq!(reply.objects, [provider_at, connection_at]);
            assert_eq!(
                reply.parcel,
                expected,
                "ProviderInfo words: {}",
                info_words.len()
            );
            assert_eq!(
                reply.parcel.len(),
                if info_words.len() == 1 { 80 } else { 88 }
            );
        }
    }

    /// `MediaSession.setQueue` passes `ISession.getBinderForSetQueue()`'s result
    /// straight to `ParcelableListBinder.send`, which calls `transact` on it with
    /// no null check: an empty reply is an NPE while the player is being built.
    #[test]
    fn media_session_requires_installation_and_scopes_codes_to_each_stub() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&MEDIA_TRANSACTION_CODES, None);
        let names = [
            "media_session",
            "media_session_session",
            "media_session_controller",
            "media_session_queue",
            "media.metrics",
            "media_metrics",
        ];
        for name in names {
            for code in [0, 1, 2, 12, 101, 307] {
                assert_unknown_transaction(unsafe {
                    make_reply(&transaction(handle_for(name), code, &[]), 1)
                });
            }
        }
        // Reuse across ISessionManager/ISession/IMediaMetricsManager is legal.
        // Only ISession's two operations must use different codes.
        let codes = [101, 101, 307, 101];
        assert!(!unsafe { __pengudroid_binder_set_media_transactions(std::ptr::null(), 4) });
        for len in [0, 3, 5] {
            assert!(!unsafe { __pengudroid_binder_set_media_transactions(codes.as_ptr(), len) });
        }
        assert_eq!(*MEDIA_TRANSACTION_CODES.lock().unwrap(), None);
        assert!(unsafe { __pengudroid_binder_set_media_transactions(codes.as_ptr(), codes.len()) });
        for i in 0..4 {
            for invalid in [0, 0x00ff_fffe, 0x00ff_ffff, 0x0100_0000] {
                let mut bad = codes;
                bad[i] = invalid;
                assert!(!unsafe {
                    __pengudroid_binder_set_media_transactions(bad.as_ptr(), bad.len())
                });
                assert_eq!(*MEDIA_TRANSACTION_CODES.lock().unwrap(), Some(codes));
            }
        }
        let collision = [101, 307, 307, 101];
        assert!(!unsafe {
            __pengudroid_binder_set_media_transactions(collision.as_ptr(), collision.len())
        });
        assert_eq!(*MEDIA_TRANSACTION_CODES.lock().unwrap(), Some(codes));
        for (name, code, result) in [
            ("media_session", 101, "media_session_session"),
            ("media_session_session", 101, "media_session_controller"),
            ("media_session_session", 307, "media_session_queue"),
        ] {
            assert_handle_reply(
                unsafe { make_reply(&transaction(handle_for(name), code, &[]), 1) },
                result,
            );
        }
        for name in names {
            for code in [0, 1, 2, 12, 9999] {
                assert_unknown_transaction(unsafe {
                    make_reply(&transaction(handle_for(name), code, &[]), 1)
                });
            }
        }
        // A session code does not select a method on another Stub, and returned
        // controller/queue handles do not claim to implement their protocols.
        for (name, code) in [
            ("media_session", 307),
            ("media.metrics", 307),
            ("media_session_controller", 101),
            ("media_session_queue", 101),
        ] {
            assert_unknown_transaction(unsafe {
                make_reply(&transaction(handle_for(name), code, &[]), 1)
            });
        }
    }

    /// The hosted session's setters have no `system_server` peer, so they
    /// record what the app reported instead of being forwarded, and
    /// `isPlaybackActive` answers from that record rather than inventing
    /// playback. Codes come from the loaded `ISession$Stub`; 0 means "this
    /// framework revision does not declare the method" and never dispatches.
    #[test]
    fn media_session_setters_record_reported_state_only() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&MEDIA_TRANSACTION_CODES, None);
        let _session_restore = reset_table(&MEDIA_SESSION_TRANSACTIONS, None);
        MEDIA_SESSION.reset();
        let session = handle_for("media_session_session");
        let setters = [11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21];
        assert!(!unsafe {
            __pengudroid_binder_set_media_session_transactions(std::ptr::null(), setters.len())
        });
        assert!(!unsafe {
            __pengudroid_binder_set_media_session_transactions(setters.as_ptr(), setters.len() - 1)
        });
        let mut duplicate = setters;
        duplicate[5] = setters[4];
        assert!(!unsafe {
            __pengudroid_binder_set_media_session_transactions(duplicate.as_ptr(), duplicate.len())
        });
        let mut out_of_range = setters;
        out_of_range[10] = 0x00ff_fffe;
        assert!(!unsafe {
            __pengudroid_binder_set_media_session_transactions(
                out_of_range.as_ptr(),
                out_of_range.len(),
            )
        });
        assert_eq!(*MEDIA_SESSION_TRANSACTIONS.lock().unwrap(), None);
        for code in setters {
            assert_unknown_transaction(unsafe { make_reply(&transaction(session, code, &[]), 1) });
        }
        // The host installs both tables; the media table must be present for
        // the session block to be entered at all.
        let media = [101, 102, 103, 104];
        assert!(unsafe { __pengudroid_binder_set_media_transactions(media.as_ptr(), media.len()) });

        assert!(unsafe {
            __pengudroid_binder_set_media_session_transactions(setters.as_ptr(), setters.len())
        });
        let word = 5i32.to_ne_bytes();
        // A setter answers with a bare status word (padded to 8 bytes): AIDL void.
        let void_reply = [0u8; 8];
        for code in [11, 13, 15, 20] {
            let reply = unsafe { make_reply(&transaction(session, code, &word), 1) };
            assert_eq!(reply.flags, 0);
            assert_eq!(reply.parcel, void_reply);
        }
        assert!(MEDIA_SESSION.playback_active());
        assert_eq!((MEDIA_SESSION.flags(), MEDIA_SESSION.volume()), (5, 5));
        let reply = unsafe { make_reply(&transaction(session, 21, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(
            reply.parcel,
            [0i32, 1]
                .into_iter()
                .flat_map(i32::to_ne_bytes)
                .collect::<Vec<u8>>()
        );

        // A disconnect ends the session, so a reused handle reports nothing.
        let reply = unsafe { make_reply(&transaction(session, 12, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(reply.parcel, void_reply);
        assert!(!MEDIA_SESSION.playback_active());
        assert_eq!((MEDIA_SESSION.flags(), MEDIA_SESSION.volume()), (0, 0));
        let reply = unsafe { make_reply(&transaction(session, 21, &[]), 1) };
        assert_eq!(
            reply.parcel,
            [0i32, 0]
                .into_iter()
                .flat_map(i32::to_ne_bytes)
                .collect::<Vec<u8>>()
        );

        // A method this framework revision omits is installed as 0 and refused.
        let mut sparse = setters;
        sparse[4] = 0;
        assert!(unsafe {
            __pengudroid_binder_set_media_session_transactions(sparse.as_ptr(), sparse.len())
        });
        assert_unknown_transaction(unsafe { make_reply(&transaction(session, 15, &word), 1) });
        let reply = unsafe { make_reply(&transaction(session, 20, &word), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(reply.parcel, void_reply);
        assert_eq!(MEDIA_SESSION.volume(), 5);
    }

    /// `MediaMetricsManager.createPlaybackSession` turns the reply to
    /// `getPlaybackSessionId` into a `PlaybackSession`, whose `@NonNull`
    /// validation throws an NPE on a null id — and ExoPlayer 2.18 builds such a
    /// listener on API 31+, so an empty reply kills `Player.initPlayback`.
    ///
    /// Both names have to be recognised: clients request the service through
    /// `Context.MEDIA_METRICS_SERVICE` (`media_metrics`) while the service
    /// manager knows it as `media.metrics`.
    #[test]
    fn media_metrics_answers_a_session_id_under_both_names() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&MEDIA_TRANSACTION_CODES, None);
        let codes = [101, 101, 307, 101];
        assert!(unsafe { __pengudroid_binder_set_media_transactions(codes.as_ptr(), codes.len()) });
        for name in ["media_metrics", "media.metrics"] {
            let tr = TransactionData {
                target_handle: handle_for(name),
                code: codes[3],
                ..TransactionData::default()
            };
            // SAFETY: `make_reply` only reads the transaction descriptor; this
            // one carries no parcel payload.
            let reply = unsafe { make_reply(&tr, 1) };
            assert_eq!(reply.flags, 0);
            assert_eq!(&reply.parcel[0..4], &0u32.to_ne_bytes(), "status word");
            let len = u32::from_ne_bytes(reply.parcel[4..8].try_into().unwrap()) as usize;
            assert!(len > 0, "{name}: the session id must not be null");
            let text: Vec<u16> = reply.parcel[8..8 + len * 2]
                .chunks(2)
                .map(|c| u16::from_ne_bytes([c[0], c[1]]))
                .collect();
            let id = String::from_utf16(&text).unwrap();
            let suffix = id
                .strip_prefix("pengudroid-playback-")
                .unwrap_or_else(|| panic!("{name}: unexpected id {id:?}"));
            assert!(suffix.parse::<u32>().is_ok(), "{name}: {id:?}");
        }
    }

    #[test]
    fn media_metrics_only_acknowledges_whitelisted_telemetry() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore_media = reset_table(&MEDIA_TRANSACTION_CODES, Some([101, 202, 203, 301]));
        let _restore_reports = reset_table(&MEDIA_METRIC_REPORTS, None);
        let target = handle_for("media.metrics");
        let telemetry = service_request("android.media.metrics.IMediaMetricsManager", "session");
        assert_unknown_transaction(unsafe { make_reply(&transaction(target, 401, &telemetry), 1) });
        let reports = [401, 402, 403, 404, 405, 406];
        assert!(unsafe { __pengudroid_binder_set_media_metric_reports(reports.as_ptr(), reports.len()) });
        let reply = unsafe { make_reply(&transaction(target, 401, &telemetry), 1) };
        assert_eq!(reply.flags, 0);
        // Stub reads just the AIDL status for this void method; make_reply
        // pads a status-only success with its usual default integer.
        assert_eq!(u32_at(&reply.parcel, 0), Some(0));
        assert_unknown_transaction(unsafe { make_reply(&transaction(target, 401, &[]), 1) });
        assert_unknown_transaction(unsafe { make_reply(&transaction(target, 407, &telemetry), 1) });
    }

    #[test]
    fn audio_focus_requires_installation_and_never_dispatches_old_defaults() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&AUDIO_FOCUS_TRANSACTIONS, None);
        let target = handle_for("audio");
        AUDIO_FOCUS.abandon();
        for code in [0, 66, 67, 68, 69, 101, 203, 307, 409, 511, 613] {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, code, &[]), 1) });
        }
        assert!(__pengudroid_binder_set_audio_focus_transactions(
            101, 203, 307, 409, 511, 613
        ));
        assert!(!__pengudroid_binder_set_audio_focus_transactions(
            0, 203, 307, 409, 511, 613
        ));
        assert!(!__pengudroid_binder_set_audio_focus_transactions(
            101, 101, 307, 409, 511, 613
        ));
        assert!(!__pengudroid_binder_set_audio_focus_transactions(
            101, 203, 307, 409, 101, 613
        ));
        AUDIO_FOCUS.request(3);
        for code in [0, 66, 67, 68, 69, 9999] {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, code, &[]), 1) });
            assert_eq!(AUDIO_FOCUS.current(), 3);
        }
        let reply = unsafe { make_reply(&transaction(target, 409, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
        assert_eq!(&reply.parcel[4..8], &3i32.to_ne_bytes());
        let reply = unsafe { make_reply(&transaction(target, 203, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(&reply.parcel[4..8], &1i32.to_ne_bytes());
        assert_eq!(AUDIO_FOCUS.current(), 0);
        AUDIO_FOCUS.request(1);
        let reply = unsafe { make_reply(&transaction(target, 307, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(AUDIO_FOCUS.current(), 0);
        // Missing request arguments deny focus; they do not invent a gain.
        let reply = unsafe { make_reply(&transaction(target, 101, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(&reply.parcel[4..8], &0i32.to_ne_bytes());
        // Capture policy: defaults to ALLOW_CAPTURE_BY_ALL (1); a valid
        // 1..=3 is stored and returns SUCCESS (0), anything else is
        // ERROR_BAD_VALUE (-2) and leaves the previous policy alone.
        let restore_policy = CAPTURE_POLICY.set(1);
        assert_eq!(restore_policy, 0);
        let reply = unsafe { make_reply(&transaction(target, 613, &[]), 1) };
        assert_eq!(&reply.parcel[4..8], &1i32.to_ne_bytes());
        // The policy argument sits after the `android.media.IAudioService`
        // interface token; a bare-int parcel has no token and is rejected.
        fn with_policy(policy: i32) -> Vec<u8> {
            // Real parcels carry only the interface token, then the args.
            let mut p = Vec::new();
            p.extend_from_slice(&0x8000_0000u32.to_ne_bytes());
            p.extend_from_slice(&u32::MAX.to_ne_bytes());
            p.extend_from_slice(&0x5359_5354u32.to_ne_bytes());
            p.extend_from_slice(&string16("android.media.IAudioService"));
            p.extend_from_slice(&policy.to_ne_bytes());
            p
        }
        let reply = unsafe { make_reply(&transaction(target, 511, &with_policy(3)), 1) };
        assert_eq!(&reply.parcel[4..8], &0i32.to_ne_bytes());
        let reply = unsafe { make_reply(&transaction(target, 613, &[]), 1) };
        assert_eq!(&reply.parcel[4..8], &3i32.to_ne_bytes());
        let reply = unsafe { make_reply(&transaction(target, 511, &with_policy(7)), 1) };
        assert_eq!(&reply.parcel[4..8], &(-2i32).to_ne_bytes());
        let reply = unsafe { make_reply(&transaction(target, 613, &[]), 1) };
        assert_eq!(&reply.parcel[4..8], &3i32.to_ne_bytes());
        let bare_int = 1i32.to_ne_bytes().to_vec();
        let reply = unsafe { make_reply(&transaction(target, 511, &bare_int), 1) };
        assert_eq!(&reply.parcel[4..8], &(-2i32).to_ne_bytes());
        CAPTURE_POLICY.set(1);
    }

    /// `AudioTrack` opens a stream through `trackPlayer` and reads an int
    /// player id from the reply (0 is rejected by `PlayerBase`); the event and
    /// release methods are void. Only the installed codes may answer, and the
    /// track methods must return distinct positive ids.
    #[test]
    fn audio_player_track_methods_return_fresh_ids_only_for_installed_codes() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&AUDIO_PLAYER_TRANSACTIONS, None);
        let target = handle_for("audio");
        // Focus table must exist for the audio branch to run at all.
        let _focus = reset_table(&AUDIO_FOCUS_TRANSACTIONS, None);
        assert!(__pengudroid_binder_set_audio_focus_transactions(
            101, 203, 307, 409, 511, 613
        ));
        for code in [0, 2, 3, 4, 5, 6, 7, 8, 9999] {
            assert_unknown_transaction(unsafe { make_reply(&transaction(target, code, &[]), 1) });
        }
        // trackPlayer=2, playerAttributes=3, playerEvent=4, releasePlayer=5,
        // trackRecorder=6, recorderEvent=7, releaseRecorder=8.
        assert!(unsafe { __pengudroid_binder_set_audio_player_transactions(2, 3, 4, 5, 6, 7, 8) });
        assert!(!unsafe { __pengudroid_binder_set_audio_player_transactions(2, 2, 4, 5, 6, 7, 8) });
        assert!(!unsafe { __pengudroid_binder_set_audio_player_transactions(0, 3, 4, 5, 6, 7, 8) });
        let reply = unsafe { make_reply(&transaction(target, 2, &[]), 1) };
        assert_eq!(reply.flags, 0);
        let first: i32 = i32::from_ne_bytes(reply.parcel[4..8].try_into().unwrap());
        assert!(first > 0, "trackPlayer must not answer id 0: {first}");
        let reply = unsafe { make_reply(&transaction(target, 6, &[]), 1) };
        let second: i32 = i32::from_ne_bytes(reply.parcel[4..8].try_into().unwrap());
        assert!(
            second > 0 && second != first,
            "trackRecorder id {second} must differ from {first}"
        );
        // Void methods answer status-only (the reply is the 4-byte status plus
        // 8-byte-alignment padding).
        for code in [3, 4, 5, 7, 8] {
            let reply = unsafe { make_reply(&transaction(target, code, &[]), 1) };
            assert_eq!(reply.flags, 0);
            assert_eq!(reply.parcel.len(), 8, "code {code} must be void");
            assert_eq!(&reply.parcel[4..8], &0u32.to_ne_bytes());
        }
        // Unknown codes still fall through.
        assert_unknown_transaction(unsafe { make_reply(&transaction(target, 9, &[]), 1) });
    }

    /// `AudioManager.updateAudioPortCache` polls `listAudioPorts` and then
    /// `listAudioPatches` on the audio policy service for the life of the
    /// process. Until this table existed each transaction fell through to an
    /// empty success: the framework read a count out of nothing and logged
    /// `AudioSystem: listAudioPorts … Failed` 1,123 times in a 150 s BBR2 run,
    /// then repeated the same failure for `listAudioPatches`. The reply must be
    /// an empty list rather than a fabricated entry, and only the installed
    /// codes may answer.
    #[test]
    fn audio_policy_lists_no_ports_only_for_the_installed_code() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&AUDIO_POLICY_EMPTY_LISTS, ([0; 4], 0));
        let target = handle_for("media.audio_policy");
        let (ports, patches) = (51u32, 52u32);
        // Uninstalled: the fallthrough stays exactly as it was (status only),
        // so a renamed field degrades to today's behaviour, not to a wrong reply.
        let reply = unsafe { make_reply(&transaction(target, ports, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
        assert_eq!(reply.parcel.len(), 8); // status + padding, never a list
        let set = |codes: &[u32]| unsafe {
            __pengudroid_binder_set_audio_policy_transactions(codes.as_ptr(), codes.len())
        };
        assert!(!unsafe { __pengudroid_binder_set_audio_policy_transactions(std::ptr::null(), 1) });
        assert!(!set(&[]));
        assert!(!set(&[ports, patches, 1, 2, 3]));
        assert!(!set(&[0]));
        assert!(!set(&[0x00ff_fffe]));
        assert!(!set(&[ports, ports])); // duplicates install nothing
        assert_eq!(audio_policy_empty_lists().1, 0);
        assert!(set(&[ports, patches]));
        assert_eq!(audio_policy_empty_lists(), ([ports, patches, 0, 0], 2));
        for code in [ports, patches] {
            let reply = unsafe { make_reply(&transaction(target, code, &[]), 1) };
            assert_eq!(reply.flags, 0);
            assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes()); // AIDL status OK
            assert_eq!(&reply.parcel[4..8], &0u32.to_ne_bytes()); // empty list
            assert_eq!(&reply.parcel[8..12], &0u32.to_ne_bytes()); // generation 0
        }
        // Other audio-policy methods are untouched: `getOutputForAttr` must not
        // be told "no ports" and then be handed a zero handle.
        let reply = unsafe { make_reply(&transaction(target, 900, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(reply.parcel.len(), 8);
        // The codes belong to this Stub only.
        let reply = unsafe { make_reply(&transaction(handle_for("audio"), ports, &[]), 1) };
        assert_unknown_transaction(reply);
    }

    /// `AudioSystem.getAttributesForStreamType` asks the audio policy service
    /// (third installed code) for an `AudioAttributes` typed object; a
    /// status-only reply decodes as null and logs `getAttributesForStreamType
    /// Failed` on every AudioTrack setup in BBR2. The reply must be
    /// `[present=1][marshalled AudioAttributes]` and only when the host
    /// installed a payload — otherwise the fallthrough stays null.
    #[test]
    fn audio_policy_serves_installed_attributes_for_the_third_code() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = reset_table(&AUDIO_POLICY_EMPTY_LISTS, ([0; 4], 0));
        let mut attrs = AUDIO_ATTRIBUTES.lock().unwrap_or_else(|e| e.into_inner());
        let old = std::mem::take(&mut *attrs);
        drop(attrs);
        let target = handle_for("media.audio_policy");
        let (ports, patches, attrs_code) = (51u32, 52u32, 87u32);
        let set = |codes: &[u32]| unsafe {
            __pengudroid_binder_set_audio_policy_transactions(codes.as_ptr(), codes.len())
        };
        assert!(set(&[ports, patches, attrs_code]));
        // No payload installed: the attributes code falls through to null.
        let reply = unsafe { make_reply(&transaction(target, attrs_code, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(reply.parcel.len(), 8); // status + padding, no typed object
                                           // With a payload: status + presence + bytes.
        let payload = [0x11u8, 0x22, 0x33, 0x44, 0x55];
        unsafe { __pengudroid_binder_set_audio_attributes(payload.as_ptr(), payload.len()) };
        let reply = unsafe { make_reply(&transaction(target, attrs_code, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
        assert_eq!(&reply.parcel[4..8], &1u32.to_ne_bytes()); // present
        assert_eq!(&reply.parcel[8..8 + payload.len()], &payload[..]);
        // The empty-list codes still answer the empty list, not the attributes.
        let reply = unsafe { make_reply(&transaction(target, ports, &[]), 1) };
        assert_eq!(&reply.parcel[4..8], &0u32.to_ne_bytes());
        assert_eq!(&reply.parcel[8..12], &0u32.to_ne_bytes());
        // The fourth installed code is getStreamTypeForAttributes: a bare int
        // reply of STREAM_MUSIC (3), never the attributes payload.
        let stream_code = 88u32;
        assert!(set(&[ports, patches, attrs_code, stream_code]));
        let reply = unsafe { make_reply(&transaction(target, stream_code, &[]), 1) };
        assert_eq!(reply.flags, 0);
        assert_eq!(&reply.parcel[..4], &0u32.to_ne_bytes());
        assert_eq!(&reply.parcel[4..8], &3u32.to_ne_bytes());
        assert_eq!(reply.parcel.len(), 8);
        // With only three codes installed the stream code keeps the fallthrough.
        assert!(set(&[ports, patches, attrs_code]));
        let reply = unsafe { make_reply(&transaction(target, stream_code, &[]), 1) };
        assert_eq!(reply.parcel.len(), 8); // status + padding only
        unsafe { __pengudroid_binder_set_audio_attributes(std::ptr::null(), 0) }; // ignored
        *AUDIO_ATTRIBUTES.lock().unwrap_or_else(|e| e.into_inner()) = old;
    }

    /// `Settings.NameValueCache` reads `Bundle.getString("value")` from the
    /// provider's `call` reply, so the reply has to be the Bundle installed for
    /// *that* key — an empty one makes every setting read return null.
    #[test]
    fn settings_answer_the_requested_key() {
        let key = "android_id";
        let value = vec![0xde, 0xad, 0xbe, 0xef];
        // SAFETY: both slices outlive the call.
        unsafe {
            __pengudroid_binder_set_setting(key.as_ptr(), key.len(), value.as_ptr(), value.len());
        }
        let request = |values: &[&str]| {
            let mut data = Vec::new();
            for value in values {
                let units: Vec<u16> = value.encode_utf16().collect();
                data.extend_from_slice(&(units.len() as u32).to_le_bytes());
                data.extend(units.iter().flat_map(|u| u.to_le_bytes()));
                data.extend_from_slice(&[0, 0]);
                while data.len() % 4 != 0 {
                    data.push(0);
                }
            }
            data
        };
        let data = request(&["GET_secure", key]);
        let mut parcel = Vec::new();
        let mut objects = Vec::new();
        provider_reply(ICP_CALL, Some(&data), &mut parcel, &mut objects);
        assert_eq!(parcel, value);

        // A list prefix mentioning a known key must not select its scalar reply.
        let data = request(&["LIST_config", "android_id"]);
        let mut parcel = Vec::new();
        provider_reply(ICP_CALL, Some(&data), &mut parcel, &mut objects);
        assert_eq!(parcel, (-1i32).to_ne_bytes());

        // A key nobody installed must not borrow another key's Bundle.
        let data = request(&["GET_secure", "prefix_android_id_suffix"]);
        let mut parcel = Vec::new();
        provider_reply(ICP_CALL, Some(&data), &mut parcel, &mut objects);
        assert_ne!(parcel, value);
    }

    #[test]
    fn codec2_failed_dispatch_never_synthesizes_a_reply_and_preserves_native_bytes() {
        for code in [1, 2, 3, 4, 5] {
            let tr = transaction(handle_for("codec2"), code, &[]);
            assert_unknown_transaction(codec2_dispatch_reply(&tr, None));
        }
        // An opaque captured native reply must not acquire a fabricated status,
        // codec entry, binder handle or padding from this broker.
        let parcel = vec![0x11, 0x22, 0x33, 0x44, 0x55];
        let offsets = vec![4];
        let tr = transaction(handle_for("codec2"), 3, &[]);
        let reply = codec2_dispatch_reply(&tr, Some((parcel.clone(), offsets.clone())));
        assert_eq!(reply.flags, 0);
        assert_eq!(reply.parcel, parcel);
        assert_eq!(reply.objects, offsets);
    }

    #[test]
    fn codec2_unavailable_never_advertises_or_creates_placeholder_decoders() {
        const CHILD: &str = "PENGUDROID_BINDER_TEST_CODEC2_ABSENT";
        if std::env::var_os(CHILD).is_none() {
            // Isolate the opt-out from parallel tests. It short-circuits the
            // native loader: no Android service, framework or runtime executes.
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "binder::tests::codec2_unavailable_never_advertises_or_creates_placeholder_decoders", "--nocapture"])
                .env(CHILD, "1")
                .env("PENGUDROID_NO_CODEC2_SERVICE", "1")
                .env_remove("PENGUDROID_ROOT")
                .output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        assert!(!crate::codec2::available());
        let target = handle_for("codec2");
        let request = b"android.hardware.media.c2@1.0::IComponentStore\0";
        for code in [1, 2, 3, 4, 5, 9999, 0x0f43_484e] {
            for data in [&[][..], request.as_slice()] {
                assert_unknown_transaction(unsafe {
                    make_reply(&transaction(target, code, data), 1)
                });
            }
        }
        assert!(!SERVICE_HANDLES
            .lock()
            .unwrap()
            .contains_key("codec2_component"));

        // Absence is a successful, typed discovery result, not a transport
        // error: Codec2Client retries a failed manifest query in a tight loop.
        // OMX and unknown interfaces must not receive fabricated handles either.
        for fq in [
            HIDL_COMPONENT_STORE,
            "android.hardware.media.omx@1.0::IOmxStore",
            "unsupported.media.c2@9.0::ICodec2",
        ] {
            let transport = hidl_reply(
                0,
                HIDL_GET_TRANSPORT,
                HIDL_MANAGER_CHAIN[2],
                &[fq, "default"],
            );
            assert_eq!(transport.flags, 0);
            assert!(transport.objects.is_empty());
            assert_eq!(transport.parcel, [0; 8]); // status + padded Transport::EMPTY
            let get = hidl_reply(0, HIDL_GET, HIDL_MANAGER_CHAIN[2], &[fq, "default"]);
            assert_eq!(get.flags, 0);
            assert!(get.objects.is_empty());
            assert_eq!(get.parcel.len(), 4 + 24); // no AIDL stability word
            assert_eq!(&get.parcel[..4], &[0; 4]);
            assert_eq!(&get.parcel[4..8], &BINDER_TYPE_BINDER.to_ne_bytes());
            assert_eq!(&get.parcel[8..], &[0; 20]);
            for (code, token) in [
                (HIDL_LIST_BY_INTERFACE, HIDL_MANAGER_CHAIN[2]),
                (HIDL_LIST_MANIFEST_BY_INTERFACE, HIDL_MANAGER_CHAIN[0]),
            ] {
                assert!(decode_hidl_vec(&hidl_reply(0, code, token, &[fq])).is_empty());
            }
            assert!(!SERVICE_HANDLES.lock().unwrap().contains_key(fq));
        }
        assert_eq!(
            decode_hidl_vec(&hidl_reply(0, HIDL_INTERFACE_CHAIN, HIDL_BASE, &[])),
            HIDL_MANAGER_CHAIN
        );
    }

    fn hidl_reply(target: u32, code: u32, token: &str, args: &[&str]) -> Reply {
        let backing = HidlStrings::new(args);
        let mut data = token.as_bytes().to_vec();
        data.push(0);
        while data.len() % 4 != 0 {
            data.push(0);
        }
        let mut offsets = Vec::new();
        for (index, bytes) in backing.strings.iter().enumerate() {
            let parent = push_buffer_object(
                &mut data,
                &mut offsets,
                0,
                &backing.elements[index] as *const HidlHeader as u64,
                16,
                0,
                0,
            );
            push_buffer_object(
                &mut data,
                &mut offsets,
                1,
                bytes.as_ptr() as u64,
                bytes.len() as u64,
                parent,
                0,
            );
        }
        let mut tr = transaction(target, code, &data);
        tr.offsets_size = (offsets.len() * 8) as u64;
        tr.offsets_ptr = offsets.as_ptr() as u64;
        unsafe { make_reply(&tr, 1) }
    }

    fn hidl_buffer(reply: &Reply, record: usize) -> (u64, u64, u64, u64) {
        assert_eq!(reply.flags, 0);
        assert_eq!(&reply.parcel[..4], &[0; 4]);
        let at = 4 + record * 40;
        let bytes = &reply.parcel[at..at + 40];
        assert_eq!(&bytes[..4], &0x7074_2a85u32.to_ne_bytes());
        assert_eq!(&bytes[4..8], &u32::from(record != 0).to_ne_bytes());
        let word = |offset| u64::from_ne_bytes(bytes[offset..offset + 8].try_into().unwrap());
        let data = word(8);
        if data != 0 {
            assert!(reply.objects.contains(&(at as u64)));
        } else {
            assert!(!reply.objects.contains(&(at as u64)));
        }
        (data, word(16), word(24), word(32))
    }

    fn decode_hidl_vec(reply: &Reply) -> Vec<String> {
        let (root, length, _, _) = hidl_buffer(reply, 0);
        assert_ne!(root, 0);
        assert_eq!(length, 16);
        let header = unsafe { &*(root as *const HidlHeader) };
        assert_eq!(header.owns_buffer, 0);
        assert!(header.size <= 4);
        let count = header.size as usize;
        let (array, length, parent, offset) = hidl_buffer(reply, 1);
        assert_eq!(
            (array, length, parent, offset),
            (header.data, (count * 16) as u64, 0, 0)
        );
        assert_eq!(reply.parcel.len(), 4 + (2 + count) * 40);
        if count == 0 {
            assert_eq!(array, 0);
            assert_eq!(reply.objects, [4]);
            return Vec::new();
        }
        assert_eq!(reply.objects.len(), count + 2);
        let elements = unsafe { std::slice::from_raw_parts(array as *const HidlHeader, count) };
        elements
            .iter()
            .enumerate()
            .map(|(index, element)| {
                let (ptr, length, parent, offset) = hidl_buffer(reply, index + 2);
                assert_eq!(
                    (ptr, length, parent, offset),
                    (
                        element.data,
                        element.size as u64 + 1,
                        1,
                        (index * 16) as u64
                    )
                );
                assert_eq!(element.owns_buffer, 0);
                let bytes =
                    unsafe { std::slice::from_raw_parts(ptr as *const u8, length as usize) };
                assert_eq!(bytes.last(), Some(&0));
                std::str::from_utf8(&bytes[..bytes.len() - 1])
                    .unwrap()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn hidl_manager_self_lookup_routes_every_version_to_the_same_dispatcher() {
        let mut target = None;
        for version in &HIDL_MANAGER_CHAIN[..3] {
            let reply = hidl_reply(0, HIDL_GET, HIDL_MANAGER_CHAIN[2], &[version, "default"]);
            assert_eq!(reply.flags, 0);
            assert_eq!(reply.parcel.len(), 28); // status + HIDL binder, no stability
            assert_eq!(reply.objects, [4]);
            assert_eq!(&reply.parcel[4..8], &BINDER_TYPE_HANDLE.to_ne_bytes());
            let handle = u32::from_ne_bytes(reply.parcel[12..16].try_into().unwrap());
            assert_ne!(handle, 0);
            assert_eq!(*target.get_or_insert(handle), handle);
            assert_eq!(
                name_for_handle(handle).as_deref(),
                Some(HIDL_MANAGER_HANDLE)
            );
            for at in [0, handle] {
                let chain = hidl_reply(at, HIDL_INTERFACE_CHAIN, HIDL_BASE, &[]);
                assert_eq!(decode_hidl_vec(&chain), HIDL_MANAGER_CHAIN);
                let ping = hidl_reply(at, HIDL_PING, HIDL_BASE, &[]);
                assert_eq!(ping.parcel, [0; 4]);
                assert!(ping.objects.is_empty());
                let transport = hidl_reply(
                    at,
                    HIDL_GET_TRANSPORT,
                    HIDL_MANAGER_CHAIN[2],
                    &[version, "default"],
                );
                assert_eq!(transport.parcel, [0, 0, 0, 0, 1, 0, 0, 0]);
                let registered = hidl_reply(
                    at,
                    HIDL_LIST_BY_INTERFACE,
                    HIDL_MANAGER_CHAIN[2],
                    &[version],
                );
                assert_eq!(decode_hidl_vec(&registered), ["default"]);
                let declared = hidl_reply(
                    at,
                    HIDL_LIST_MANIFEST_BY_INTERFACE,
                    HIDL_MANAGER_CHAIN[0],
                    &[version],
                );
                assert_eq!(decode_hidl_vec(&declared), ["default"]);
            }
        }
    }

    #[test]
    fn hidl_descriptor_is_a_string_not_a_vector_or_aidl_descriptor() {
        let reply = hidl_reply(0, HIDL_INTERFACE_DESCRIPTOR, HIDL_BASE, &[]);
        let (header, length, _, _) = hidl_buffer(&reply, 0);
        assert_eq!(length, 16);
        let header = unsafe { &*(header as *const HidlHeader) };
        let (data, length, parent, offset) = hidl_buffer(&reply, 1);
        assert_eq!(
            (data, length, parent, offset),
            (header.data, header.size as u64 + 1, 0, 0)
        );
        let bytes = unsafe { std::slice::from_raw_parts(data as *const u8, length as usize) };
        assert_eq!(&bytes[..bytes.len() - 1], HIDL_MANAGER_CHAIN[0].as_bytes());
        assert_eq!(bytes.last(), Some(&0));
        assert_eq!(reply.objects, [4, 44]);
        assert_unknown_transaction(hidl_reply(0, INTERFACE_TRANSACTION, HIDL_BASE, &[]));
    }

    #[test]
    fn hidl_discovery_rejects_wrong_tokens_and_malformed_arguments() {
        for code in [
            HIDL_GET,
            HIDL_GET_TRANSPORT,
            HIDL_LIST_BY_INTERFACE,
            HIDL_LIST_MANIFEST_BY_INTERFACE,
            HIDL_INTERFACE_CHAIN,
            HIDL_PING,
        ] {
            assert_unknown_transaction(hidl_reply(0, code, "wrong.interface", &[]));
        }
        assert_unknown_transaction(hidl_reply(0, HIDL_GET, HIDL_MANAGER_CHAIN[2], &[]));
        assert_unknown_transaction(hidl_reply(
            0,
            HIDL_GET,
            HIDL_MANAGER_CHAIN[2],
            &[HIDL_MANAGER_CHAIN[0]],
        ));
        assert_unknown_transaction(hidl_reply(
            0,
            HIDL_LIST_MANIFEST_BY_INTERFACE,
            HIDL_MANAGER_CHAIN[2],
            &[HIDL_MANAGER_CHAIN[0]],
        ));
        for instance in ["", "missing", "default_extra"] {
            let reply = hidl_reply(
                0,
                HIDL_GET_TRANSPORT,
                HIDL_MANAGER_CHAIN[2],
                &[HIDL_MANAGER_CHAIN[0], instance],
            );
            assert_eq!(reply.parcel, [0; 8]);
        }
        assert_unknown_transaction(hidl_reply(0, 9999, HIDL_MANAGER_CHAIN[2], &[]));
    }

    #[test]
    fn hidl_manager_repeated_queries_reuse_finite_backing_storage() {
        for (code, token, args) in [
            (HIDL_INTERFACE_CHAIN, HIDL_BASE, &[][..]),
            (HIDL_INTERFACE_DESCRIPTOR, HIDL_BASE, &[][..]),
            (
                HIDL_LIST_MANIFEST_BY_INTERFACE,
                HIDL_MANAGER_CHAIN[0],
                &["unknown.interface"][..],
            ),
            (
                HIDL_LIST_MANIFEST_BY_INTERFACE,
                HIDL_MANAGER_CHAIN[0],
                &HIDL_MANAGER_CHAIN[..1],
            ),
        ] {
            let baseline = hidl_reply(0, code, token, args);
            for _ in 0..1024 {
                let reply = hidl_reply(0, code, token, args);
                // Identical embedded addresses as well as identical payloads:
                // no freshly leaked header/array/strings for every query.
                assert_eq!(reply.parcel, baseline.parcel);
                assert_eq!(reply.objects, baseline.objects);
            }
        }
    }

    #[test]
    fn replies_survive_more_than_sixteen_binder_callers() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut mapping = vec![0u8; MAP_SIZE as usize];
        let _restore = reset_table(
            &TRANSFER, TransferArea::new(mapping.as_mut_ptr() as usize, mapping.len()),
        );
        // Keep all Parcels live, but serialize writes to detect aliasing without a data race.
        let mut parcels = Vec::new();
        for n in 1..=32u8 {
            parcels.push(std::thread::spawn(move || {
                let reply = Reply { parcel: vec![n; 257], objects: vec![8], flags: 0 };
                unsafe { place_reply(&reply).unwrap() }
            }).join().unwrap());
        }
        let first = parcels[0].0;
        for (i, (data, offsets)) in parcels.into_iter().enumerate() {
            assert_eq!(offsets, data + 264);
            assert_eq!(unsafe { *(data as *const u8) }, (i + 1) as u8);
            assert_eq!(unsafe { (offsets as *const u64).read_unaligned() }, 8);
        }

        let mut write = BC_FREE_BUFFER.to_ne_bytes().to_vec();
        write.extend_from_slice(&first.to_ne_bytes());
        let mut wr = WriteRead {
            write_size: write.len() as u64,
            write_buffer: write.as_ptr() as u64,
            ..WriteRead::default()
        };
        assert_eq!(unsafe { handle_write_read(&mut wr) }, 0);
        let mut area = TRANSFER.lock().unwrap();
        assert_eq!(area.live.len(), 31);
        assert_eq!(area.reserve(272), Some(first as usize));
    }

    #[test]
    fn transfer_exhaustion_preserves_outstanding_parcels() {
        let mut area = TransferArea::new(1024, 24);
        assert_eq!(area.reserve(0), Some(1024));
        assert_eq!(area.reserve(9), Some(1032));
        assert_eq!(area.reserve(1), None);
        area.live.remove(&1024);
        assert_eq!(area.reserve(9), None);
        assert_eq!(area.reserve(8), Some(1024));
    }

    #[test]
    fn binder_loan_failure_is_explicit_and_short_reads_do_not_leak() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut mapping = [0u64; 1];
        let _restore = reset_table(
            &TRANSFER,
            TransferArea::new(mapping.as_mut_ptr() as usize, std::mem::size_of_val(&mapping)),
        );
        let data = service_request("android.gui.ISurfaceComposer", "");
        let tr = transaction(handle_for("SurfaceFlingerAIDL"), 9999, &data);
        let mut write = BC_TRANSACTION.to_ne_bytes().to_vec();
        push_transaction(&mut write, &tr);
        let mut read = [0u8; 128];
        let mut wr = WriteRead {
            write_size: write.len() as u64,
            write_buffer: write.as_ptr() as u64,
            read_size: 4,
            read_buffer: read.as_mut_ptr() as u64,
            ..WriteRead::default()
        };
        assert_eq!(unsafe { handle_write_read(&mut wr) }, -1);
        assert!(TRANSFER.lock().unwrap().live.is_empty());
        wr.read_size = read.len() as u64;
        wr.write_consumed = 0;
        assert_eq!(unsafe { handle_write_read(&mut wr) }, 0);
        assert_eq!(read[4..8], BR_REPLY.to_ne_bytes());
        wr.write_consumed = 0;
        wr.read_consumed = 0;
        assert_eq!(unsafe { handle_write_read(&mut wr) }, 0);
        assert_eq!(read[4..8], BR_FAILED_REPLY.to_ne_bytes());
        assert_eq!(wr.read_consumed, 8);
        assert_eq!(TRANSFER.lock().unwrap().live.len(), 1);
    }

    #[test]
    fn unknown_transaction_is_a_transport_status_not_an_aidl_exception() {
        let _serial = CONTRACT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let data = service_request("android.gui.ISurfaceComposer", "");
        let tr = transaction(handle_for("SurfaceFlingerAIDL"), 9999, &data);
        let mut write = Vec::new();
        push_u32(&mut write, BC_TRANSACTION);
        push_transaction(&mut write, &tr);
        let mut read = vec![0u8; 256];
        let mut mapping = vec![0u8; MAP_SIZE as usize];
        let _restore = reset_table(
            &TRANSFER, TransferArea::new(mapping.as_mut_ptr() as usize, mapping.len()),
        );
        let mut wr = WriteRead {
            write_size: write.len() as u64,
            write_buffer: write.as_ptr() as u64,
            read_size: read.len() as u64,
            read_buffer: read.as_mut_ptr() as u64,
            ..WriteRead::default()
        };
        let rc = unsafe { handle_write_read(&mut wr) };
        let response = unsafe { transaction_at(read.as_ptr() as u64, 8) };
        let status = response
            .data_ptr
            .checked_sub(mapping.as_ptr() as u64)
            .and_then(|at| mapping.get(at as usize..at as usize + 4))
            .map(|bytes| i32::from_ne_bytes(bytes.try_into().unwrap()));
        assert_eq!(rc, 0);
        assert_eq!(wr.write_consumed, write.len() as u64);
        assert_eq!(
            wr.read_consumed,
            8 + std::mem::size_of::<TransactionData>() as u64
        );
        assert_eq!(&read[..4], &BR_TRANSACTION_COMPLETE.to_ne_bytes());
        assert_eq!(&read[4..8], &BR_REPLY.to_ne_bytes());
        assert_eq!(response.flags, TF_STATUS_CODE);
        assert_eq!(response.data_size, 4);
        assert_eq!(response.offsets_size, 0);
        assert_eq!(status, Some(UNKNOWN_TRANSACTION));
    }

    /// A one-way transaction must still be acknowledged.
    ///
    /// libbinder calls `waitForResponse(nullptr, nullptr)` for `TF_ONE_WAY` and
    /// finishes on `BR_TRANSACTION_COMPLETE`; emitting nothing leaves it looping
    /// in `talkWithDriver` forever.
    #[test]
    fn one_way_transactions_get_only_a_completion() {
        let mut write = Vec::new();
        write.extend_from_slice(&BC_TRANSACTION.to_ne_bytes());
        let tr = TransactionData {
            flags: TF_ONE_WAY,
            ..TransactionData::default()
        };
        // SAFETY: `TransactionData` is plain old data.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &tr as *const TransactionData as *const u8,
                std::mem::size_of::<TransactionData>(),
            )
        };
        write.extend_from_slice(bytes);

        let mut read = vec![0u8; 256];
        let mut wr = WriteRead {
            write_size: write.len() as u64,
            write_buffer: write.as_ptr() as u64,
            read_size: read.len() as u64,
            read_buffer: read.as_mut_ptr() as u64,
            ..WriteRead::default()
        };
        // SAFETY: both buffers outlive the call and are sized as declared.
        let rc = unsafe { handle_write_read(&mut wr) };
        assert_eq!(rc, 0);
        assert_eq!(wr.write_consumed, write.len() as u64);
        assert_eq!(wr.read_consumed, 4, "only the completion command");
        let cmd = u32::from_ne_bytes(read[0..4].try_into().unwrap());
        assert_eq!(cmd, BR_TRANSACTION_COMPLETE);
    }

    #[test]
    fn parses_a_misaligned_transaction() {
        // Binder puts the struct right after a 4-byte command code, so every
        // u64 field lands on a 4-byte boundary. Reading it through a typed
        // pointer aborted the process the first time a real transaction came in.
        let mut buf = vec![0u8; 4 + std::mem::size_of::<TransactionData>() + 4];
        let data = TransactionData {
            target_handle: 0,
            _pad0: 0,
            cookie: 0,
            code: 0x5f61_6374,
            flags: 0,
            sender_pid: 1,
            sender_euid: 2,
            data_size: 8,
            offsets_size: 0,
            data_ptr: 0,
            offsets_ptr: 0,
        };
        unsafe {
            std::ptr::write_unaligned(buf.as_mut_ptr().add(4) as *mut TransactionData, data);
        }
        let base = buf.as_ptr() as u64;
        // Start at 4: the command code occupies the first word.
        let parsed = unsafe { transaction_at(base, 4) };
        assert_eq!(parsed.code, 0x5f61_6374);
        assert_eq!(parsed.data_size, 8);
        assert_eq!(parsed.sender_pid, 1);
    }
}

/// `android::hardware::Parcel::readEmbeddedBuffer(size, handle, parentHandle,
/// parentOffset, out)`.
///
/// The non-nullable twin of `readNullableEmbeddedBuffer`; it has its own
/// implementation, so it needs its own interposer to trace the reads.
#[no_mangle]
pub unsafe extern "C" fn _ZNK7android8hardware6Parcel18readEmbeddedBufferEmPmmmPPKv(
    this: *mut c_void,
    size: usize,
    handle: *mut usize,
    parent_handle: usize,
    parent_offset: usize,
    out: *mut *const c_void,
) -> i32 {
    type F = unsafe extern "C" fn(
        *mut c_void,
        usize,
        *mut usize,
        usize,
        usize,
        *mut *const c_void,
    ) -> i32;
    let next: Option<F> =
        crate::rootfs::next(b"_ZNK7android8hardware6Parcel18readEmbeddedBufferEmPmmmPPKv\0");
    let rc = match next {
        Some(f) => f(this, size, handle, parent_handle, parent_offset, out),
        None => -22,
    };
    if trace_enabled() {
        diag(&format!(
            "[binder]   readEmbeddedBuffer size={size} parent={parent_handle} parentOffset={parent_offset} rc={rc}\n"
        ));
    }
    rc
}

/// `android::hardware::Parcel::readNullableEmbeddedBuffer(size, handle,
/// parentOffset, offset, out)`.
///
/// Interposed only to trace the size the HIDL reader expects for each embedded
/// object; `PENGUDROID_TRACE_BINDER=1` prints it.
#[no_mangle]
pub unsafe extern "C" fn _ZNK7android8hardware6Parcel26readNullableEmbeddedBufferEmPmmmPPKv(
    this: *mut c_void,
    size: usize,
    handle: *mut usize,
    parent_offset: usize,
    offset: usize,
    out: *mut *const c_void,
) -> i32 {
    type F = unsafe extern "C" fn(
        *mut c_void,
        usize,
        *mut usize,
        usize,
        usize,
        *mut *const c_void,
    ) -> i32;
    let next: Option<F> = crate::rootfs::next(
        b"_ZNK7android8hardware6Parcel26readNullableEmbeddedBufferEmPmmmPPKv\0",
    );
    let rc = match next {
        Some(f) => f(this, size, handle, parent_offset, offset, out),
        None => -22,
    };
    if trace_enabled() {
        diag(&format!(
            "[binder]   readNullableEmbeddedBuffer size={size} parentOffset={parent_offset} offset={offset} rc={rc}\n"
        ));
    }
    rc
}
