//! Apply Aurora's theme as Android's night configuration, on the Android main Looper.

use std::sync::atomic::{AtomicU8, Ordering};

use crate::aurora_settings::NightMode;
use crate::jni::{JObject, JValue, JniEnv};

static REQUESTED: AtomicU8 = AtomicU8::new(0);
static APPLIED: AtomicU8 = AtomicU8::new(0);

fn mode(value: u8) -> Option<NightMode> {
    match value {
        v if v == NightMode::Light as u8 => Some(NightMode::Light),
        v if v == NightMode::Dark as u8 => Some(NightMode::Dark),
        _ => None,
    }
}

pub(super) fn configured() -> Option<NightMode> {
    mode(APPLIED.load(Ordering::Acquire)).or_else(NightMode::initial)
}

pub(super) fn request(next: NightMode) {
    REQUESTED.store(next as u8, Ordering::Release);
}

pub(super) fn pending() -> bool {
    REQUESTED.load(Ordering::Acquire) != 0
}

pub(super) fn sync(env: &JniEnv) {
    if let Some(next) = mode(REQUESTED.swap(0, Ordering::AcqRel)) {
        if apply(env, next).is_none() {
            eprintln!("apphost: failed to deliver Android theme={}", next.as_str());
        }
    }
}

fn apply(env: &JniEnv, next: NightMode) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let thread = super::current_activity_thread(env)?;
    let thread_class = env.find_class("android/app/ActivityThread")?;
    let cfg_class = env.find_class("android/content/res/Configuration")?;
    let get_cfg = env.method_id(
        thread_class,
        "getConfiguration",
        "()Landroid/content/res/Configuration;",
    )?;
    let current = env.call_object(thread, get_cfg, &[])?;
    if current.is_null() {
        return None;
    }
    let ui_mode = env.field_id(cfg_class, "uiMode", "I")?;
    let old = env.int_field(current, ui_mode);
    let new = next.apply(old);
    if old == new {
        APPLIED.store(next as u8, Ordering::Release);
        return Some(());
    }

    // Preserve all other configuration (including display and app window
    // geometry). Sequence 0 marks a synthetic configuration as fresh instead
    // of reusing the sequence of the configuration we just cloned.
    let ctor = env.method_id(
        cfg_class,
        "<init>",
        "(Landroid/content/res/Configuration;)V",
    )?;
    let config = env.new_object(cfg_class, ctor, &[JValue { l: current }])?;
    env.set_int_field(config, ui_mode, new);
    env.set_int_field(config, env.field_id(cfg_class, "seq", "I")?, 0);
    let handle = env.method_id(
        thread_class,
        "handleConfigurationChanged",
        "(Landroid/content/res/Configuration;I)V",
    )?;
    if !env.call_void(thread, handle, &[JValue { l: config }, JValue { i: 0 }]) {
        return None;
    }
    APPLIED.store(next as u8, Ordering::Release);

    // ActivityThread's process-wide update refreshes resource qualifiers and
    // Application/Service callbacks. Hosted activities have no server-side
    // task manager to send the separate activity configuration transaction.
    let applied = env.call_object(thread, get_cfg, &[])?;
    update_activities(env, thread, thread_class, applied)?;
    println!("apphost: Android theme changed to {}", next.as_str());
    Some(())
}

fn update_activities(
    env: &JniEnv,
    thread: JObject,
    thread_class: JObject,
    config: JObject,
) -> Option<()> {
    let stack = super::HOSTED_ACTIVITY
        .lock()
        .ok()?
        .as_ref()
        .map(|host| host.stack.clone())
        .unwrap_or_default();
    let record_class = env.find_class("android/app/ActivityThread$ActivityClientRecord")?;
    let activity_field = env.field_id(record_class, "activity", "Landroid/app/Activity;")?;
    let activity_class = env.find_class("android/app/Activity")?;
    let get_display = env.method_id(activity_class, "getDisplayId", "()I")?;
    let report = env.method_id(
        thread_class, "performConfigurationChangedForActivity",
        "(Landroid/app/ActivityThread$ActivityClientRecord;Landroid/content/res/Configuration;IZ)Landroid/content/res/Configuration;",
    )?;
    for entry in stack {
        let _frame = env.local_frame(8)?;
        let record = entry.record as JObject;
        let activity = env.object_field(record, activity_field);
        if activity.is_null() {
            continue;
        }
        let display = env.call_int(activity, get_display, &[]).unwrap_or(0);
        // Deliver in place. The normal server-driven relaunch is not used in
        // this hosted runtime (the AArch64 launch path deliberately skips it).
        let _ = env.call_object(
            thread,
            report,
            &[
                JValue { l: record },
                JValue { l: config },
                JValue { i: display },
                JValue { z: 1 },
            ],
        );
    }

    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let update = env.method_id(root_class, "updateConfiguration", "(I)V")?;
    for root in super::window_roots(env) {
        env.call_void(root, update, &[JValue { i: -1 }]); // not moving displays
    }
    Some(())
}
