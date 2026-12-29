//! Android's own archive parser handles resource-backed manifest attributes,
//! platform defaults, compatibility flags and typed metadata. Installation
//! paths, process identity and signature verification remain host operations.
use super::{AppSpec, JObject, JValue, JniEnv};
use std::collections::HashMap;
use std::path::Path;

pub(super) fn package_manager(env: &JniEnv, context: JObject) -> Option<JObject> {
    if context.is_null() {
        return None;
    }
    let class = env.find_class("android/content/Context")?;
    let get = env.method_id(
        class,
        "getPackageManager",
        "()Landroid/content/pm/PackageManager;",
    )?;
    env.call_object(context, get, &[])
        .filter(|pm| !pm.is_null())
}

pub(super) fn read(env: &JniEnv, pm: JObject, apk: &Path, flags: i32) -> Option<JObject> {
    let class = env.find_class("android/content/pm/PackageManager")?;
    let parse = env.method_id(
        class,
        "getPackageArchiveInfo",
        "(Ljava/lang/String;I)Landroid/content/pm/PackageInfo;",
    )?;
    env.call_object(
        pm,
        parse,
        &[
            JValue {
                l: env.new_string_utf16(apk.to_str()?)?,
            },
            JValue { i: flags },
        ],
    )
    .filter(|info| !info.is_null())
}

/// All references belong to the main thread's current JNI frame.
pub(super) struct Archive {
    pub package: JObject,
    pub application: JObject,
    providers: JObject,
    by_name: HashMap<String, i32>,
}

impl Archive {
    pub fn parse(env: &JniEnv, thread: JObject, spec: &AppSpec<'_>) -> Option<Self> {
        // Parsing only base.apk would silently drop split metadata. The
        // existing bundle path knows the actual split paths and names.
        if !spec.splits.is_empty() {
            return None;
        }
        let _span = crate::launcher::launch_span("android.parse_package_archive");
        let at = env.find_class("android/app/ActivityThread")?;
        let get = env.method_id(at, "getSystemContext", "()Landroid/app/ContextImpl;")?;
        let context = env.call_object(thread, get, &[])?;
        let pm = package_manager(env, context)?;
        // Do not request signing data: only SigningJob's verified result is
        // eligible for publication, never an archive parser's fallback.
        const GET_PROVIDERS: i32 = 0x8;
        let flags = GET_PROVIDERS | pengudroid_proto::package_query::GET_META_DATA as i32;
        let package = read(env, pm, spec.apk, flags)?;
        let pi = env.find_class("android/content/pm/PackageInfo")?;
        let name = env.field_id(pi, "packageName", "Ljava/lang/String;")?;
        if env
            .get_string_utf16(env.object_field(package, name))?
            .as_str()
            != spec.package
        {
            return None;
        }
        let app = env.field_id(
            pi,
            "applicationInfo",
            "Landroid/content/pm/ApplicationInfo;",
        )?;
        let application = env.object_field(package, app);
        if application.is_null() {
            return None;
        }
        let field = env.field_id(pi, "providers", "[Landroid/content/pm/ProviderInfo;")?;
        let providers = env.object_field(package, field);
        // Keep the optional array out of PackageInfo queries. The individual
        // ProviderInfos are published by component and authority below.
        env.set_object_field(package, field, std::ptr::null_mut());
        let provider = env.find_class("android/content/pm/ProviderInfo")?;
        let name = env.field_id(provider, "name", "Ljava/lang/String;")?;
        let process = env.field_id(provider, "processName", "Ljava/lang/String;")?;
        let enabled = env.field_id(provider, "enabled", "Z")?;
        let mut by_name = HashMap::new();
        for index in 0..env.array_length(providers) {
            let _frame = env.local_frame(8)?;
            let info = env.array_get(providers, index);
            if info.is_null() || !env.boolean_field(info, enabled) {
                continue;
            }
            if env
                .get_string_utf16(env.object_field(info, process))
                .is_some_and(|p| p != spec.process_name)
            {
                continue;
            }
            let key = env.get_string_utf16(env.object_field(info, name))?;
            by_name.insert(key, index);
        }
        let ai = env.find_class("android/content/pm/ApplicationInfo")?;
        let integer = |name| Some(env.int_field(application, env.field_id(ai, name, "I")?));
        let flags = integer("flags")?;
        let compile_sdk = integer("compileSdkVersion")?;
        let icon = integer("icon")?;
        println!("apphost: Android archive metadata compileSdk={compile_sdk} flags={flags:#x} icon={icon:#x} primary_providers={}", by_name.len());
        Some(Self {
            package,
            application,
            providers,
            by_name,
        })
    }

    pub fn provider(&self, env: &JniEnv, name: &str) -> Option<JObject> {
        let info = env.array_get(self.providers, *self.by_name.get(name)?);
        (!info.is_null()).then_some(info)
    }
}
