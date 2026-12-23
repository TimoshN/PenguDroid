//! Package visibility and foreground location checks for the hosted user.
//! Other permissions of installed packages stay with the ordinary broker.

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

    // IPermissionManager.checkPermission(package, permission, persistentDeviceId, userId).
    // An empty successful Binder reply decodes as zero (PERMISSION_GRANTED).
    // A package missing from the hosted user's package registry cannot hold
    // any permission, even one unrelated to the location bridge.
    fn package_status(&self, args: &[u8], hosted: Option<&str>) -> Option<i32> {
        let (package, at) = read_string16(args, 0)?;
        let (permission, at) = read_string16(args, at)?;
        let (device, at) = read_string16(args, at)?;
        let user = u32_at(args, at)?;
        let own = package.is_some() && package.as_deref() == hosted;
        if user != 0 || (!own && published_webview(package.as_deref()).is_none()) {
            return Some(-1);
        }
        self.status(
            permission.as_deref()?,
            own && device.as_deref() == Some("default:0"),
        )
    }
}

fn permission_reply(result: i32) -> Reply {
    let mut parcel = 0i32.to_ne_bytes().to_vec();
    parcel.extend_from_slice(&result.to_ne_bytes());
    Reply {
        parcel,
        objects: Vec::new(),
        flags: 0,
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
                let hosted = HOSTED_PACKAGE.lock().unwrap_or_else(|e| e.into_inner());
                return policy
                    .package_status(args, hosted.as_deref())
                    .map(permission_reply);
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
    policy
        .status(permission.as_deref()?, own_app)
        .map(permission_reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_checks_deny_unknown_packages_without_granting_other_permissions() {
        let policy = Policy {
            activity: [1, 2],
            package: 3,
            uid: 4,
            fine: true,
            coarse: false,
        };
        let check = |package, permission, user: i32| {
            let mut args = string16(package);
            args.extend(string16(permission));
            args.extend(string16("default:0"));
            args.extend(user.to_ne_bytes());
            policy.package_status(&args, Some("org.example.host"))
        };
        let custom = "org.example.permission.REGISTER";
        let denied = check("org.example.absent", custom, 0).unwrap();
        let reply = permission_reply(denied);
        assert_eq!(reply.parcel, [0, 0, 0, 0, 255, 255, 255, 255]);
        assert_eq!(check("org.example.host", custom, 0), None);
        assert_eq!(check("org.example.host", custom, 1), Some(-1));
        let fine = "android.permission.ACCESS_FINE_LOCATION";
        assert_eq!(check("org.example.host", fine, 0), Some(0));
        assert_eq!(check("org.example.absent", fine, 0), Some(-1));
    }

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
