//! Build API-37 PackageManager replies before publishing the package. Keep
//! Binder workers out of ART, and let Android serialize all Parcelable fields.
use super::{marshal_object, shim_symbol, JObject, JValue, JniEnv};
use pengudroid_proto::package_query::{
    Parcel, COUNT, GET_META_DATA, GET_SIGNATURES, GET_SIGNING_CERTIFICATES, PACKAGE_FLAGS,
};
use std::ptr;

const PACKAGE: &str = "android/content/pm/PackageInfo";
const APPLICATION: &str = "android/content/pm/ApplicationInfo";

/// `info` is the publisher's private PackageInfo, not a live LoadedApk.
/// Restore it even on a failed marshalling pass: WebView also uses the full
/// object for IWebViewUpdateService, independent of PackageManager queries.
pub(super) fn publish(env: &JniEnv, info: JObject) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let class = env.find_class(PACKAGE)?;
    let name = env.get_string(env.object_field(
        info,
        env.field_id(class, "packageName", "Ljava/lang/String;")?,
    ))?;
    let app_field = env.field_id(
        class,
        "applicationInfo",
        "Landroid/content/pm/ApplicationInfo;",
    )?;
    let legacy_field = env.field_id(class, "signatures", "[Landroid/content/pm/Signature;")?;
    let signing_field = env.field_id(class, "signingInfo", "Landroid/content/pm/SigningInfo;")?;
    let app = env.object_field(info, app_field);
    let signatures = env.object_field(info, legacy_field);
    let signing = env.object_field(info, signing_field);
    if app.is_null() {
        return None;
    }

    // ApplicationInfo is shared with AppBindData, providers and services.
    // Never clear the original application's metadata, even momentarily.
    let ai = env.find_class(APPLICATION)?;
    let copy = env.method_id(ai, "<init>", "(Landroid/content/pm/ApplicationInfo;)V")?;
    let plain = env.new_object(ai, copy, &[JValue { l: app }])?;
    env.set_object_field(
        plain,
        env.field_id(ai, "metaData", "Landroid/os/Bundle;")?,
        ptr::null_mut(),
    );
    let mut replies = Vec::with_capacity(COUNT);
    let result = (|| {
        for flags in PACKAGE_FLAGS {
            let _iteration = env.local_frame(8)?;
            let include = |bit, value| {
                if flags & bit != 0 {
                    value
                } else {
                    ptr::null_mut()
                }
            };
            env.set_object_field(
                info,
                app_field,
                if flags & GET_META_DATA != 0 {
                    app
                } else {
                    plain
                },
            );
            env.set_object_field(info, legacy_field, include(GET_SIGNATURES, signatures));
            env.set_object_field(
                info,
                signing_field,
                include(GET_SIGNING_CERTIFICATES, signing),
            );
            replies.push(marshal_object(env, info, PACKAGE)?);
        }
        Some(())
    })();
    env.set_object_field(info, app_field, app);
    env.set_object_field(info, legacy_field, signatures);
    env.set_object_field(info, signing_field, signing);
    result?;
    replies.push(marshal_object(env, plain, APPLICATION)?);
    replies.push(marshal_object(env, app, APPLICATION)?);

    let views: Vec<_> = replies
        .iter()
        .map(|bytes| Parcel {
            data: bytes.as_ptr(),
            len: bytes.len(),
        })
        .collect();
    let setter = shim_symbol("__pengudroid_binder_set_package_queries_v1")?;
    // SAFETY: the matching shim copies every view synchronously. All buffers
    // and the package name stay alive until it returns.
    let install: unsafe extern "C" fn(*const u8, usize, *const Parcel, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    unsafe { install(name.as_ptr(), name.len(), views.as_ptr(), views.len()) }.then_some(())
}

