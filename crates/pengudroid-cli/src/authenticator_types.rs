//! Publish an in-process IAccountManager before the app can cache a proxy.
//! Only enabled authenticator services from this APK own account types.
use super::{app_context, AppSpec, JObject, JValue, JniEnv};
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

const DEX: &[u8] = include_bytes!("../../../runtime/accounts/classes.dex");

pub(super) fn install(
    env: &JniEnv,
    thread: JObject,
    loaded_apk: Option<JObject>,
    spec: &AppSpec<'_>,
) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let context = app_context(env, thread, loaded_apk)?;
    let ctx = env.find_class("android/content/Context")?;
    let get = env.method_id(ctx, "getResources", "()Landroid/content/res/Resources;")?;
    let res = env
        .call_object(context, get, &[])
        .filter(|v| !v.is_null())?;
    let services: Vec<_> = spec
        .services
        .iter()
        .filter_map(|s| descriptor_resource(s).map(|id| (s.name.clone(), id)))
        .collect();
    let descriptions = env.new_object_array(
        services.len().try_into().ok()?,
        env.find_class(DESCRIPTION)?,
        std::ptr::null_mut(),
    )?;
    for (i, (_, id)) in services.iter().enumerate() {
        let _entry = env.local_frame(48)?;
        let Some(obj) = description(env, res, spec.package, *id) else {
            eprintln!("apphost: invalid authenticator metadata resource {id:#x}");
            continue;
        };
        env.set_object_array_element(descriptions, i as i32, obj);
        env.exception_check().then_some(())?;
    }
    let names = env.string_array(
        &services
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>(),
    )?;
    let bridge = env.load_embedded_class(DEX, "org.pengudroid.runtime.AccountBridge")?;
    let install = env.static_method_id(
        bridge,
        "install",
        "(Landroid/content/Context;[Landroid/accounts/AuthenticatorDescription;[Ljava/lang/String;)V",
    )?;
    env.call_static_void(
        bridge,
        install,
        &[
            JValue { l: context },
            JValue { l: descriptions },
            JValue { l: names },
        ],
    )
    .then_some(())?;
    println!("apphost: local AccountManager installed");
    Some(())
}

fn description(env: &JniEnv, res: JObject, package: &str, id: i32) -> Option<JObject> {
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
        let descriptor = (|| {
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
            env.new_object(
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
            )
        })();
        env.call_void(a, recycle, &[]);
        descriptor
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
            process: None,
            init_order: 0,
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
