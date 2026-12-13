//! Aurora NFC reader bridge. Only the application's foreground reader session
//! can acquire a TagClassic object; no settings, raw NFC-A, HCE or writes.
use crate::jni::{JClass, JNativeMethod, JObject, JValue, JniEnv};
use async_io::Async;
use std::collections::HashMap;
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use zbus::address::transport::{Transport, UnixSocket};
use zbus::blocking::{Connection, Proxy, connection::Builder};
use zbus::connection::socket::{ReadHalf, Socket, Split, WriteHalf};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

const SERVICE: &str = "org.sailfishos.nfc.daemon";
const DAEMON: &str = "org.sailfishos.nfc.Daemon";
const ADAPTER: &str = "org.sailfishos.nfc.Adapter";
const TAG: &str = "org.sailfishos.nfc.Tag";
const CLASSIC: &str = "org.sailfishos.nfc.TagClassic";
const DEX: &[u8] = include_bytes!("../../../runtime/nfc/classes.dex");
const BRIDGE: &str = "org.pengudroid.runtime.NfcBridge";
const OFF: u8 = 1;
const ON: u8 = 3;
const READER_WRITER: u32 = 2;
static HOST_ACTIVE: AtomicBool = AtomicBool::new(false);
static BACKEND: OnceLock<Mutex<Backend>> = OnceLock::new();

type Params = HashMap<String, OwnedValue>;
type AdapterState = (
    i32,
    bool,
    bool,
    u32,
    u32,
    bool,
    Vec<OwnedObjectPath>,
    Vec<OwnedObjectPath>,
);
type TagDetails = (
    i32,
    bool,
    u32,
    u32,
    u32,
    Vec<String>,
    Vec<OwnedObjectPath>,
    Params,
);

struct TagMetadata {
    uid: Vec<u8>,
    sak: u8,
    atqa: Vec<u8>,
}

impl TagMetadata {
    fn parse(details: TagDetails) -> Option<Self> {
        let (_, present, technology, _, _, interfaces, _, mut params) = details;
        if !present || technology != 1 || !interfaces.iter().any(|name| name == CLASSIC) {
            return None;
        }
        let uid = Vec::<u8>::try_from(params.remove("NFCID1")?).ok()?;
        if !matches!(uid.len(), 4 | 7 | 10) {
            return None;
        }
        // nfcd exposes SEL_RES as a D-Bus byte, not a byte array.
        let sak = u8::try_from(params.remove("SEL_RES")?).ok()?;
        // SAK must describe a Classic type the Android framework understands.
        if !matches!(
            sak,
            0x01 | 0x08 | 0x09 | 0x10 | 0x11 | 0x18 | 0x19 | 0x28 | 0x38 | 0x88 | 0x98 | 0xb8
        ) {
            return None;
        }
        let atqa = params
            .remove("SENS_RES")
            .and_then(|v| Vec::<u8>::try_from(v).ok())
            .filter(|v| v.len() == 2)
            .unwrap_or_default();
        Some(Self { uid, sak, atqa })
    }
}

struct TagState {
    path: OwnedObjectPath,
    handle: i32,
    meta: TagMetadata,
    acquired: bool,
    reported: u8, // report the first connect, authentication and read result per tag
}

impl TagState {
    fn report_once(&mut self, bit: u8, operation: &str, failure: Option<&str>, elapsed_ms: u128) {
        if self.reported & bit == 0 {
            self.reported |= bit;
            if let Some(reason) = failure {
                println!("nfc: Classic {operation} failed ({reason}; {elapsed_ms} ms)");
            } else {
                println!("nfc: Classic {operation} ok");
            }
        }
    }
}

struct Backend {
    connection: Connection,
    adapter: OwnedObjectPath,
    tag: Option<TagState>,
    mode: Option<u32>,
    next_handle: i32,
}

// Aurora 5.1's Sailjail xdg-dbus-proxy does not accept a pipelined
// NEGOTIATE_UNIX_FD + BEGIN. NFC exchanges only byte arrays and scalars, so
// keep all of Sailjail's bus policy while omitting unneeded FD negotiation.
#[derive(Debug)]
struct NoFdRead(<Async<UnixStream> as Socket>::ReadHalf);

#[async_trait::async_trait]
impl ReadHalf for NoFdRead {
    async fn recvmsg(&mut self, data: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
        self.0.recvmsg(data).await
    }
}