/// Check the ordinary hosted package publication through the real AIDL proxy.
/// Called only in the standalone bind probe, before guest initialization.
pub(super) fn probe_archive(env: &JniEnv, app: JObject, providers: JObject) -> Option<()> {
    let _frame = env.local_frame(64)?;
    let thread = env.find_class("android/app/ActivityThread")?;
    let get_pm = env.static_method_id(
        thread,
        "getPackageManager",
        "()Landroid/content/pm/IPackageManager;",
    )?;
    let pm = env
        .call_static_object(thread, get_pm, &[])
        .filter(|p| !p.is_null())?;
    let ipm = env.find_class("android/content/pm/IPackageManager")?;
    let ai = env.find_class(APPLICATION)?;
    let package = env.object_field(app, env.field_id(ai, "packageName", "Ljava/lang/String;")?);
    let args = [
        JValue { l: package },
        JValue {
            j: GET_META_DATA as i64,
        },
        JValue { i: 0 },
    ];
    let get = env.method_id(
        ipm,
        "getPackageInfo",
        "(Ljava/lang/String;JI)Landroid/content/pm/PackageInfo;",
    )?;
    let info = env.call_object(pm, get, &args).filter(|o| !o.is_null())?;
    let pi = env.find_class(PACKAGE)?;
    if !env
        .object_field(
            info,
            env.field_id(pi, "providers", "[Landroid/content/pm/ProviderInfo;")?,
        )
        .is_null()
    {
        return None;
    }
    let nested = env.object_field(
        info,
        env.field_id(
            pi,
            "applicationInfo",
            "Landroid/content/pm/ApplicationInfo;",
        )?,
    );
    let get = env.method_id(
        ipm,
        "getApplicationInfo",
        "(Ljava/lang/String;JI)Landroid/content/pm/ApplicationInfo;",
    )?;
    let direct = env.call_object(pm, get, &args)?;
    for item in [nested, direct] {
        if item.is_null() {
            return None;
        }
        for field in [
            "flags",
            "privateFlags",
            "uid",
            "icon",
            "labelRes",
            "compileSdkVersion",
            "targetSdkVersion",
        ] {
            let id = env.field_id(ai, field, "I")?;
            if env.int_field(app, id) != env.int_field(item, id) {
                return None;
            }
        }
        for field in [
            "packageName",
            "processName",
            "sourceDir",
            "dataDir",
            "nativeLibraryDir",
        ] {
            let id = env.field_id(ai, field, "Ljava/lang/String;")?;
            if env.get_string_utf16(env.object_field(app, id))?
                != env.get_string_utf16(env.object_field(item, id))?
            {
                return None;
            }
        }
    }
    let list = env.find_class("java/util/List")?;
    let count = env.call_int(providers, env.method_id(list, "size", "()I")?, &[])?;
    let at = env.method_id(list, "get", "(I)Ljava/lang/Object;")?;
    let cls = env.find_class("android/content/pm/ProviderInfo")?;
    let resolve = env.method_id(
        ipm,
        "resolveContentProvider",
        "(Ljava/lang/String;JI)Landroid/content/pm/ProviderInfo;",
    )?;
    for index in 0..count {
        let _entry = env.local_frame(16)?;
        let original = env
            .call_object(providers, at, &[JValue { i: index }])
            .filter(|p| !p.is_null())?;
        let authority = env.object_field(
            original,
            env.field_id(cls, "authority", "Ljava/lang/String;")?,
        );
        let names = env.get_string_utf16(authority)?;
        for name in names.split(';') {
            let _query = env.local_frame(8)?;
            let found = env
                .call_object(
                    pm,
                    resolve,
                    &[
                        JValue {
                            l: env.new_string_utf16(name)?,
                        },
                        args[1],
                        args[2],
                    ],
                )
                .filter(|p| !p.is_null())?;
            for field in ["directBootAware", "exported", "grantUriPermissions"] {
                let id = env.field_id(cls, field, "Z")?;
                if env.boolean_field(original, id) != env.boolean_field(found, id) {
                    return None;
                }
            }
            let name = env.field_id(cls, "name", "Ljava/lang/String;")?;
            if env.get_string_utf16(env.object_field(original, name))?
                != env.get_string_utf16(env.object_field(found, name))?
            {
                return None;
            }
        }
    }
    println!("package-query: archive metadata and {count} hosted providers survived Binder");
    Some(())
}

