//! Local PendingIntent identities for alarms, notifications and export results.
//!
//! These tokens do not dispatch intents, wake the device, or grant access to
//! another package. Notification builders still require a non-null content
//! intent before starting work (e.g. RuStore's DownloadWorker).

use super::{
    handle_for, push_flat_handle, read_string16, read_string8, u32_at, AtomicU32, Mutex, Ordering,
    Reply, TransactionData, BINDER_TYPE_BINDER, HOSTED_PACKAGE, NEXT_HANDLE,
};

const BROADCAST: u32 = 1;
const ACTIVITY: u32 = 2;
const MUTABLE: u32 = 0x0200_0000;
const IMMUTABLE: u32 = 0x0400_0000;
const UPDATE_CURRENT: u32 = 0x0800_0000;
const CANCEL_CURRENT: u32 = 0x1000_0000;
const NO_CREATE: u32 = 0x2000_0000;
const MAX_TOKENS: usize = 4096;

static CODES: Mutex<Option<[u32; 2]>> = Mutex::new(None);
static FIRST_HANDLE: AtomicU32 = AtomicU32::new(u32::MAX);
static TOKENS: Mutex<Vec<(Key, u32)>> = Mutex::new(Vec::new());
// Keep retired handles too, so attempting to send an expired token is not
// mistaken for an ordinary hosted service transaction.
static ISSUED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Resolve both IActivityManager getIntentSender transaction codes at startup.
///
/// # Safety
/// When non-null and `len == 2`, `codes` must point to two readable `u32`s.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_pending_broadcast_transactions(
    codes: *const u32,
    len: usize,
) -> bool {
    if codes.is_null() || len != 2 {
        return false;
    }
    let codes = unsafe { [*codes, *codes.add(1)] };
    if codes[0] == codes[1] || codes.iter().any(|&code| code == 0 || code >= 0x00ff_fffe) {
        return false;
    }
    *CODES.lock().unwrap_or_else(|e| e.into_inner()) = Some(codes);
    true
}

#[derive(Debug, PartialEq, Eq)]
struct Key {
    package: String,
    request_code: u32,
    target: Target,
}

#[derive(Debug, PartialEq, Eq)]
enum Target {
    Broadcast {
        class: String,
        action: Option<String>,
        uri: Option<String>,
        scoped: bool,
    },
    ActivityView {
        uri: String,
        scoped: bool,
    },
}