#[derive(Debug)]
struct NoFdWrite(<Async<UnixStream> as Socket>::WriteHalf);

#[async_trait::async_trait]
impl WriteHalf for NoFdWrite {
    async fn sendmsg(&mut self, data: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<usize> {
        if !fds.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "NFC needs no FDs",
            ));
        }
        self.0.sendmsg(data, fds).await
    }

    async fn close(&mut self) -> io::Result<()> {
        self.0.close().await
    }
}

struct NoFdSocket(Async<UnixStream>);
impl Socket for NoFdSocket {
    type ReadHalf = NoFdRead;
    type WriteHalf = NoFdWrite;

    fn split(self) -> Split<Self::ReadHalf, Self::WriteHalf> {
        let (reader, writer) = self.0.split().take();
        Split::new(NoFdRead(reader), NoFdWrite(writer))
    }
}

fn connect_system_bus() -> zbus::Result<Connection> {
    let address = zbus::Address::system()?;
    let Transport::Unix(unix) = address.transport() else {
        return Err(zbus::Error::Unsupported);
    };
    let UnixSocket::File(path) = unix.path() else {
        return Err(zbus::Error::Unsupported);
    };
    let stream = Async::new(UnixStream::connect(path).map_err(zbus::Error::from)?)
        .map_err(zbus::Error::from)?;
    Builder::socket(NoFdSocket(stream))
        .method_timeout(Duration::from_millis(650))
        .build()
}

impl Backend {
    fn new() -> zbus::Result<Self> {
        let connection = connect_system_bus()?;
        let daemon = Proxy::new(&connection, SERVICE, "/", DAEMON)?;
        let adapters: Vec<OwnedObjectPath> = daemon.call("GetAdapters", &())?;
        let adapter = adapters
            .into_iter()
            .next()
            .ok_or_else(|| zbus::Error::Failure("no NFC adapter".into()))?;
        let backend = Self {
            connection: connection.clone(),
            adapter,
            tag: None,
            mode: None,
            next_handle: 1,
        };
        // Verify that the sandbox can actually read the adapter before advertising NFC.
        backend.adapter_state()?;
        Ok(backend)
    }

    fn adapter_state(&self) -> zbus::Result<AdapterState> {
        Proxy::new(&self.connection, SERVICE, self.adapter.as_str(), ADAPTER)?.call("GetAll2", &())
    }

    fn tag_proxy<'a>(&'a self, path: &'a OwnedObjectPath) -> zbus::Result<Proxy<'a>> {
        Proxy::new(&self.connection, SERVICE, path.as_str(), TAG)
    }

    fn release_tag(&self, tag: &mut TagState) {
        if std::mem::take(&mut tag.acquired) {
            if let Ok(proxy) = self.tag_proxy(&tag.path) {
                let _: zbus::Result<()> = proxy.call("Release", &());
            }
        }
    }

    fn stop_scanning(&mut self) {
        if let Some(mut tag) = self.tag.take() {
            self.release_tag(&mut tag);
        }
        if let Some(mode) = self.mode.take() {
            if let Ok(daemon) = Proxy::new(&self.connection, SERVICE, "/", DAEMON) {
                let _: zbus::Result<()> = daemon.call("ReleaseMode", &(mode,));
            }
        }
    }

