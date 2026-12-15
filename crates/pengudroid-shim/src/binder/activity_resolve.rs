//! Local `resolveIntent` for package-scoped, scheme-only default VIEW probes.
//! This reports declared handlers; it does not dispatch an implicit intent.

use super::{
    handle_for, read_string16, read_string8, u32_at, Reply, TransactionData,
    COMPONENT_ENABLED_SETTINGS, HOSTED_PACKAGE,
};
use std::collections::BTreeMap;
use std::sync::Mutex;

struct Handler {
    class: String,
    reply: Vec<u8>,
}

static RESOLVER: Mutex<(u32, BTreeMap<String, Handler>)> = Mutex::new((0, BTreeMap::new()));

fn valid_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// Publish a framework-marshalled ResolveInfo for an unambiguous hosted activity.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_view_scheme_reply(
    code: u32,
    scheme: *const u8,
    scheme_len: usize,
    class: *const u8,
    class_len: usize,
    body: *const u8,
    body_len: usize,
) -> bool {
    if code == 0
        || scheme.is_null()
        || !(1..=4096).contains(&scheme_len)
        || class.is_null()
        || !(1..=4096).contains(&class_len)
        || body.is_null()
        || !(4..=128 * 1024).contains(&body_len)
    {
        return false;
    }
    let Ok(scheme) = std::str::from_utf8(std::slice::from_raw_parts(scheme, scheme_len)) else {
        return false;
    };
    let Ok(class) = std::str::from_utf8(std::slice::from_raw_parts(class, class_len)) else {
        return false;
    };
    if !valid_scheme(scheme) {
        // Ignore invalid manifest schemes without losing other published entries.
        return true;
    }
    let mut resolver = RESOLVER.lock().unwrap_or_else(|e| e.into_inner());
    if resolver.0 != 0 && resolver.0 != code {
        return false;
    }
    resolver.0 = code;
    resolver.1.insert(
        scheme.to_owned(),
        Handler {
            class: class.to_owned(),
            reply: std::slice::from_raw_parts(body, body_len).to_vec(),
        },
    );
    true
}

/// Read the subset of the API-37 request that we can answer accurately.
fn scheme_probe(data: &[u8]) -> Option<(String, String)> {
    if data.get(8..12)? != b"TSYS" {
        return None;
    }
    let (descriptor, at) = read_string16(data, 12)?;
    if descriptor.as_deref() != Some("android.content.pm.IPackageManager") || u32_at(data, at)? != 1
    {
        return None;
    }
    let (action, at) = read_string8(data, at + 4)?;
    if action.as_deref() != Some("android.intent.action.VIEW")
        || !matches!(u32_at(data, at)?, 1..=3)
    {
        return None;
    }
    // API-37 Uri parcels use String8 for the encoded text, including Builder's
    // HierarchicalUri. Accept only a bare scheme, e.g. "myapp:".
    let (uri, at) = read_string8(data, at + 4)?;
    let uri = uri?;
    let scheme = uri
        .strip_suffix(':')
        .filter(|scheme| valid_scheme(scheme))?;
    let (mime, at) = read_string8(data, at)?;
    let (_, at) = read_string8(data, at)?; // identifier
    let (package, at) = read_string8(data, at + 8)?; // skip flags and extendedFlags
                                                     // No explicit component, bounds, categories, or selector.
    if mime.is_some() || u32_at(data, at)? != u32::MAX || data.get(at + 4..at + 16)? != [0; 12] {
        return None;
    }
    // The final AIDL arguments are resolvedType (null), flags (long), userId.
    let args = data.len().checked_sub(16)?;
    const MATCH_DEFAULT_ONLY: u32 = 0x0001_0000;
    if args < at + 16
        || u32_at(data, args)? != u32::MAX
        || !matches!(u32_at(data, args + 4)?, 0 | MATCH_DEFAULT_ONLY)
        || u32_at(data, args + 8)? != 0
        || u32_at(data, args + 12)? != 0
    {
        return None;
    }
    Some((package?, scheme.to_owned()))
}

