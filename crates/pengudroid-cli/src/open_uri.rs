//! RuntimeManager OpenURI -> an exported Android VIEW activity. Only the Qt
//! launcher enables this private stdin pipe. Never log the URI (OAuth data).

use super::{new_instance, set_activity_component, JValue, JniEnv, HOSTED_ACTIVITY};
use std::collections::VecDeque;
use std::io::{BufRead, Read};
use std::sync::{Mutex, OnceLock};

const MAX_URI: usize = 8192;
static INBOX: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();

pub(super) fn listen() {
    if std::env::var_os("PENGUDROID_QT_HOST").is_none()
        || std::env::var_os("PENGUDROID_OPEN_URI_STDIN").as_deref() != Some("1".as_ref())
        || INBOX.set(Mutex::new(VecDeque::new())).is_err()
    {
        return;
    }
    let inbox = INBOX.get().unwrap();
    let worker = std::thread::Builder::new()
        .name("open-uri".into())
        .spawn(move || {
            let mut input = std::io::stdin().lock();
            loop {
                let mut line = String::new();
                // Fail closed on a truncated or oversized frame rather than treating
                // its tail as a second link. EOF follows the Qt host's lifetime.
                if input
                    .by_ref()
                    .take(MAX_URI as u64 + 1)
                    .read_line(&mut line)
                    .is_err()
                    || line.pop() != Some('\n')
                {
                    break;
                }
                if target(&line).is_some() {
                    let mut queue = inbox.lock().unwrap_or_else(|e| e.into_inner());
                    if queue.len() < 8 {
                        queue.push_back(line);
                    }
                }
            }
        });
    if worker.is_err() {
        eprintln!("apphost: cannot start OpenURI receiver");
    }
}

fn target(uri: &str) -> Option<&str> {
    if uri.len() > MAX_URI || !uri.bytes().all(|b| b.is_ascii_graphic() && b != b'\\') {
        return None;
    }
    let base = uri.split(['?', '#']).next()?;
    let (scheme, address) = base.split_once("://")?;
    let host = address.split('/').next()?;
    if scheme.is_empty() || host.is_empty() || host.contains(['@', ':', '%']) {
        return None;
    }
    Some(base)
}

pub(super) fn pending() -> bool {
    INBOX
        .get()
        .is_some_and(|queue| !queue.lock().unwrap_or_else(|e| e.into_inner()).is_empty())
}

pub(super) fn dispatch(env: &JniEnv) {
    let Some(inbox) = INBOX.get() else { return };
    let next = inbox.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
    if let Some(uri) = next {
        if deliver(env, &uri).is_none() {
            env.exception_clear();
            eprintln!("apphost: rejected OpenURI or failed to start its handler");
        }
    }
}

/// Resolve again against the actual APK, not a component chosen by the caller.
/// Use the normal Activity.startActivity path so finish() and onNewIntent work.
fn deliver(env: &JniEnv, uri: &str) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let base = target(uri)?;
    let (record, package, class) = {
        let host = HOSTED_ACTIVITY.lock().ok()?;
        let state = host.as_ref()?;
        let mut matches = state
            .activities
            .iter()
            .filter(|a| a.exported && a.open_uri_targets.iter().any(|t| t == base));
        let handler = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        (
            state.stack.last()?.record as super::JObject,
            state.package.clone(),
            handler.name.clone(),
        )
    };
    let record_class = env.find_class("android/app/ActivityThread$ActivityClientRecord")?;
    let field = env.field_id(record_class, "activity", "Landroid/app/Activity;")?;
    let activity = env.object_field(record, field);
    if activity.is_null() {
        return None;
    }
    let (intent_class, intent) = new_instance(env, "android/content/Intent")?;
    if !set_activity_component(env, intent, &package, &class) {
        return None;
    }
    let activity_class = env.find_class("android/app/Activity")?;
    let get_pm = env.method_id(
        activity_class,
        "getPackageManager",
        "()Landroid/content/pm/PackageManager;",
    )?;
    let pm = env.call_object(activity, get_pm, &[])?;
    let get_component = env.method_id(
        intent_class,
        "getComponent",
        "()Landroid/content/ComponentName;",
    )?;
    let component = env.call_object(intent, get_component, &[])?;
    let pm_class = env.find_class("android/content/pm/PackageManager")?;
    let setting = env.method_id(
        pm_class,
        "getComponentEnabledSetting",
        "(Landroid/content/ComponentName;)I",
    )?;
    if pm.is_null()
        || component.is_null()
        || !matches!(
            env.call_int(pm, setting, &[JValue { l: component }])?,
            0 | 1
        )
    {
        return None;
    }
    for (method, value) in [
        ("setAction", "android.intent.action.VIEW"),
        ("addCategory", "android.intent.category.BROWSABLE"),
    ] {
        let id = env.method_id(
            intent_class,
            method,
            "(Ljava/lang/String;)Landroid/content/Intent;",
        )?;
        env.call_object(
            intent,
            id,
            &[JValue {
                l: env.new_string(value),
            }],
        )?;
    }
    let uri_class = env.find_class("android/net/Uri")?;
    let parse =
        env.static_method_id(uri_class, "parse", "(Ljava/lang/String;)Landroid/net/Uri;")?;
    let parsed = env.call_static_object(
        uri_class,
        parse,
        &[JValue {
            l: env.new_string(uri),
        }],
    )?;
    if parsed.is_null() {
        return None;
    }
    let set = env.method_id(
        intent_class,
        "setData",
        "(Landroid/net/Uri;)Landroid/content/Intent;",
    )?;
    env.call_object(intent, set, &[JValue { l: parsed }])?;
    let start = env.method_id(
        activity_class,
        "startActivity",
        "(Landroid/content/Intent;)V",
    )?;
    env.call_void(activity, start, &[JValue { l: intent }])
        .then_some(())?;
    println!("apphost: OpenURI dispatched to {class}");
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callbacks_match_literal_targets_without_interpreting_parameters() {
        assert_eq!(
            target("org.example.app://return?test=1#more"),
            Some("org.example.app://return")
        );
        assert_eq!(
            target("https://example.org/org.example.app/login#done"),
            Some("https://example.org/org.example.app/login")
        );
        for bad in [
            "file:///tmp/x",
            "custom://host@other",
            "custom://host:90",
            "custom://host\nother",
            "custom://host\\something",
            "custom://host?bad\0",
        ] {
            assert_eq!(target(bad), None);
        }
        assert_eq!(
            target(&format!("custom://host?{}", "a".repeat(MAX_URI))),
            None
        );
    }
}