    // Snapshot encoding consumed by NfcBridge: state, LE handle, SAK, UID and ATQA lengths, bytes.
    fn snapshot(&mut self, scan: bool) -> Vec<u8> {
        let Ok((_, enabled, powered, _, _, present, paths, _)) = self.adapter_state() else {
            self.stop_scanning();
            return vec![OFF];
        };
        let on = enabled && powered;
        let state = if on { ON } else { OFF };
        if !on || !scan || !HOST_ACTIVE.load(Ordering::Acquire) {
            self.stop_scanning();
            return vec![state];
        }
        if self.mode.is_none() {
            if let Ok(daemon) = Proxy::new(&self.connection, SERVICE, "/", DAEMON) {
                self.mode = daemon.call("RequestMode", &(READER_WRITER, 0u32)).ok();
                if self.mode.is_some() {
                    println!("nfc: Aurora reader session active");
                }
            }
        }
        if self.mode.is_none() {
            return vec![state];
        }
        if self
            .tag
            .as_ref()
            .is_some_and(|tag| !present || !paths.contains(&tag.path))
        {
            if let Some(mut tag) = self.tag.take() {
                self.release_tag(&mut tag);
            }
        }
        if present && self.tag.is_none() {
            for path in paths {
                let Ok(proxy) = self.tag_proxy(&path) else {
                    continue;
                };
                let Ok(details) = proxy.call("GetAll3", &()) else {
                    continue;
                };
                let Some(meta) = TagMetadata::parse(details) else {
                    continue;
                };
                drop(proxy);
                let handle = self.next_handle;
                self.next_handle = self.next_handle.checked_add(1).unwrap_or(1);
                self.tag = Some(TagState {
                    path,
                    handle,
                    meta,
                    acquired: false,
                    reported: 0,
                });
                println!("nfc: detected MIFARE Classic tag");
                break;
            }
        }
        let mut bytes = vec![state];
        if let Some(tag) = &self.tag {
            bytes.extend_from_slice(&tag.handle.to_le_bytes());
            bytes.extend_from_slice(&[
                tag.meta.sak,
                tag.meta.uid.len() as u8,
                tag.meta.atqa.len() as u8,
            ]);
            bytes.extend_from_slice(&tag.meta.uid);
            bytes.extend_from_slice(&tag.meta.atqa);
        }
        bytes
    }

    fn command(&mut self, handle: i32, action: i32, input: Option<Vec<u8>>) -> Option<Vec<u8>> {
        if !HOST_ACTIVE.load(Ordering::Acquire) || self.mode.is_none() {
            return None;
        }
        let mut tag = self.tag.take()?;
        let result = if tag.handle == handle {
            let operation = match (action, input.as_deref().and_then(|bytes| bytes.first())) {
                (1, _) => Some((1, "connect")),
                (3, Some(0x60 | 0x61)) => Some((2, "authenticate")),
                (3, Some(0x30)) => Some((4, "read block")),
                _ => None,
            };
            let start = std::time::Instant::now();
            let result = self.tag_command(&mut tag, action, input);
            if let Some((bit, name)) = operation {
                tag.report_once(
                    bit,
                    name,
                    result.as_ref().err().copied(),
                    start.elapsed().as_millis(),
                );
            }
            result.ok()
        } else {
            None
        };
        self.tag = Some(tag);
        result
    }

    fn tag_command(
        &self,
        tag: &mut TagState,
        action: i32,
        input: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, &'static str> {
        if action == 2 {
            self.release_tag(tag);
            return Ok(Vec::new());
        }
        let proxy = self.tag_proxy(&tag.path).map_err(|_| "no tag proxy")?;
        if !proxy
            .call::<_, _, bool>("GetPresent", &())
            .map_err(|_| "presence query")?
        {
            return Err("tag not present");
        }
        match action {
            4 => return Ok(Vec::new()),
            1 => (),
            3 if input.as_deref().is_some_and(classic_read_command) => (),
            _ => return Err("command not allowed"),
        }
        if !tag.acquired {
            // Authentication and the following block reads share an RF session.
            // Unlike Acquire2, Acquire keeps rf-level presence checks out of
            // that sequence; an intervening Classic reactivation resets it.
            proxy
                .call::<_, _, ()>("Acquire", &(false,))
                .map_err(|_| "cannot acquire tag")?;
            tag.acquired = true;
        }
        if action == 1 {
            return Ok(Vec::new());
        }
        if !HOST_ACTIVE.load(Ordering::Acquire) {
            return Err("window not active");
        }
        proxy
            .call("Transceive", &(input.ok_or("missing command")?,))
            .map_err(|error| match error {
                zbus::Error::MethodError(name, detail, _) => {
                    transceive_failure(name.as_str(), detail.as_deref())
                }
                zbus::Error::InvalidReply => "invalid D-Bus reply",
                _ => "D-Bus I/O error",
            })
    }
}

// Only fixed labels may reach the log: method errors might echo their input.
fn transceive_failure(name: &str, detail: Option<&str>) -> &'static str {
    match (name, detail) {
        ("org.sailfishos.nfc.Error.Failed", Some("Failed to send data to the target")) => {
            "nfcd could not send command"
        }
        ("org.sailfishos.nfc.Error.Failed", Some("Transmission failed")) => {
            "nfcd reported RF transmission failure"
        }
        ("org.sailfishos.nfc.Error.Failed", _) => "nfcd transmission error",
        ("org.freedesktop.DBus.Error.AccessDenied" | "org.sailfishos.nfc.Error.AccessDenied", _) => {
            "access denied"
        }
        ("org.freedesktop.DBus.Error.InvalidArgs", _) => "invalid D-Bus arguments",
        ("org.freedesktop.DBus.Error.UnknownMethod", _) => "Transceive not available",
        ("org.freedesktop.DBus.Error.NoReply", _) => "D-Bus reply timed out",
        _ => "Transceive rejected",
    }
}

