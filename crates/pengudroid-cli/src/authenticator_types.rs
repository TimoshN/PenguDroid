//! Advertise only the hosted APK's declared authenticator metadata. No host
//! accounts, credentials or other AccountManager operations are involved.
use super::{marshal_object, shim_symbol, AppSpec, JObject, JValue, JniEnv};
use crate::apk::{Component, MetaValue};

const ACTION: &str = "android.accounts.AccountAuthenticator";
const DESCRIPTION: &str = "android/accounts/AuthenticatorDescription";

fn descriptor_resource(service: &Component) -> Option<i32> {
    if !service.enabled || !service.service_actions.iter().any(|a| a == ACTION) {
        return None;
    }
    let (_, MetaValue::Ref(id)) = service.meta.iter().find(|(key, _)| key == ACTION)? else {
        return None;
    };
    (*id != 0).then_some(*id as i32)
}

pub(super) fn install(env: &JniEnv, spec: &AppSpec<'_>) -> Option<()> {
    let mut descriptors = spec
        .services
        .iter()
        .filter_map(descriptor_resource)
        .peekable();
    descriptors.peek()?;
    let _frame = env.local_frame(24)?;
    let thread = env.find_class("android/app/ActivityThread")?;
    let current =
        env.static_method_id(thread, "currentApplication", "()Landroid/app/Application;")?;
    let app = env
        .call_static_object(thread, current, &[])
        .filter(|v| !v.is_null())?;
    let context = env.find_class("android/content/Context")?;
    let get = env.method_id(context, "getResources", "()Landroid/content/res/Resources;")?;
    let res = env.call_object(app, get, &[]).filter(|v| !v.is_null())?;
    let mut body = vec![0; 4]; // AIDL typed array length
    let mut count = 0i32;
    for id in descriptors {
        let _entry = env.local_frame(48)?;
        let Some(bytes) = description(env, res, spec.package, id) else {
            eprintln!("apphost: invalid authenticator metadata resource {id:#x}");
            continue;
        };
        body.extend(1i32.to_ne_bytes()); // non-null Parcelable
        body.extend(bytes);
        count += 1;
    }
    if count == 0 {
        return None;
    }
    body[..4].copy_from_slice(&count.to_ne_bytes());
    let stub = env.find_class("android/accounts/IAccountManager$Stub")?;
    let field = env.static_field_id(stub, "TRANSACTION_getAuthenticatorTypes", "I")?;
    let code = u32::try_from(env.static_int_field(stub, field)).ok()?;
    let setter: unsafe extern "C" fn(*const u8, usize, u32, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(shim_symbol("__pengudroid_binder_set_reply")?) };
    let service = b"account";
    if !unsafe {
        setter(
            service.as_ptr(),
            service.len(),
            code,
            body.as_ptr(),
            body.len(),
        )
    } {
        return None;
    }
    println!("apphost: published {count} local authenticator descriptions (transaction {code})");
    Some(())
}

fn description(env: &JniEnv, res: JObject, package: &str, id: i32) -> Option<Vec<u8>> {
    let resources = env.find_class("android/content/res/Resources")?;
    let xml = env.find_class("android/content/res/XmlResourceParser")?;
    let get = env.method_id(
        resources,
        "getXml",
        "(I)Landroid/content/res/XmlResourceParser;",
    )?;
    let next = env.method_id(xml, "next", "()I")?;
    let name = env.method_id(xml, "getName", "()Ljava/lang/String;")?;
    let close = env.method_id(xml, "close", "()V")?;
    let parser = env
        .call_object(res, get, &[JValue { i: id }])
        .filter(|p| !p.is_null())?;
    let result = (|| {
        loop {
            match env.call_int(parser, next, &[])? {
                1 => return None, // END_DOCUMENT
                2 => break,       // START_TAG
                _ => continue,
            }
        }
        let tag = env.call_object(parser, name, &[])?;
        if env.get_string(tag)? != "account-authenticator" {
            return None;
        }
        // Use the runtime's styleable indices and Resources so that references
        // to localized strings, icons and preferences retain their real types.
        let style = env.find_class("com/android/internal/R$styleable")?;
        let attrs = env.static_object_field(
            style,
            env.static_field_id(style, "AccountAuthenticator", "[I")?,
        );
        let obtain = env.method_id(
            resources,
            "obtainAttributes",
            "(Landroid/util/AttributeSet;[I)Landroid/content/res/TypedArray;",
        )?;
        let typed = env.find_class("android/content/res/TypedArray")?;
        let recycle = env.method_id(typed, "recycle", "()V")?;
        let a = env
            .call_object(res, obtain, &[JValue { l: parser }, JValue { l: attrs }])
            .filter(|a| !a.is_null())?;
        let bytes = (|| {
            let index = |name: &str| {
                let field =
                    env.static_field_id(style, &format!("AccountAuthenticator_{name}"), "I")?;
                Some(JValue {
                    i: env.static_int_field(style, field),
                })
            };
            let string = env.method_id(typed, "getString", "(I)Ljava/lang/String;")?;
            let kind = env.call_object(a, string, &[index("accountType")?])?;
            if kind.is_null() || env.get_string(kind)?.is_empty() {
                return None;
            }
            let resource = env.method_id(typed, "getResourceId", "(II)I")?;
            let value = |name| {
                Some(JValue {
                    i: env.call_int(a, resource, &[index(name)?, JValue { i: 0 }])?,
                })
            };
            let boolean = env.method_id(typed, "getBoolean", "(IZ)Z")?;
            let custom =
                env.call_boolean(a, boolean, &[index("customTokens")?, JValue { z: 0 }])?;
            let class = env.find_class(DESCRIPTION)?;
            let ctor = env.method_id(
                class,
                "<init>",
                "(Ljava/lang/String;Ljava/lang/String;IIIIZ)V",
            )?;
            let obj = env.new_object(
                class,
                ctor,
                &[
                    JValue { l: kind },
                    JValue {
                        l: env.new_string(package),
                    },
                    value("label")?,
                    value("icon")?,
                    value("smallIcon")?,
                    value("accountPreferences")?,
                    JValue { z: custom as u8 },
                ],
            )?;
            marshal_object(env, obj, DESCRIPTION)
        })();
        env.call_void(a, recycle, &[]);
        bytes
    })();
    env.call_void(parser, close, &[]);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_enabled_authenticator_services_with_xml_resource_qualify() {
        let mut service = Component {
            name: "example.Authenticator".into(),
            exported: false,
            enabled: true,
            is_launcher: false,
            theme: None,
            authority: None,
            grant_uri_permissions: false,
            isolated_process: false,
            service_actions: vec![ACTION.into()],
            default_view_schemes: vec![],
            browsable_view_uris: vec![],
            reuse_top: false,
            meta: vec![(ACTION.into(), MetaValue::Ref(0x7f010002))],
            screen_orientation: None,
            config_changes: 0,
        };
        assert_eq!(descriptor_resource(&service), Some(0x7f010002));
        service.enabled = false;
        assert_eq!(descriptor_resource(&service), None);
        service.enabled = true;
        service.service_actions.clear();
        assert_eq!(descriptor_resource(&service), None);
        service.service_actions.push(ACTION.into());
        service.meta[0].1 = MetaValue::Int(0x7f010002);
        assert_eq!(descriptor_resource(&service), None);
        service.meta[0] = ("other".into(), MetaValue::Ref(0x7f010002));
        assert_eq!(descriptor_resource(&service), None);
    }
}
