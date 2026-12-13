//! Local, read-only Android providers for Aurora attachments.
use crate::jni::{JObject, JValue, JniEnv};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const DEX: &[u8] = include_bytes!("../../../runtime/attachments/classes.dex");
const CLASS: &str = "org.pengudroid.runtime.AttachmentProvider";
const AUTHORITY: &str = "org.pengudroid.attachments";
static INSTALLED: AtomicBool = AtomicBool::new(false);

pub(super) fn picked_directory(data_dir: &Path) -> Option<PathBuf> {
    // These are imports from outside Android, so keep them in a host-side
    // interchange directory, not in the Android app's private data tree.
    Some(
        PathBuf::from(std::env::var_os("XDG_DATA_HOME")?)
            .join("pengudroid/attachments")
            .join(data_dir.file_name()?),
    )
}

/// Install before `Application.onCreate` can start querying MediaStore. When
/// possible use a ContextImpl for the already prepared LoadedApk; the fallback
/// uses the real Application if early context creation is unavailable.
pub(super) fn install(
    env: &JniEnv,
    thread: JObject,
    loaded_apk: Option<JObject>,
    app_info: JObject,
    package: &str,
    data_dir: &Path,
) -> bool {
    let Some(_frame) = env.local_frame(64) else {
        return false;
    };
    if context(env, thread, loaded_apk)
        .and_then(|context| install_local(env, thread, context, app_info, package, data_dir))
        .is_some()
    {
        INSTALLED.store(true, Ordering::Release);
        let when = if loaded_apk.is_some() { "before" } else { "after" };
        println!("apphost: installed local attachment and media providers {when} application bind");
        true
    } else {
        env.describe_exception();
        eprintln!("apphost: local attachment provider unavailable");
        false
    }
}

fn context(env: &JniEnv, thread: JObject, loaded_apk: Option<JObject>) -> Option<JObject> {
    let context = if let Some(apk) = loaded_apk {
        let class = env.find_class("android/app/ContextImpl")?;
        let create = env.static_method_id(
            class,
            "createAppContext",
            "(Landroid/app/ActivityThread;Landroid/app/LoadedApk;)Landroid/app/ContextImpl;",
        )?;
        env.call_static_object(class, create, &[JValue { l: thread }, JValue { l: apk }])?
    } else {
        let class = env.find_class("android/app/ActivityThread")?;
        let field = env.field_id(class, "mInitialApplication", "Landroid/app/Application;")?;
        env.object_field(thread, field)
    };
    (!context.is_null()).then_some(context)
}