/// Exercise actual API-37 proxy -> shim -> Parcelable round trips in a
/// standalone art-test process. Only use the sysroot's signed framework APK.
pub fn probe(env: &JniEnv) -> Option<()> {
    use super::{install_hosted_package, new_instance, parse_apk_signing, require_android17};
    let _frame = env.local_frame(64)?;
    require_android17(env)?;
    let apk = std::path::PathBuf::from(std::env::var_os("ANDROID_ROOT")?)
        .join("framework/framework-res.apk");
    let (signing, legacy) = parse_apk_signing(env, &apk, 37)?;
    let (class, info) = new_instance(env, PACKAGE)?;
    let (ai, app) = new_instance(env, APPLICATION)?;
    let (_, metadata) = new_instance(env, "android/os/Bundle")?;
    let package = env.new_string("android");
    install_hosted_package(env, "android")?;
    let app_field = env.field_id(
        class,
        "applicationInfo",
        "Landroid/content/pm/ApplicationInfo;",
    )?;
    let signature_field = env.field_id(class, "signatures", "[Landroid/content/pm/Signature;")?;
    let signing_field = env.field_id(class, "signingInfo", "Landroid/content/pm/SigningInfo;")?;
    let meta_field = env.field_id(ai, "metaData", "Landroid/os/Bundle;")?;
    env.set_object_field(
        info,
        env.field_id(class, "packageName", "Ljava/lang/String;")?,
        package,
    );
    env.set_object_field(
        app,
        env.field_id(ai, "packageName", "Ljava/lang/String;")?,
        package,
    );
    env.set_object_field(app, meta_field, metadata);
    env.set_object_field(info, app_field, app);
    env.set_object_field(info, signature_field, legacy);
    env.set_object_field(info, signing_field, signing);
    publish(env, info)?;
    if !env.is_same_object(env.object_field(app, meta_field), metadata)
        || !env.is_same_object(env.object_field(info, app_field), app)
        || !env.is_same_object(env.object_field(info, signature_field), legacy)
        || !env.is_same_object(env.object_field(info, signing_field), signing)
    {
        return None;
    }
    let thread = env.find_class("android/app/ActivityThread")?;
    let get_pm = env.static_method_id(
        thread,
        "getPackageManager",
        "()Landroid/content/pm/IPackageManager;",
    )?;
    let pm = env
        .call_static_object(thread, get_pm, &[])
        .filter(|p| !p.is_null())?;
    let ipm = env.find_class("android/content/pm/IPackageManager")?;
    let get_package = env.method_id(
        ipm,
        "getPackageInfo",
        "(Ljava/lang/String;JI)Landroid/content/pm/PackageInfo;",
    )?;
    let get_app = env.method_id(
        ipm,
        "getApplicationInfo",
        "(Ljava/lang/String;JI)Landroid/content/pm/ApplicationInfo;",
    )?;
    let signature = env.find_class("android/content/pm/Signature")?;
    let equals = env.method_id(signature, "equals", "(Ljava/lang/Object;)Z")?;
    let si = env.find_class("android/content/pm/SigningInfo")?;
    let signers = env.method_id(
        si,
        "getApkContentsSigners",
        "()[Landroid/content/pm/Signature;",
    )?;
    for flags in PACKAGE_FLAGS {
        let _iteration = env.local_frame(20)?;
        let args = [
            JValue { l: package },
            JValue {
                j: (flags | (1 << 40)) as i64,
            },
            JValue { i: 0 },
        ];
        let pi = env
            .call_object(pm, get_package, &args)
            .filter(|p| !p.is_null())?;
        let direct = env
            .call_object(pm, get_app, &args)
            .filter(|p| !p.is_null())?;
        let nested = env.object_field(pi, app_field);
        if nested.is_null() {
            return None;
        }
        for application in [direct, nested] {
            if env.object_field(application, meta_field).is_null() != (flags & GET_META_DATA == 0) {
                return None;
            }
        }
        let old = env.object_field(pi, signature_field);
        let modern = env.object_field(pi, signing_field);
        if old.is_null() != (flags & GET_SIGNATURES == 0)
            || modern.is_null() != (flags & GET_SIGNING_CERTIFICATES == 0)
        {
            return None;
        }
        let same = |a, b| {
            let count = env.array_length(a);
            count > 0
                && count == env.array_length(b)
                && (0..count).all(|i| {
                    env.call_boolean(
                        env.array_get(a, i),
                        equals,
                        &[JValue {
                            l: env.array_get(b, i),
                        }],
                    ) == Some(true)
                })
        };
        if !old.is_null() && !same(old, legacy) {
            return None;
        }
        if !modern.is_null()
            && !same(
                env.call_object(modern, signers, &[])?,
                env.call_object(signing, signers, &[])?,
            )
        {
            return None;
        }
    }
    println!("package-query: all 8 API-37 projections and verified signers passed");
    Some(())
}
