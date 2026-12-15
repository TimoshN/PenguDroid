//! Report hosted Location permission checks consistently with the local
//! LocationManager. Other permissions stay with the ordinary Binder broker.

use super::*;

struct Policy {
    activity: [u32; 2],
    package: u32,
    uid: u32,
    fine: bool,
    coarse: bool,
}

static POLICY: Mutex<Option<Policy>> = Mutex::new(None);

#[no_mangle]
pub extern "C" fn __pengudroid_binder_set_location_permissions(
    activity: u32,
    device: u32,
    package: u32,
    uid: u32,
    fine: bool,
    coarse: bool,
) {
    *POLICY.lock().unwrap_or_else(|e| e.into_inner()) = Some(Policy {
        activity: [activity, device],
        package,
        uid,
        fine,
        coarse,
    });
}

impl Policy {
    fn status(&self, permission: &str, own_app: bool) -> Option<i32> {
        let allowed = match permission {
            "android.permission.ACCESS_FINE_LOCATION" => self.fine,
            "android.permission.ACCESS_COARSE_LOCATION" => self.coarse,
            "android.permission.ACCESS_BACKGROUND_LOCATION" => false,
            _ => return None,
        };
        Some(if own_app && allowed { 0 } else { -1 })
    }
}

pub(super) unsafe fn reply(tr: &TransactionData) -> Option<Reply> {
    let policy = POLICY.lock().unwrap_or_else(|e| e.into_inner());
    let policy = policy.as_ref()?;
    if tr.data_ptr == 0 || tr.data_size == 0 || tr.code == 0 {
        return None;
    }
    let parcel = std::slice::from_raw_parts(tr.data_ptr as *const u8, tr.data_size as usize);
    let hosted_uid = HOSTED_ANDROID_UID.load(Ordering::Acquire);
    let (permission, own_app) =
        if tr.target_handle == handle_for("activity") && policy.activity.contains(&tr.code) {
            let args = after_interface_token(parcel, "android.app.IActivityManager")?;
            let (permission, at) = read_string16(args, 0)?;
            let uid = u32_at(args, at + 4)?; // (permission, pid, uid [, deviceId])
            let default_device = tr.code == policy.activity[0] || u32_at(args, at + 8)? == 0;
            (permission, default_device && uid == hosted_uid)
        } else if tr.target_handle == handle_for("permissionmgr") {
            let args = after_interface_token(parcel, "android.permission.IPermissionManager")?;
            if tr.code == policy.package {
                let (package, at) = read_string16(args, 0)?;
                let (permission, at) = read_string16(args, at)?;
                let (device, at) = read_string16(args, at)?;
                let own = package.is_some()
                    && package.as_deref()
                        == HOSTED_PACKAGE
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_deref();
                (
                    permission,
                    own && device.as_deref() == Some("default:0") && u32_at(args, at)? == 0,
                )
            } else if tr.code == policy.uid {
                let (permission, at) = read_string16(args, 4)?;
                (
                    permission,
                    u32_at(args, 0)? == hosted_uid && u32_at(args, at)? == 0,
                )
            } else {
                return None;
            }
        } else {
            return None;
        };
    let result = policy.status(permission.as_deref()?, own_app)?;
    let mut parcel = 0i32.to_ne_bytes().to_vec();
    parcel.extend_from_slice(&result.to_ne_bytes());
    Some(Reply {
        parcel,
        objects: Vec::new(),
        flags: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_only_declared_foreground_location_permissions_for_hosted_app() {
        let mut policy = Policy {
            activity: [1, 2],
            package: 3,
            uid: 4,
            fine: true,
            coarse: false,
        };
        let fine = "android.permission.ACCESS_FINE_LOCATION";
        let coarse = "android.permission.ACCESS_COARSE_LOCATION";
        assert_eq!(policy.status(fine, true), Some(0));
        assert_eq!(policy.status(fine, false), Some(-1));
        assert_eq!(policy.status(coarse, true), Some(-1));
        policy.coarse = true;
        assert_eq!(policy.status(coarse, true), Some(0));
        assert_eq!(
            policy.status("android.permission.ACCESS_BACKGROUND_LOCATION", true),
            Some(-1)
        );
        assert_eq!(policy.status("android.permission.INTERNET", true), None);
    }
}