fn install_local(
    env: &JniEnv,
    thread: JObject,
    context: JObject,
    app_info: JObject,
    package: &str,
    data_dir: &Path,
) -> Option<()> {
    let thread_class = env.find_class("android/app/ActivityThread")?;
    let ctx = env.find_class("android/content/Context")?;
    let get_loader = env.method_id(ctx, "getClassLoader", "()Ljava/lang/ClassLoader;")?;
    let parent = env.call_object(context, get_loader, &[])?;

    let bytes = env.new_byte_array(DEX.len() as i32)?;
    env.set_byte_array_region(bytes, 0, DEX);
    let byte_buffer = env.find_class("java/nio/ByteBuffer")?;
    let wrap = env.static_method_id(byte_buffer, "wrap", "([B)Ljava/nio/ByteBuffer;")?;
    let buffer = env.call_static_object(byte_buffer, wrap, &[JValue { l: bytes }])?;
    let dex_loader = env.find_class("dalvik/system/InMemoryDexClassLoader")?;
    let ctor = env.method_id(
        dex_loader,
        "<init>",
        "(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V",
    )?;
    let loader = env.new_object(
        dex_loader,
        ctor,
        &[JValue { l: buffer }, JValue { l: parent }],
    )?;
    let cls_loader = env.find_class("java/lang/ClassLoader")?;
    let load = env.method_id(
        cls_loader,
        "loadClass",
        "(Ljava/lang/String;)Ljava/lang/Class;",
    )?;
    let class = env.call_object(
        loader,
        load,
        &[JValue {
            l: env.new_string(CLASS),
        }],
    )?;
    let provider = env.new_object(class, env.method_id(class, "<init>", "()V")?, &[])?;

    let picked = picked_directory(data_dir)?;
    let pictures = std::env::var("PENGUDROID_QT_PICTURES").unwrap_or_default();
    let authority = if pictures.is_empty() {
        AUTHORITY.to_string()
    } else {
        format!("{AUTHORITY};media")
    };
    let set_dirs = env.method_id(
        class,
        "setDirectories",
        "(Ljava/lang/String;Ljava/lang/String;)V",
    )?;
    if !env.call_void(
        provider,
        set_dirs,
        &[
            JValue {
                l: env.new_string(picked.to_str()?),
            },
            JValue {
                l: env.new_string(&pictures),
            },
        ],
    ) {
        return None;
    }

    let (info_class, info) = super::new_instance(env, "android/content/pm/ProviderInfo")?;
    for (field, value) in [
        ("authority", authority.clone()),
        ("packageName", package.to_string()),
        ("name", CLASS.to_string()),
    ] {
        env.set_object_field(
            info,
            env.field_id(info_class, field, "Ljava/lang/String;")?,
            env.new_string(&value),
        );
    }
    env.set_object_field(
        info,
        env.field_id(
            info_class,
            "applicationInfo",
            "Landroid/content/pm/ApplicationInfo;",
        )?,
        app_info,
    );
    let class = env.find_class("android/content/ContentProvider")?;
    let attach = env.method_id(
        class,
        "attachInfo",
        "(Landroid/content/Context;Landroid/content/pm/ProviderInfo;)V",
    )?;
    if !env.call_void(provider, attach, &[JValue { l: context }, JValue { l: info }]) {
        return None;
    }
    let get_transport = env.method_id(
        class,
        "getIContentProvider",
        "()Landroid/content/IContentProvider;",
    )?;
    let transport = env.call_object(provider, get_transport, &[])?;

    let holder_class = env.find_class("android/app/ContentProviderHolder")?;
    let ctor = env.method_id(
        holder_class,
        "<init>",
        "(Landroid/content/pm/ProviderInfo;)V",
    )?;
    let holder = env.new_object(holder_class, ctor, &[JValue { l: info }])?;
    env.set_object_field(
        holder,
        env.field_id(
            holder_class,
            "provider",
            "Landroid/content/IContentProvider;",
        )?,
        transport,
    );
    env.set_boolean_field(
        holder,
        env.field_id(holder_class, "noReleaseNeeded", "Z")?,
        true,
    );

    // Match ActivityThread's synchronization for local provider registration.
    let map = env.field_id(thread_class, "mProviderMap", "Landroid/util/ArrayMap;")?;
    let locked = env.monitor(env.object_field(thread, map))?;
    let register = env.method_id(thread_class, "installProviderAuthoritiesLocked",
        "(Landroid/content/IContentProvider;Landroid/content/ContentProvider;Landroid/app/ContentProviderHolder;)Landroid/app/ActivityThread$ProviderClientRecord;")?;
    env.call_object(
        thread,
        register,
        &[
            JValue { l: transport },
            JValue { l: provider },
            JValue { l: holder },
        ],
    )?;
    drop(locked);

    // The local ContentResolver already knows the provider, but apps can
    // also verify a picked URI's authority through PackageManager.
    let packed = super::marshal_object(env, info, "android/content/pm/ProviderInfo")?;
    super::install_provider_authority(CLASS, &authority);
    super::install_provider_entry(CLASS, &packed);
    Some(())
}

pub(super) fn uri(env: &JniEnv, path: &str) -> Option<JObject> {
    if !INSTALLED.load(Ordering::Acquire) {
        return None;
    }
    let file = Path::new(path);
    let name = file.file_name()?.to_str()?;
    let batch = file.parent()?.file_name()?.to_str()?;
    let uri = env.find_class("android/net/Uri")?;
    let append = env.static_method_id(
        uri,
        "withAppendedPath",
        "(Landroid/net/Uri;Ljava/lang/String;)Landroid/net/Uri;",
    )?;
    let parse = env.static_method_id(uri, "parse", "(Ljava/lang/String;)Landroid/net/Uri;")?;
    let encode = env.static_method_id(uri, "encode", "(Ljava/lang/String;)Ljava/lang/String;")?;
    let base = env.call_static_object(
        uri,
        parse,
        &[JValue {
            l: env.new_string(&format!("content://{AUTHORITY}/{batch}")),
        }],
    )?;
    let encoded = env.call_static_object(
        uri,
        encode,
        &[JValue {
            l: env.new_string(name),
        }],
    )?;
    env.call_static_object(uri, append, &[JValue { l: base }, JValue { l: encoded }])
}
