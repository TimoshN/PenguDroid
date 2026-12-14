//! Guest endpoint of the Android self-managed Telecom bridge.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use pengudroid_proto::{
    CallAction, CallState, CallUpdate, Message, Role, MAX_CALL_NAME_BYTES, PROTO_VERSION,
};
use pengudroid_socket::Connection;

use crate::jni::{JNativeMethod, JObject, JValue, JniEnv};

const DEX: &[u8] = include_bytes!("../../../runtime/telecom/classes.dex");
const BRIDGE: &str = "org.pengudroid.runtime.TelecomBridge";
const SOCKET_TIMEOUT: Duration = Duration::from_millis(300);

#[derive(Default)]
struct ControlQueue {
    dead: bool,
    actions: VecDeque<(u32, CallAction)>,
}

struct Watch {
    writer: Connection,
    controls: Arc<Mutex<ControlQueue>>,
}

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);
// ServiceHost creates Android services without broadcasting the private
// Telecom binding to unrelated ServiceDispatchers.
static BRIDGE_CLASS: OnceLock<usize> = OnceLock::new();
static ALLOWED_SERVICES: OnceLock<Vec<String>> = OnceLock::new();
static BINDS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

pub(super) fn install(env: &JniEnv, package: &str, connection_services: &str) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let class = env.load_embedded_class(DEX, BRIDGE)?;
    if !env.register_natives(
        class,
        &[
            JNativeMethod::new(c"ready", c"()Z", ready as *mut _),
            JNativeMethod::new(c"update", c"(IIZZLjava/lang/String;)Z", update as *mut _),
            JNativeMethod::new(c"pollAction", c"()J", poll_action as *mut _),
            JNativeMethod::new(
                c"requestBind",
                c"(Ljava/lang/String;)Z",
                request_bind as *mut _,
            ),
        ],
    ) {
        return None;
    }
    let install =
        env.static_method_id(class, "install", "(Ljava/lang/String;Ljava/lang/String;)V")?;
    BRIDGE_CLASS.set(env.new_global_ref(class)? as usize).ok()?;
    ALLOWED_SERVICES
        .set(connection_services.lines().map(str::to_owned).collect())
        .ok()?;
    env.call_static_void(
        class,
        install,
        &[
            JValue {
                l: env.new_string(package),
            },
            JValue {
                l: env.new_string(connection_services),
            },
        ],
    )
    .then_some(())
}

extern "C" fn request_bind(raw_env: *mut c_void, _: JObject, name: JObject) -> u8 {
    if name.is_null() {
        return 0;
    }
    let Some(name) = JniEnv(raw_env).get_string_utf16(name) else {
        return 0;
    };
    if !ALLOWED_SERVICES
        .get()
        .is_some_and(|services| services.contains(&name))
    {
        return 0;
    }
    let mut pending = BINDS.lock().unwrap();
    if pending.len() >= 4 {
        return 0;
    }
    pending.push_back(name);
    1
}

pub(super) fn take_bind() -> Option<String> {
    BINDS.lock().unwrap().pop_front()
}

pub(super) fn bind_complete(env: &JniEnv, name: &str, binder: JObject) {
    let Some(_frame) = env.local_frame(8) else {
        return;
    };
    let Some(class) = BRIDGE_CLASS.get().map(|class| *class as JObject) else {
        return;
    };
    if let Some(method) =
        env.static_method_id(class, "bound", "(Ljava/lang/String;Landroid/os/IBinder;)V")
    {
        env.call_static_void(
            class,
            method,
            &[
                JValue {
                    l: env.new_string(name),
                },
                JValue { l: binder },
            ],
        );
    }
}

fn receive(conn: &Connection) -> Result<Message, String> {
    let (msg, fds) = conn.recv_message().map_err(|e| e.to_string())?;
    for fd in fds {
        unsafe { libc::close(fd) };
    }
    Ok(msg)
}