fn classic_read_command(data: &[u8]) -> bool {
    matches!(
        (data.first(), data.len()),
        (Some(0x30), 2) | (Some(0x60 | 0x61), 12)
    )
}

pub(super) fn set_host_active(active: bool) {
    HOST_ACTIVE.store(active, Ordering::Release);
}

fn bytes(env: JniEnv, data: &[u8]) -> JObject {
    let Some(array) = env.new_byte_array(data.len() as i32) else {
        return std::ptr::null_mut();
    };
    env.set_byte_array_region(array, 0, data);
    array
}

unsafe extern "C" fn snapshot(env: *mut libc::c_void, _: JClass, scan: u8) -> JObject {
    let Some(mut backend) = BACKEND.get().and_then(|backend| backend.lock().ok()) else {
        return std::ptr::null_mut();
    };
    bytes(JniEnv(env), &backend.snapshot(scan != 0))
}

unsafe extern "C" fn command(
    env: *mut libc::c_void,
    _: JClass,
    handle: i32,
    action: i32,
    input: JObject,
) -> JObject {
    let env = JniEnv(env);
    let input = (!input.is_null() && env.array_length(input) <= 12)
        .then(|| env.byte_array_copy(input))
        .flatten();
    let reply = BACKEND
        .get()
        .and_then(|backend| backend.lock().ok())
        .and_then(|mut backend| backend.command(handle, action, input));
    reply.map_or(std::ptr::null_mut(), |reply| bytes(env, &reply))
}

unsafe extern "C" fn deliver_intent(
    env: *mut libc::c_void,
    _: JClass,
    intent: JObject,
    target: JObject,
) -> u8 {
    if !HOST_ACTIVE.load(Ordering::Acquire) || target.is_null() || intent.is_null() {
        return 0;
    }
    let env = JniEnv(env);
    let delivered = env
        .get_string(target)
        .and_then(|target| crate::apphost::deliver_nfc_intent(&env, intent, &target))
        .is_some();
    if !delivered {
        env.describe_exception();
        env.exception_clear();
    }
    println!(
        "nfc: foreground tag intent {}",
        if delivered {
            "delivered"
        } else {
            "not delivered"
        }
    );
    u8::from(delivered)
}

fn install_service(env: &JniEnv, package: &str) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let manager = env.find_class("android/os/ServiceManager")?;
    let cache_id = env.static_field_id(manager, "sCache", "Ljava/util/Map;")?;
    let cache = env.static_object_field(manager, cache_id);
    if cache.is_null() {
        return None;
    }
    let map = env.find_class("java/util/Map")?;
    let put = env.method_id(
        map,
        "put",
        "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
    )?;

    let class_loader = env.find_class("java/lang/ClassLoader")?;
    let system = env.static_method_id(
        class_loader,
        "getSystemClassLoader",
        "()Ljava/lang/ClassLoader;",
    )?;
    let parent = env.call_static_object(class_loader, system, &[])?;
    let buffer_class = env.find_class("java/nio/ByteBuffer")?;
    let wrap = env.static_method_id(buffer_class, "wrap", "([B)Ljava/nio/ByteBuffer;")?;
    let buffer = env.call_static_object(
        buffer_class,
        wrap,
        &[JValue {
            l: bytes(*env, DEX),
        }],
    )?;
    let dex_loader = env.find_class("dalvik/system/InMemoryDexClassLoader")?;
    let ctor = env.method_id(
        dex_loader,
        "<init>",
        "(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V",
    )?;
    let loader = env.new_object(
        dex_loader,
        ctor,
        &[JValue { l: buffer }, JValue { l: parent }],
    )?;
    let load = env.method_id(
        class_loader,
        "loadClass",
        "(Ljava/lang/String;)Ljava/lang/Class;",
    )?;
    let class = env.call_object(
        loader,
        load,
        &[JValue {
            l: env.new_string(BRIDGE),
        }],
    )?;
    if !env.register_natives(
        class,
        &[
            JNativeMethod::new(c"snapshot", c"(Z)[B", snapshot as *mut _),
            JNativeMethod::new(c"command", c"(II[B)[B", command as *mut _),
            JNativeMethod::new(
                c"deliverIntent",
                c"(Landroid/content/Intent;Ljava/lang/String;)Z",
                deliver_intent as *mut _,
            ),
        ],
    ) {
        return None;
    }
    let create =
        env.static_method_id(class, "create", "(Ljava/lang/String;)Landroid/os/IBinder;")?;
    let binder = env.call_static_object(
        class,
        create,
        &[JValue {
            l: env.new_string(package),
        }],
    )?;
    if binder.is_null() {
        return None;
    }
    env.call_object(
        cache,
        put,
        &[
            JValue {
                l: env.new_string("nfc"),
            },
            JValue { l: binder },
        ],
    )?;
    Some(())
}

