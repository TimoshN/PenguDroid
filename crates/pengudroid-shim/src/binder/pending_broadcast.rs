//! Local identity for immutable, explicit PendingIntent broadcasts.
//!
//! AlarmManager is not backed by a host scheduler. Creating a token lets an
//! app register/cancel its own optional alarms, but the token does not dispatch
//! broadcasts, wake the device, or grant access to another package.

use super::{
    handle_for, push_flat_handle, read_string16, read_string8, u32_at, AtomicU32, Mutex, Ordering,
    Reply, TransactionData, BINDER_TYPE_BINDER, HOSTED_PACKAGE, NEXT_HANDLE,
};

const BROADCAST: u32 = 1;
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
    class: String,
    action: Option<String>,
}

fn parse(data: &[u8], with_feature: bool, hosted: &str) -> Option<(Key, u32)> {
    if data.get(8..12)? != b"TSYS" {
        return None;
    }
    let (descriptor, ty) = read_string16(data, 12)?;
    if descriptor.as_deref() != Some("android.app.IActivityManager")
        || u32_at(data, ty)? != BROADCAST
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
    // getBroadcastAsUser sends a null activity token and resultWho.
    if u32_at(data, at)? != BINDER_TYPE_BINDER || data.get(at + 8..at + 28)? != [0; 20] {
        return None;
    }
    let (who, at) = read_string16(data, at + 28)?;
    let request_code = u32_at(data, at)?;
    // One non-null Intent, with no associated typed options or resolved MIME type.
    if who.is_some() || u32_at(data, at + 4)? != 1 || u32_at(data, at + 8)? != 1 {
        return None;
    }
    let (action, uri) = read_string8(data, at + 12)?;
    if u32_at(data, uri)? != 0 {
        return None;
    }
    let (mime, at) = read_string8(data, uri + 4)?;
    let (identifier, at) = read_string8(data, at)?;
    let (scope, at) = read_string8(data, at + 8)?; // skip Intent flags
    let (target, at) = read_string16(data, at)?;
    let (class, at) = read_string16(data, at)?;
    if mime.is_some()
        || identifier.is_some()
        || scope.as_deref().is_some_and(|scope| scope != hosted)
        || target.as_deref() != Some(hosted)
        || data.get(at..at + 16)? != [0; 16]
    // no bounds, categories, selector or clip data
    {
        return None;
    }
    let class = class.filter(|name| !name.is_empty())?;
    // PendingIntent.getBroadcastAsUser sends a null resolvedTypes array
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
    if flags & IMMUTABLE == 0
        || flags & !(IMMUTABLE | UPDATE_CURRENT | CANCEL_CURRENT | NO_CREATE) != 0
    {
        return None;
    }
    Some((
        Key {
            package: package?,
            request_code,
            class,
            action,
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
            class: "example.app.Receiver".into(),
            action: Some("example.action".into()),
        }
    }

    fn request(feature: bool, target: &str, flags: u32) -> Vec<u8> {
        let mut data = vec![0; 8];
        data.extend_from_slice(b"TSYS");
        data.extend(super::super::string16("android.app.IActivityManager"));
        data.extend(BROADCAST.to_ne_bytes());
        data.extend(super::super::string16("example.app"));
        if feature {
            data.extend(u32::MAX.to_ne_bytes());
        }
        data.extend(BINDER_TYPE_BINDER.to_ne_bytes());
        data.extend([0; 24]); // activity token
        data.extend(u32::MAX.to_ne_bytes()); // resultWho
        data.extend(123u32.to_ne_bytes());
        data.extend(1u32.to_ne_bytes()); // Intent array length
        data.extend(1u32.to_ne_bytes()); // non-null Intent
        let action = b"example.action";
        data.extend((action.len() as u32).to_ne_bytes());
        data.extend(action);
        data.resize((data.len() + 4) & !3, 0); // NUL and String8 padding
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
