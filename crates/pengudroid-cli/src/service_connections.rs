//! API-37 in-process service binding. Only the exact IServiceConnection from
//! bindService[Instance] may receive the binder returned by Service.onBind.

use crate::jni::{JClass, JNativeMethod, JObject, JValue, JniEnv};
use std::sync::OnceLock;

const DEX: &[u8] = include_bytes!("../../../runtime/services/classes.dex");
// One ART instance and one ActivityManager singleton per guest process.
static BRIDGE: OnceLock<usize> = OnceLock::new();

pub(super) fn install(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let swap = super::shim_symbol("__pengudroid_binder_swap_service_route")?;
    let class = env.load_embedded_class(DEX, "org.pengudroid.runtime.ServiceConnections")?;
    if !env.register_natives(class, &[JNativeMethod::new(c"swapRoute", c"(I)I", swap)]) {
        return None;
    }
    let install = env.static_method_id(class, "install", "()V")?;
    env.call_static_void(class, install, &[]).then_some(())?;
    BRIDGE.set(env.new_global_ref(class)? as usize).ok()
}

/// Consume the registration even on a failed/null bind. An unbind may have
/// removed it already; never fall back to another dispatcher in that case.
pub(super) fn complete(
    env: &JniEnv,
    route: i32,
    component: impl FnOnce() -> Option<JObject>,
    binder: Option<JObject>,
) -> Option<bool> {
    let _frame = env.local_frame(16)?;
    let class = *BRIDGE.get()? as JClass;
    let take = env.static_method_id(class, "take", "(I)Ljava/lang/Object;")?;
    let connection = env.call_static_object(class, take, &[JValue { i: route }])?;
    let Some(binder) = binder else {
        return Some(false);
    };
    if connection.is_null() {
        return Some(false);
    }
    // The local IServiceConnection posts to its ServiceDispatcher on the
    // correct Handler/Executor. API 37 adds a nullable IBinderSession.
    let api = env.find_class("android/app/IServiceConnection")?;
    let connected = env.method_id(
        api,
        "connected",
        "(Landroid/content/ComponentName;Landroid/os/IBinder;Landroid/app/IBinderSession;Z)V",
    )?;
    env.call_void(
        connection,
        connected,
        &[
            JValue { l: component()? },
            JValue { l: binder },
            JValue {
                l: std::ptr::null_mut(),
            },
            JValue { z: 0 },
        ],
    )
    .then_some(true)
}