pub(super) fn install(env: &JniEnv, package: &str, declared: bool) -> bool {
    if !declared
        || std::env::var_os("PENGUDROID_QT_HOST").as_deref() != Some(std::ffi::OsStr::new("1"))
    {
        return false;
    }
    let backend = match Backend::new() {
        Ok(backend) => backend,
        Err(error) => {
            eprintln!("nfc: Aurora adapter unavailable: {error}");
            return false;
        }
    };
    if BACKEND.set(Mutex::new(backend)).is_err() || install_service(env, package).is_none() {
        env.describe_exception();
        env.exception_clear();
        eprintln!("nfc: Android reader service could not be installed");
        return false;
    }
    println!("nfc: installed Aurora-backed Android reader service");
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_present_nfcd_classic_tag_with_real_poll_metadata_is_exposed() {
        fn details(present: bool, interface: &str, sak: u8) -> TagDetails {
            let array = |bytes| OwnedValue::try_from(zbus::zvariant::Value::from(bytes)).unwrap();
            (
                4,
                present,
                1,
                0,
                0,
                vec![interface.into()],
                Vec::new(),
                HashMap::from([
                    ("NFCID1".into(), array(vec![1u8, 2, 3, 4])),
                    ("SEL_RES".into(), sak.into()),
                ]),
            )
        }
        let meta = TagMetadata::parse(details(true, CLASSIC, 0x18)).unwrap();
        assert_eq!(meta.uid, [1, 2, 3, 4]);
        assert_eq!(meta.sak, 0x18);
        assert!(TagMetadata::parse(details(false, CLASSIC, 0x18)).is_none());
        assert!(TagMetadata::parse(details(true, "org.sailfishos.nfc.IsoDep", 0x18)).is_none());
        assert!(TagMetadata::parse(details(true, CLASSIC, 0x20)).is_none());

        // The layout observed on Aurora 5.2: 7-byte UID and no SENS_RES.
        let mut aurora = details(true, CLASSIC, 0x08);
        let uid = vec![1u8, 2, 3, 4, 5, 6, 7];
        aurora.7.insert(
            "NFCID1".into(),
            OwnedValue::try_from(zbus::zvariant::Value::from(uid.clone())).unwrap(),
        );
        let meta = TagMetadata::parse(aurora).unwrap();
        assert_eq!(meta.uid, uid);
        assert_eq!(meta.sak, 0x08);
        assert!(meta.atqa.is_empty());
    }

    #[test]
    fn transceive_diagnostics_do_not_forward_method_error_details() {
        let failed = "org.sailfishos.nfc.Error.Failed";
        assert_eq!(
            transceive_failure(failed, Some("Transmission failed")),
            "nfcd reported RF transmission failure"
        );
        assert_eq!(
            transceive_failure(failed, Some("arbitrary error with sensitive request data")),
            "nfcd transmission error"
        );
        assert_eq!(
            transceive_failure("org.freedesktop.DBus.Error.AccessDenied", None),
            "access denied"
        );
    }

    #[test]
    fn allows_classic_auth_and_read_but_not_write_or_other_commands() {
        assert!(classic_read_command(&[0x30, 0]));
        for auth in [0x60, 0x61] {
            let mut command = [0; 12];
            command[0] = auth;
            assert!(classic_read_command(&command));
        }
        for command in [
            &[][..],
            &[0xa0, 0],
            &[0x30, 0, 0],
            &[0x60, 0],
            &[0xc0, 0],
            &[0xc1, 0],
        ] {
            assert!(!classic_read_command(command));
        }
    }
}