fn parse(data: &[u8], with_feature: bool, hosted: &str) -> Option<(Key, u32)> {
    if data.get(8..12)? != b"TSYS" {
        return None;
    }
    let (descriptor, ty) = read_string16(data, 12)?;
    let kind = u32_at(data, ty)?;
    if descriptor.as_deref() != Some("android.app.IActivityManager")
        || !matches!(kind, BROADCAST | ACTIVITY)
    {
        return None;
    }
    let (package, mut at) = read_string16(data, ty + 4)?;
    if package.as_deref() != Some(hosted) {
        return None;
    }
    if with_feature {
        at = read_string16(data, at)?.1;
    }
    // Both getBroadcastAsUser and getActivityAsUser send a null token and resultWho.
    if u32_at(data, at)? != BINDER_TYPE_BINDER || data.get(at + 8..at + 28)? != [0; 20] {
        return None;
    }
    let (who, at) = read_string16(data, at + 28)?;
    let request_code = u32_at(data, at)?;
    // One non-null Intent, with no associated typed options or resolved MIME type.
    if who.is_some() || u32_at(data, at + 4)? != 1 || u32_at(data, at + 8)? != 1 {
        return None;
    }
    let (action, at) = read_string8(data, at + 12)?;
    // API 37 writes StringUri, OpaqueUri and HierarchicalUri as a type
    // followed by the encoded String8. Intent.filterEquals compares the URI,
    // not its representation. Reading it does not dereference it.
    let (uri, at) = match u32_at(data, at)? {
        0 if kind == BROADCAST => (None, at + 4),
        1..=3 => {
            let (encoded, end) = read_string8(data, at + 4)?;
            (Some(encoded?), end)
        }
        _ => return None,
    };
    let (mime, at) = read_string8(data, at)?;
    let (identifier, at) = read_string8(data, at)?;
    let (scope, at) = read_string8(data, at + 8)?; // skip Intent flags
    if mime.is_some() || identifier.is_some() || scope.as_deref().is_some_and(|s| s != hosted) {
        return None;
    }
    let (component, at) = read_string16(data, at)?;
    let (target, at) = match (kind, component.as_deref()) {
        (BROADCAST, Some(package)) if package == hosted => {
            let (class, at) = read_string16(data, at)?;
            let class = class.filter(|name| !name.is_empty())?;
            (
                Target::Broadcast {
                    class,
                    action,
                    uri,
                    scoped: scope.is_some(),
                },
                at,
            )
        }
        // A null ComponentName has only one null String16. Keep the full
        // data URI in the identity; extras such as the title are not keys.
        (ACTIVITY, None) if action.as_deref() == Some("android.intent.action.VIEW") => {
            let uri = uri?;
            let (scheme, _) = uri.split_once(':')?;
            if !super::activity_resolve::valid_scheme(scheme) {
                return None;
            }
            (
                Target::ActivityView {
                    uri,
                    scoped: scope.is_some(),
                },
                at,
            )
        }
        _ => return None,
    };
    if data.get(at..at + 16)? != [0; 16] {
        return None; // no bounds, categories, selector or clip data
    }
    // Both methods send a null resolvedTypes array
    // (not a one-element array containing null) for an untyped Intent.
    let tail = data.len().checked_sub(16)?;
    if tail < at + 16
        || u32_at(data, tail)? != u32::MAX
        || u32_at(data, tail + 8)? != 0 // no options
        || u32_at(data, tail + 12)? != 0
    // user 0
    {
        return None;
    }
    let flags = u32_at(data, tail + 4)?;
    // Session.commit requires a mutable result sender. Expose a non-sendable
    // identity only for the store's own explicit installer callback, never
    // general mutable PendingIntents. RuStoreExport delivers the local result.
    let installer_result = hosted == "ru.vk.store"
        && flags == MUTABLE
        && matches!(&target, Target::Broadcast { class, action: None, uri: None, .. }
            if class == "ru.vk.store.lib.installer.session.SessionInstallerBroadcastReceiver");
    if !installer_result
        && (flags & IMMUTABLE == 0
            || flags & !(IMMUTABLE | UPDATE_CURRENT | CANCEL_CURRENT | NO_CREATE) != 0)
    {
        return None;
    }
    Some((
        Key {
            package: package?,
            request_code,
            target,
        },
        flags,
    ))
}

fn token(key: Key, flags: u32) -> Option<u32> {
    let mut tokens = TOKENS.lock().unwrap_or_else(|e| e.into_inner());
    let existing = tokens.iter().position(|(current, _)| *current == key);
    if flags & NO_CREATE != 0 {
        return existing.map(|index| tokens[index].1);
    }
    if let Some(index) = existing {
        if flags & CANCEL_CURRENT == 0 {
            return Some(tokens[index].1);
        }
        tokens.swap_remove(index);
    }
    let mut issued = ISSUED.lock().unwrap_or_else(|e| e.into_inner());
    if issued.len() == MAX_TOKENS {
        return None;
    }
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    if issued.is_empty() {
        FIRST_HANDLE.store(handle, Ordering::Release);
    }
    issued.push(handle);
    tokens.push((key, handle));
    Some(handle)
}

pub(super) fn is_token(handle: u32) -> bool {
    handle >= FIRST_HANDLE.load(Ordering::Acquire)
        && ISSUED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .binary_search(&handle)
            .is_ok()
}

