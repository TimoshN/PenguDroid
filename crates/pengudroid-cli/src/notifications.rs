//! Install the in-process Android NotificationManager bridge in Qt-host mode.

use std::ffi::c_void;
use std::time::Duration;

use pengudroid_proto::{
    Message, NotificationKey, NotificationUpdate, Role, MAX_NOTIFICATION_BODY_BYTES,
    MAX_NOTIFICATION_TITLE_BYTES,
};

use crate::client::Client;
use crate::jni::{JNativeMethod, JObject, JValue, JniEnv};

const DEX: &[u8] = include_bytes!("../../../runtime/notifications/classes.dex");
const BRIDGE: &str = "org.pengudroid.runtime.NotificationBridge";

pub(super) fn install(env: &JniEnv, package: &str) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let class = env.load_embedded_class(DEX, BRIDGE)?;
    if class.is_null()
        || !env.register_natives(
            class,
            &[JNativeMethod::new(
                c"send",
                c"(IILjava/lang/String;Ljava/lang/String;Ljava/lang/String;IZ)V",
                send as *mut _,
            )],
        )
    {
        return None;
    }
    let install = env.static_method_id(class, "install", "(Ljava/lang/String;Z)V")?;
    let messages_only = std::env::var_os("PENGUDROID_NOTIFICATIONS_MESSAGES_ONLY")
        .is_some_and(|value| value == "1");
    env.call_static_void(
        class,
        install,
        &[
            JValue {
                l: env.new_string(package),
            },
            JValue {
                z: u8::from(messages_only),
            },
        ],
    )
    .then_some(())
}

fn text(env: &JniEnv, object: JObject, limit: usize) -> Option<String> {
    if object.is_null() {
        return Some(String::new());
    }
    let mut value = env.get_string_utf16(object)?;
    value.retain(|c| c != '\0');
    let mut end = value.len().min(limit);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    Some(value)
}

extern "C" fn send(
    raw_env: *mut c_void,
    _: JObject,
    op: i32,
    id: i32,
    tag: JObject,
    title: JObject,
    body: JObject,
    visibility: i32,
    silent: u8,
) {
    let env = JniEnv(raw_env);
    let key = || {
        Some(NotificationKey {
            id,
            tag: if tag.is_null() {
                None
            } else {
                Some(env.get_string_utf16(tag)?)
            },
        })
    };
    let update = (|| {
        Some(match op {
            0 => NotificationUpdate::Post {
                key: key()?,
                title: text(&env, title, MAX_NOTIFICATION_TITLE_BYTES)?,
                body: text(&env, body, MAX_NOTIFICATION_BODY_BYTES)?,
                visibility: u8::try_from(visibility).ok()?,
                silent: silent != 0,
            },
            1 => NotificationUpdate::Cancel(key()?),
            2 => NotificationUpdate::CancelAll,
            _ => return None,
        })
    })();
    let Some(update) = update.filter(NotificationUpdate::is_valid) else {
        return;
    };
    if let Err(error) = dispatch(update) {
        // Never log notification titles, bodies, or application-supplied tags.
        eprintln!("notifications: local update could not be sent: {error}");
    }
}

fn dispatch(update: NotificationUpdate) -> Result<(), String> {
    // The launcher pre-creates this surface before Application.onCreate. Once
    // EGL attaches, it publishes the last (root) surface for the same guest.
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
    let client = Client::connect()?;
    client.set_request_timeout(Some(Duration::from_millis(300)))?;
    client.handshake(Role::Guest)?;
    match client
        .request(&Message::GuestNotification { surface_id, update })?
        .0
    {
        Message::Ack => Ok(()),
        Message::Error { message, .. } => Err(message),
        _ => Err("unexpected notification reply".into()),
    }
}
