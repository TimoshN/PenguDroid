//! API-37 IPackageManager metadata. JNI runs only on the publisher's thread;
//! Binder workers copy a complete, already-marshalled framework object.
use super::{
    after_interface_token, diag, published_webview, read_string16, trace_enabled, APPLICATION_INFO,
    HOSTED_PACKAGE, IPM_GET_APPLICATION_INFO, PACKAGE_INFO,
};
use pengudroid_proto::package_query::{index, Parcel, COUNT};
use std::collections::BTreeMap;
use std::sync::Mutex;

pub(super) static REPLIES: Mutex<BTreeMap<String, Vec<Vec<u8>>>> = Mutex::new(BTreeMap::new());

/// Publish every variant together so readers cannot observe mixed generations.
///
/// # Safety
/// `name` points to `name_len` UTF-8 bytes and `views` to `count` aligned
/// descriptors. Each descriptor borrows its buffer until this call returns.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_binder_set_package_queries_v1(
    name: *const u8,
    name_len: usize,
    views: *const Parcel,
    count: usize,
) -> bool {
    if name.is_null() || !(1..=4096).contains(&name_len) || views.is_null() || count != COUNT {
        return false;
    }
    let Ok(name) = std::str::from_utf8(std::slice::from_raw_parts(name, name_len)) else {
        return false;
    };
    let views = std::slice::from_raw_parts(views, count);
    if views
        .iter()
        .any(|v| v.data.is_null() || !(4..=1024 * 1024).contains(&v.len))
    {
        return false;
    }
    let replies = views
        .iter()
        .map(|v| std::slice::from_raw_parts(v.data, v.len).to_vec())
        .collect();
    REPLIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(name.to_owned(), replies);
    true
}

fn arguments(data: &[u8]) -> Option<(Option<String>, u64, u32)> {
    let args = after_interface_token(data, "android.content.pm.IPackageManager")?;
    let (name, at) = read_string16(args, 0)?;
    // Parcel.writeLong uses 4-byte alignment on both ARM ABIs.
    let flags = u64::from_le_bytes(args.get(at..at + 8)?.try_into().ok()?);
    let user = u32::from_le_bytes(args.get(at + 8..)?.try_into().ok()?);
    Some((name, flags, user))
}

// API-37 IPackageManager.Stub. getPackageUid takes the same arguments
// as getPackageInfo but returns an int, including INVALID_UID on misses.
pub(super) const GET_PACKAGE_UID: u32 = 5;
pub(super) const GET_NAME_FOR_UID: u32 = 21;
pub(super) const GET_INSTALL_SOURCE_INFO: u32 = 55;

// getInstallSourceInfo(String, int) has no flags argument. Distinguish an
// invalid parcel from a valid lookup of a package that is not installed.
pub(super) fn install_source_visible(data: &[u8]) -> Option<bool> {
    let args = after_interface_token(data, "android.content.pm.IPackageManager")?;
    let (name, at) = read_string16(args, 0)?;
    let user = u32::from_le_bytes(args.get(at..)?.try_into().ok()?);
    Some(user == current_user()
        && name.is_some()
        && *HOSTED_PACKAGE.lock().unwrap_or_else(|e| e.into_inner()) == name)
}

fn current_user() -> u32 {
    #[cfg(target_os = "android")]
    {
        unsafe { libc::getuid() / 100_000 } // UserHandle.PER_USER_RANGE
    }
    #[cfg(not(target_os = "android"))]
    {
        0
    }
}

pub(super) fn reply(code: u32, data: &[u8], parcel: &mut Vec<u8>) -> bool {
    let Some((name, flags, user)) = arguments(data) else {
        return false;
    };
    let application = code == IPM_GET_APPLICATION_INFO;
    let hosted =
        name.is_some() && *HOSTED_PACKAGE.lock().unwrap_or_else(|e| e.into_inner()) == name;
    if code == GET_PACKAGE_UID {
        let uid = if hosted && user == current_user() {
            #[cfg(target_os = "android")]
            let uid = unsafe { libc::getuid() };
            #[cfg(not(target_os = "android"))]
            let uid = super::HOSTED_ANDROID_UID.load(std::sync::atomic::Ordering::Acquire);
            uid
        } else {
            u32::MAX
        };
        parcel.extend_from_slice(&uid.to_le_bytes());
        return true;
    }
    let provider = if !hosted {
        published_webview(name.as_deref())
    } else {
        None
    };
    let snapshots = REPLIES.lock().unwrap_or_else(|e| e.into_inner());
    let legacy;
    let bytes: &[u8] = if user != current_user() || (!hosted && provider.is_none()) {
        &[]
    } else if let Some(variants) = name.as_ref().and_then(|n| snapshots.get(n)) {
        &variants[index(application, flags)]
    } else if let Some(view) = provider.as_ref() {
        // Hosts predating the variant ABI publish a single serialized reply.
        if application {
            &view.application
        } else {
            &view.package
        }
    } else {
        let table = if application {
            &APPLICATION_INFO
        } else {
            &PACKAGE_INFO
        };
        legacy = table.lock().unwrap_or_else(|e| e.into_inner());
        &legacy
    };
    // AIDL readTypedObject always requires a presence word, even on a miss.
    parcel.extend_from_slice(&u32::from(!bytes.is_empty()).to_le_bytes());
    parcel.extend_from_slice(bytes);
    if trace_enabled() {
        let kind = if application {
            "ApplicationInfo"
        } else {
            "PackageInfo"
        };
        unsafe { diag(&format!("[binder]   -> {kind} ({} bytes)\n", bytes.len())) };
    }
    true
}