pub(super) unsafe fn transaction(tr: &TransactionData) -> Option<Reply> {
    if tr.target_handle != handle_for("package") || tr.data_size == 0 || tr.data_ptr == 0 {
        return None;
    }
    let resolver = RESOLVER.lock().unwrap_or_else(|e| e.into_inner());
    if tr.code != resolver.0 {
        return None;
    }
    let data = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
    let mut parcel = vec![0; 4]; // AIDL EX_NONE
    let entry = scheme_probe(data).and_then(|(package, scheme)| {
        let hosted = HOSTED_PACKAGE.lock().unwrap_or_else(|e| e.into_inner());
        if hosted.as_deref() != Some(package.as_str()) {
            return None;
        }
        let handler = resolver.1.get(&scheme)?;
        let states = COMPONENT_ENABLED_SETTINGS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if matches!(states.get(&(package, handler.class.clone())), Some(2..=4)) {
            return None;
        }
        if super::trace_enabled() {
            super::diag(&format!(
                "[binder] resolveIntent {scheme}: -> {}\n",
                handler.class
            ));
        }
        Some(&handler.reply)
    });
    parcel.extend_from_slice(&u32::from(entry.is_some()).to_ne_bytes());
    if let Some(bytes) = entry {
        parcel.extend_from_slice(bytes);
    }
    Some(Reply {
        parcel,
        objects: Vec::new(),
        flags: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binder::aidl_interface_token;

    fn push_string8(data: &mut Vec<u8>, value: &str) {
        data.extend((value.len() as u32).to_ne_bytes());
        data.extend(value.as_bytes());
        data.resize((data.len() + 4) & !3, 0); // NUL and alignment
    }

    fn probe(action: &str, uri: &str, component: u32, category_count: u32, flags: u64) -> Vec<u8> {
        let mut data = aidl_interface_token("android.content.pm.IPackageManager");
        data.extend(1u32.to_ne_bytes()); // typed Intent present
        push_string8(&mut data, action);
        data.extend(3u32.to_ne_bytes()); // HierarchicalUri
        push_string8(&mut data, uri);
        data.extend([0xff; 8]); // no type or identifier
        data.extend([0; 8]); // no flags or extendedFlags
        push_string8(&mut data, "example.host");
        data.extend(component.to_ne_bytes());
        data.extend([0; 4]); // no source bounds
        data.extend(category_count.to_ne_bytes());
        data.extend([0; 8]); // no selector or clip data
        data.extend(0xffff_fffeu32.to_ne_bytes()); // USER_CURRENT content hint
        data.extend(u32::MAX.to_ne_bytes()); // no extras
        data.extend([0; 8]); // no original Intent or creator token
        data.extend(u32::MAX.to_ne_bytes()); // unresolved MIME type
        data.extend(flags.to_ne_bytes());
        data.extend([0; 4]); // Android user zero
        data
    }

    #[test]
    fn matches_only_the_supported_scheme_probe_shape() {
        let view = "android.intent.action.VIEW";
        let default_only = 0x10000;
        let valid = probe(view, "host+demo:", u32::MAX, 0, default_only);
        assert_eq!(
            scheme_probe(&valid),
            Some(("example.host".into(), "host+demo".into()))
        );
        for malformed in [
            probe(
                "android.intent.action.SEND",
                "host+demo:",
                u32::MAX,
                0,
                default_only,
            ),
            probe(view, "host+demo://elsewhere", u32::MAX, 0, default_only),
            probe(view, "host+demo:", 1, 0, default_only),
            probe(view, "host+demo:", u32::MAX, 1, default_only),
            probe(view, "host+demo:", u32::MAX, 0, 0x100000), // MATCH_SYSTEM_ONLY
        ] {
            assert_eq!(scheme_probe(&malformed), None);
        }
        assert_eq!(scheme_probe(&valid[..30]), None);
    }
}