fn open_watch() -> Result<Watch, String> {
    let surface_id = ["PENGUDROID_LAST_SURFACE_ID", "PENGUDROID_SURFACE_ID"]
        .iter()
        .find_map(|name| {
            std::env::var(name)
                .ok()?
                .parse::<u32>()
                .ok()
                .filter(|id| *id != 0)
        })
        .ok_or("guest has no host surface")?;
    let writer = Connection::connect_endpoint(&pengudroid_proto::default_socket_path())
        .map_err(|e| e.to_string())?;
    writer
        .set_read_timeout(Some(SOCKET_TIMEOUT))
        .map_err(|e| e.to_string())?;
    writer
        .send_message(
            &Message::Hello {
                version: PROTO_VERSION,
                role: Role::Guest,
                pid: std::process::id() as i32,
            },
            &[],
        )
        .map_err(|e| e.to_string())?;
    if !matches!(
        receive(&writer)?,
        Message::Welcome {
            version: PROTO_VERSION,
            ..
        }
    ) {
        return Err("unexpected Telecom handshake reply".into());
    }
    writer
        .send_message(&Message::TelecomWatch { surface_id }, &[])
        .map_err(|e| e.to_string())?;
    if receive(&writer)? != Message::Ack {
        return Err("Aurora Call API is not registered".into());
    }
    writer.set_read_timeout(None).map_err(|e| e.to_string())?;
    writer
        .set_write_timeout(Some(SOCKET_TIMEOUT))
        .map_err(|e| e.to_string())?;
    let reader = writer.try_clone().map_err(|e| e.to_string())?;
    let controls = Arc::new(Mutex::new(ControlQueue::default()));
    let queue = Arc::clone(&controls);
    std::thread::Builder::new()
        .name("aurora-call-control".into())
        .spawn(move || {
            while let Ok(Message::TelecomAction { id, action }) = receive(&reader) {
                let mut queue = queue.lock().unwrap();
                if queue.actions.len() >= 32 {
                    break;
                }
                queue.actions.push_back((id, action));
            }
            let mut queue = queue.lock().unwrap();
            queue.actions.clear();
            queue.dead = true;
        })
        .map_err(|e| e.to_string())?;
    Ok(Watch { writer, controls })
}

extern "C" fn ready(_: *mut c_void, _: JObject) -> u8 {
    let mut watch = WATCH.lock().unwrap();
    if let Some(current) = watch.as_ref() {
        if !current.controls.lock().unwrap().dead {
            return 1;
        }
    }
    *watch = open_watch().ok();
    u8::from(watch.is_some())
}

extern "C" fn update(
    raw_env: *mut c_void,
    _: JObject,
    id: i32,
    state: i32,
    incoming: u8,
    holdable: u8,
    name: JObject,
) -> u8 {
    let Some(state) = u8::try_from(state)
        .ok()
        .and_then(|state| CallState::try_from(state).ok())
    else {
        return 0;
    };
    let env = JniEnv(raw_env);
    let mut name = if name.is_null() {
        String::new()
    } else {
        env.get_string_utf16(name).unwrap_or_default()
    };
    name.retain(|c| !c.is_control());
    let mut end = name.len().min(MAX_CALL_NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name.truncate(end);
    let call = CallUpdate {
        id: id as u32,
        state,
        incoming: incoming != 0,
        holdable: holdable != 0,
        name,
    };
    if !call.is_valid() {
        return 0;
    }
    let watch = WATCH.lock().unwrap();
    let Some(watch) = watch.as_ref() else {
        return 0;
    };
    if watch.controls.lock().unwrap().dead {
        return 0;
    }
    if watch
        .writer
        .send_message(&Message::TelecomUpdate { call }, &[])
        .is_err()
    {
        // Both socket halves share this endpoint; wake the reader on failure.
        unsafe { libc::shutdown(watch.writer.as_raw_fd(), libc::SHUT_RDWR) };
        return 0;
    }
    1
}

extern "C" fn poll_action(_: *mut c_void, _: JObject) -> i64 {
    let watch = WATCH.lock().unwrap();
    let Some(watch) = watch.as_ref() else {
        return -1;
    };
    let mut queue = watch.controls.lock().unwrap();
    if queue.dead {
        return -1;
    }
    queue.actions.pop_front().map_or(0, |(id, action)| {
        (i64::from(id) << 8) | i64::from(action as u8)
    })
}
