//! Connection-scoped Qt host power and status bar requests. The main Looper
//! never waits on the socket.

use std::ffi::c_void;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use pengudroid_proto::{
    Message, Role, POWER_KEEP_SCREEN_ON, POWER_MASK, POWER_PARTIAL_WAKE_LOCK, PROTO_VERSION,
};
use pengudroid_socket::Connection;

use crate::jni::{JNativeMethod, JObject, JValue, JniEnv};

const DEX: &[u8] = include_bytes!("../../../runtime/power/classes.dex");
const BRIDGE: &str = "org.pengudroid.runtime.PowerBridge";
const TIMEOUT: Duration = Duration::from_millis(300);
const RETRY: Duration = Duration::from_secs(1);
// Internal publisher bit only; never transmitted as an Android power flag.
const STATUS_BAR_HIDDEN: u8 = 4;

static DESIRED: Mutex<u8> = Mutex::new(0);
static CHANGED: Condvar = Condvar::new();
static SCREEN_QUERY: OnceLock<(usize, usize)> = OnceLock::new();

pub(super) fn start_publisher() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| {
        std::thread::Builder::new().name("aurora-host-state".into()).spawn(publish).is_ok()
    })
}

pub(super) fn set_status_bar_hidden(hidden: bool) {
    set_flag(STATUS_BAR_HIDDEN, hidden);
}

pub(super) fn install(env: &JniEnv, package: &str, declares_wake_lock: bool) -> Option<()> {
    start_publisher().then_some(())?;
    let _frame = env.local_frame(24)?;
    let class = env.load_embedded_class(DEX, BRIDGE)?;
    if !env.register_natives(
        class,
        &[JNativeMethod::new(
            c"partialChanged",
            c"(Z)V",
            partial_changed as *mut _,
        )],
    ) {
        return None;
    }
    if let Some(install) = env.static_method_id(class, "installWakeLock", "(Ljava/lang/String;Z)V")
    {
        if env.call_static_void(
            class,
            install,
            &[
                JValue {
                    l: env.new_string(package),
                },
                JValue {
                    z: declares_wake_lock.into(),
                },
            ],
        ) {
            println!("apphost: Aurora partial WakeLock bridge installed");
        }
    }
    if let Some(install) = env.static_method_id(class, "installScreenObserver", "()V") {
        if env.call_static_void(class, install, &[]) {
            let query = env.static_method_id(class, "keepScreenOn", "()Z")?;
            SCREEN_QUERY
                .set((env.new_global_ref(class)? as usize, query as usize))
                .ok()?;
            println!("apphost: Aurora keep-screen-on observer installed");
        }
    }
    Some(())
}

extern "C" fn partial_changed(_: *mut c_void, _: JObject, held: u8) {
    set_flag(POWER_PARTIAL_WAKE_LOCK, held != 0);
}

pub(super) fn sync_windows(env: &JniEnv) {
    if let Some(&(class, query)) = SCREEN_QUERY.get() {
        let on = env.call_static_boolean(class as _, query as _, &[]) == Some(true);
        set_flag(POWER_KEEP_SCREEN_ON, on);
    }
}

fn set_flag(bit: u8, enabled: bool) {
    let mut desired = DESIRED.lock().unwrap();
    let next = if enabled {
        *desired | bit
    } else {
        *desired & !bit
    };
    if next != *desired {
        *desired = next;
        CHANGED.notify_one();
    }
}

fn publish() {
    let mut endpoint = None;
    // A new connection has neither a power nor a status bar lease. Closing
    // it releases both, including after a partially successful update.
    let mut sent = 0;
    loop {
        let mut desired = DESIRED.lock().unwrap();
        while sent == *desired {
            desired = CHANGED.wait(desired).unwrap();
        }
        let flags = *desired;
        drop(desired);
        let result = (|| {
            if endpoint.is_none() {
                endpoint = Some(open()?);
            }
            let (conn, surface_id) = endpoint.as_ref().unwrap();
            let send = |message| {
                conn.send_message(&message, &[]).ok()?;
                (receive(conn)? == Message::Ack).then_some(())
            };
            let changed = flags ^ sent;
            if changed & POWER_MASK != 0 {
                send(Message::GuestPower { surface_id: *surface_id, flags: flags & POWER_MASK })?;
            }
            if changed & STATUS_BAR_HIDDEN != 0 {
                send(Message::GuestStatusBar {
                    surface_id: *surface_id,
                    hidden: flags & STATUS_BAR_HIDDEN != 0,
                })?;
            }
            Some(())
        })();
        if result.is_some() {
            sent = flags;
        } else {
            endpoint = None;
            sent = 0;
            // Usually only needed if Application.onCreate precedes daemon
            // surface ownership. A release must wake the worker even here.
            let desired = DESIRED.lock().unwrap();
            let _guard = CHANGED.wait_timeout_while(desired, RETRY, |latest| *latest == flags);
        }
    }
}

fn open() -> Option<(Connection, u32)> {
    let surface = ["PENGUDROID_SURFACE_ID", "PENGUDROID_LAST_SURFACE_ID"]
        .iter()
        .filter_map(|name| std::env::var(name).ok()?.parse::<u32>().ok())
        .find(|id| *id != 0)?;
    let conn = Connection::connect_endpoint(&pengudroid_proto::default_socket_path()).ok()?;
    conn.set_read_timeout(Some(TIMEOUT)).ok()?;
    conn.set_write_timeout(Some(TIMEOUT)).ok()?;
    conn.send_message(
        &Message::Hello {
            version: PROTO_VERSION,
            role: Role::Guest,
            pid: std::process::id() as i32,
        },
        &[],
    )
    .ok()?;
    matches!(
        receive(&conn)?,
        Message::Welcome {
            version: PROTO_VERSION,
            ..
        }
    )
    .then_some((conn, surface))
}

fn receive(conn: &Connection) -> Option<Message> {
    let (msg, fds) = conn.recv_message().ok()?;
    if !fds.is_empty() {
        for fd in fds {
            unsafe { libc::close(fd) };
        }
        return None;
    }
    Some(msg)
}