pub(super) unsafe fn transaction(tr: &TransactionData) -> Option<Reply> {
    if tr.target_handle != handle_for("activity") {
        return None;
    }
    let codes = (*CODES.lock().unwrap_or_else(|e| e.into_inner()))?;
    let variant = codes.iter().position(|&code| code == tr.code)?;
    let mut reply = Reply {
        parcel: vec![0; 4],
        objects: Vec::new(),
        flags: 0,
    };
    let handle = if tr.data_ptr == 0 || tr.data_size > 8192 {
        None
    } else {
        let data =
            unsafe { std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize) };
        let hosted = HOSTED_PACKAGE.lock().unwrap_or_else(|e| e.into_inner());
        hosted
            .as_deref()
            .and_then(|hosted| parse(data, variant == 1, hosted))
            .and_then(|(key, flags)| token(key, flags))
    };
    if let Some(handle) = handle {
        push_flat_handle(&mut reply.parcel, &mut reply.objects, handle);
    } else {
        reply
            .parcel
            .extend_from_slice(&BINDER_TYPE_BINDER.to_ne_bytes());
        reply.parcel.extend_from_slice(&[0; 24]); // null binder, including the stability word
    }
    Some(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(request_code: u32) -> Key {
        Key {
            package: "example.app".into(),
            request_code,
            target: Target::Broadcast {
                class: "example.app.Receiver".into(),
                action: Some("example.action".into()),
                uri: None,
                scoped: false,
            },
        }
    }

    fn header(feature: bool, kind: u32, package: &str) -> Vec<u8> {
        let mut data = vec![0; 8];
        data.extend_from_slice(b"TSYS");
        data.extend(super::super::string16("android.app.IActivityManager"));
        data.extend(kind.to_ne_bytes());
        data.extend(super::super::string16(package));
        if feature {
            data.extend(u32::MAX.to_ne_bytes());
        }
        data.extend(BINDER_TYPE_BINDER.to_ne_bytes());
        data.extend([0; 24]); // activity token
        data.extend(u32::MAX.to_ne_bytes()); // resultWho
        data.extend(123u32.to_ne_bytes());
        data.extend(1u32.to_ne_bytes()); // Intent array length
        data.extend(1u32.to_ne_bytes()); // non-null Intent
        data
    }

    fn string8(data: &mut Vec<u8>, value: &str) {
        data.extend((value.len() as u32).to_ne_bytes());
        data.extend(value.as_bytes());
        data.resize((data.len() + 4) & !3, 0); // NUL and String8 padding
    }

    fn request(feature: bool, target: &str, flags: u32) -> Vec<u8> {
        let mut data = header(feature, BROADCAST, "example.app");
        string8(&mut data, "example.action");
        for word in [0u32, u32::MAX, u32::MAX, 0, 0, u32::MAX] {
            data.extend(word.to_ne_bytes()); // URI, MIME, identifier, flags, package
        }
        data.extend(super::super::string16(target));
        data.extend(super::super::string16("example.app.Receiver"));
        data.extend([0; 16]); // no bounds, categories, selector or clip data
        for word in [u32::MAX - 1, u32::MAX, u32::MAX, flags, 0, 0] {
            data.extend(word.to_ne_bytes()); // user hint, extras, types, flags, options, user
        }
        data
    }

    #[test]
    fn accepts_only_immutable_broadcasts_in_the_hosted_package() {
        for feature in [false, true] {
            let good = request(feature, "example.app", IMMUTABLE | CANCEL_CURRENT);
            assert_eq!(
                parse(&good, feature, "example.app"),
                Some((key(123), IMMUTABLE | CANCEL_CURRENT))
            );
            assert!(parse(&good, feature, "example.other").is_none());
            assert!(parse(&good[..good.len() - 4], feature, "example.app").is_none());
            assert!(parse(
                &request(feature, "example.other", IMMUTABLE),
                feature,
                "example.app"
            )
            .is_none());
            assert!(parse(
                &request(feature, "example.app", CANCEL_CURRENT),
                feature,
                "example.app"
            )
            .is_none());
        }
    }

    #[test]
    fn explicit_broadcast_identity_includes_data_uri() {
        let flags = IMMUTABLE | UPDATE_CURRENT;
        let request_with_data = |feature, kind: u32, uri: Option<&str>, target, flags: u32| {
            let mut data = header(feature, BROADCAST, "example.app");
            data.extend(u32::MAX.to_ne_bytes()); // null action
            data.extend(kind.to_ne_bytes());
            if let Some(value) = uri {
                string8(&mut data, value);
            } else {
                data.extend(u32::MAX.to_ne_bytes());
            }
            for word in [u32::MAX, u32::MAX, 0, 0, u32::MAX] {
                data.extend(word.to_ne_bytes()); // MIME, identifier, flags, extended flags, scope
            }
            data.extend(super::super::string16(target));
            data.extend(super::super::string16("example.app.CancelReceiver"));
            data.extend([0; 16]);
            for word in [u32::MAX - 1, u32::MAX, u32::MAX, flags, 0, 0] {
                data.extend(word.to_ne_bytes());
            }
            parse(&data, feature, "example.app")
        };
        for feature in [false, true] {
            let request =
                |kind, uri| request_with_data(feature, kind, Some(uri), "example.app", flags);
            let (first, actual) = request(2, "task:one").unwrap(); // Uri.fromParts
            assert_eq!(actual, flags);
            assert_eq!(first, request(1, "task:one").unwrap().0);
            assert_ne!(first, request(2, "task:two").unwrap().0);
            assert!(request(3, "task://queue/1").is_some());
            assert!(request(4, "task:one").is_none());
            assert!(request_with_data(feature, 2, None, "example.app", flags).is_none());
            assert!(request_with_data(feature, 2, Some("task:one"), "other.app", flags).is_none());
            assert!(
                request_with_data(feature, 2, Some("task:one"), "example.app", MUTABLE).is_none()
            );
        }
    }

    #[test]
    fn mutable_sender_is_limited_to_the_rustore_install_result() {
        let request = |package, receiver, flags| {
            let mut data = header(true, BROADCAST, package);
            for word in [u32::MAX, 0, u32::MAX, u32::MAX, 0, 0, u32::MAX] {
                data.extend(word.to_ne_bytes());
            }
            data.extend(super::super::string16(package));
            data.extend(super::super::string16(receiver));
            data.extend([0; 16]);
            for word in [u32::MAX - 1, u32::MAX, u32::MAX, flags, 0, 0] {
                data.extend(word.to_ne_bytes());
            }
            parse(&data, true, package)
        };
        let receiver = "ru.vk.store.lib.installer.session.SessionInstallerBroadcastReceiver";
        assert!(request("ru.vk.store", receiver, MUTABLE).is_some());
        assert!(request("ru.vk.store", "other.Receiver", MUTABLE).is_none());
        assert!(request("other.app", receiver, MUTABLE).is_none());
        assert!(request("ru.vk.store", receiver, MUTABLE | IMMUTABLE).is_none());
    }

    fn view_request(feature: bool, uri: &str, scope: Option<&str>, flags: u32) -> Vec<u8> {
        let mut data = header(feature, ACTIVITY, "example.app");
        string8(&mut data, "android.intent.action.VIEW");
        data.extend(1u32.to_ne_bytes()); // Uri.StringUri
        string8(&mut data, uri);
        for word in [u32::MAX, u32::MAX, 0x1000_8000, 0] {
            data.extend(word.to_ne_bytes()); // MIME, identifier, flags, extended flags
        }
        if let Some(package) = scope {
            string8(&mut data, package);
        } else {
            data.extend(u32::MAX.to_ne_bytes());
        }
        data.extend(u32::MAX.to_ne_bytes()); // null component
        data.extend([0; 16]);
        for word in [u32::MAX - 1, u32::MAX, u32::MAX, flags, 0, 0] {
            data.extend(word.to_ne_bytes());
        }
        data
    }

    #[test]
    fn notification_activity_identity_includes_uri_and_package_scope() {
        let flags = IMMUTABLE | UPDATE_CURRENT;
        for feature in [true, false] {
            let view = |uri, scope, flags| {
                parse(
                    &view_request(feature, uri, scope, flags),
                    feature,
                    "example.app",
                )
            };
            let uri = "example://item/123";
            let (first, _) = view(uri, None, flags).unwrap();
            assert_ne!(first, key(123));
            assert_ne!(first, view("example://item/456", None, flags).unwrap().0);
            assert_ne!(first, view(uri, Some("example.app"), flags).unwrap().0);
            assert_eq!(first, view(uri, None, IMMUTABLE | NO_CREATE).unwrap().0);
            assert!(view(uri, Some("other.app"), flags).is_none());
            assert!(view(uri, None, UPDATE_CURRENT).is_none());
            assert!(view("missing-scheme", None, flags).is_none());
            let data = view_request(feature, uri, None, flags);
            assert!(parse(&data, feature, "other.app").is_none());
            assert!(parse(&data[..data.len() - 4], feature, "example.app").is_none());
        }
    }

    #[test]
    fn tokens_reuse_identity_honor_no_create_and_replace_cancelled_tokens() {
        let request_code = 123;
        assert_eq!(token(key(request_code), IMMUTABLE | NO_CREATE), None);
        let first = token(key(request_code), IMMUTABLE).unwrap();
        assert!(is_token(first));
        assert_eq!(
            token(key(request_code), IMMUTABLE | UPDATE_CURRENT),
            Some(first)
        );
        let second = token(key(request_code), IMMUTABLE | CANCEL_CURRENT).unwrap();
        assert_ne!(first, second);
        assert_eq!(
            token(key(request_code), IMMUTABLE | NO_CREATE),
            Some(second)
        );
        assert_eq!(token(key(request_code + 1), IMMUTABLE | NO_CREATE), None);
    }
}
