//! Load provider metadata with Android's own APK parser and signature verifier.
use super::*;
use crate::jni::JNativeMethod;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

const PROVIDER_VERSION: &str = "145.0.7632.218";
const FEATURE: &str = "android.software.webview";

fn publish_file(path: &std::path::Path, bytes: &[u8]) -> Option<()> {
    // A different hosted app process may still have the previous ELF mapped.
    // Replace the directory entry instead of truncating its live mapping.
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&temp, bytes).ok()?;
    std::fs::rename(temp, path).ok()?;
    Some(())
}

static PAGE_PROBE: std::sync::Mutex<Option<(usize, std::time::Instant)>> =
    std::sync::Mutex::new(None);

pub(super) fn software_enabled() -> bool {
    std::env::var_os("PENGUDROID_WEBVIEW_SOFTWARE").is_some_and(|value| value != "0")
}

pub(super) fn software_views(env: &JniEnv, activity: JObject) -> Option<()> {
    if !software_enabled() {
        return Some(());
    }
    let _frame = env.local_frame(16)?;
    let activity_class = env.find_class("android/app/Activity")?;
    let window = env.method_id(activity_class, "getWindow", "()Landroid/view/Window;")?;
    let window = env.call_object(activity, window, &[])?;
    let window_class = env.find_class("android/view/Window")?;
    let decor = env.method_id(window_class, "getDecorView", "()Landroid/view/View;")?;
    let root = env.call_object(window, decor, &[])?;
    SoftwareLayers::new(env)?.visit(env, root, 0)
}

// WebViews may be added after onCreate (including MAX's Channels sheet) or
// into a different window. Inspect attached roots on the UI thread, not just
// the initial activity decor, and keep the rest of the app on HWUI.
pub(super) fn software_window_tick(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(24)?;
    let wmg = env.find_class("android/view/WindowManagerGlobal")?;
    let get_instance =
        env.static_method_id(wmg, "getInstance", "()Landroid/view/WindowManagerGlobal;")?;
    let global = env.call_static_object(wmg, get_instance, &[])?;
    let views = env.object_field(
        global,
        env.field_id(wmg, "mViews", "Ljava/util/ArrayList;")?,
    );
    let list = env.find_class("java/util/ArrayList")?;
    let size = env.method_id(list, "size", "()I")?;
    let get = env.method_id(list, "get", "(I)Ljava/lang/Object;")?;
    let layers = SoftwareLayers::new(env)?;
    for i in 0..env.call_int(views, size, &[])? {
        let _root_frame = env.local_frame(8)?;
        let root = env.call_object(views, get, &[JValue { i }])?;
        layers.visit(env, root, 0)?;
    }
    Some(())
}

const LAYER_TYPE_SOFTWARE: i32 = 1;

struct SoftwareLayers {
    web: JClass,
    group: JClass,
    instance: JMethodId,
    layer: JMethodId,
    set_layer: JMethodId,
    children: JMethodId,
    child_at: JMethodId,
}

impl SoftwareLayers {
    fn new(env: &JniEnv) -> Option<Self> {
        let class = env.find_class("java/lang/Class")?;
        let web = env.find_class("android/webkit/WebView")?;
        let group = env.find_class("android/view/ViewGroup")?;
        Some(Self {
            web,
            group,
            instance: env.method_id(class, "isInstance", "(Ljava/lang/Object;)Z")?,
            layer: env.method_id(web, "getLayerType", "()I")?,
            set_layer: env.method_id(web, "setLayerType", "(ILandroid/graphics/Paint;)V")?,
            children: env.method_id(group, "getChildCount", "()I")?,
            child_at: env.method_id(group, "getChildAt", "(I)Landroid/view/View;")?,
        })
    }

    fn apply(&self, env: &JniEnv, view: JObject) -> Option<()> {
        if env.call_int(view, self.layer, &[])? == LAYER_TYPE_SOFTWARE {
            return Some(());
        }
        env.call_void(
            view,
            self.set_layer,
            &[
                JValue {
                    i: LAYER_TYPE_SOFTWARE,
                },
                JValue {
                    l: std::ptr::null_mut(),
                },
            ],
        )
        .then_some(())?;
        println!("webview: software Canvas layer selected");
        Some(())
    }

    fn visit(&self, env: &JniEnv, view: JObject, depth: usize) -> Option<()> {
        if view.is_null() || depth > 64 {
            return Some(());
        }
        if env.call_boolean(self.web, self.instance, &[JValue { l: view }])? {
            return self.apply(env, view);
        }
        if env.call_boolean(self.group, self.instance, &[JValue { l: view }])? {
            for i in 0..env.call_int(view, self.children, &[])? {
                let _frame = env.local_frame(8)?;
                let child = env.call_object(view, self.child_at, &[JValue { i }])?;
                self.visit(env, child, depth + 1)?;
            }
        }
        Some(())
    }
}

fn start_probe(env: &JniEnv, thread: JObject) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let class = env.find_class("android/app/ActivityThread")?;
    let activities = env.object_field(
        thread,
        env.field_id(class, "mActivities", "Landroid/util/ArrayMap;")?,
    );
    let map = env.find_class("android/util/ArrayMap")?;
    let value = env.method_id(map, "valueAt", "(I)Ljava/lang/Object;")?;
    let record = env.call_object(activities, value, &[JValue { i: 0 }])?;
    let rc = env.find_class("android/app/ActivityThread$ActivityClientRecord")?;
    let activity = env.object_field(
        record,
        env.field_id(rc, "activity", "Landroid/app/Activity;")?,
    );
    if activity.is_null() {
        return None;
    }
    let view = make_probe(env, activity)?;
    let ac = env.find_class("android/app/Activity")?;
    let content = env.method_id(ac, "setContentView", "(Landroid/view/View;)V")?;
    if !env.call_void(activity, content, &[JValue { l: view }]) {
        return None;
    }
    let view = env.new_global_ref(view)?;
    *PAGE_PROBE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((view as usize, std::time::Instant::now()));
    println!("webview: page probe attached to the activity window");
    Some(())
}

pub(super) fn probe_tick(env: &JniEnv, thread: JObject) {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static ATTEMPT: std::sync::Once = std::sync::Once::new();
    if START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs()
        >= 3
    {
        ATTEMPT.call_once(|| {
            if start_probe(env, thread).is_none() {
                eprintln!("webview: failed to start page probe");
            }
        });
    }
    let mut probe = PAGE_PROBE.lock().unwrap_or_else(|e| e.into_inner());
    let Some((view, started)) = *probe else {
        return;
    };
    if started.elapsed().as_secs() < 3 {
        return;
    }
    // Whether the WebView draws through hwui's GPU functor or in software:
    // GPU-backed canvases (WebGL, accelerated 2D) only appear in the former.
    static REPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !REPORTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        let _ = (|| -> Option<()> {
            let _frame = env.local_frame(16)?;
            let class = env.find_class("android/view/View")?;
            let accelerated = env.call_boolean(
                view as JObject,
                env.method_id(class, "isHardwareAccelerated", "()Z")?,
                &[],
            )?;
            let layer = env.call_int(
                view as JObject,
                env.method_id(class, "getLayerType", "()I")?,
                &[],
            )?;
            let attached = env.call_boolean(
                view as JObject,
                env.method_id(class, "isAttachedToWindow", "()Z")?,
                &[],
            )?;
            println!(
                "webview: probe view hardwareAccelerated={accelerated} layerType={layer} attached={attached}"
            );
            // What Unity's internetReachability and most SDKs ask before
            // touching the network.
            let context = env.call_object(
                view as JObject,
                env.method_id(class, "getContext", "()Landroid/content/Context;")?,
                &[],
            )?;
            let context_class = env.find_class("android/content/Context")?;
            let get_service = env.method_id(
                context_class,
                "getSystemService",
                "(Ljava/lang/String;)Ljava/lang/Object;",
            )?;
            let cm = env.call_object(
                context,
                get_service,
                &[JValue {
                    l: env.new_string("connectivity"),
                }],
            )?;
            let cm_class = env.find_class("android/net/ConnectivityManager")?;
            let info = env.call_object(
                cm,
                env.method_id(
                    cm_class,
                    "getActiveNetworkInfo",
                    "()Landroid/net/NetworkInfo;",
                )?,
                &[],
            )?;
            let connected = if info.is_null() {
                None
            } else {
                let info_class = env.find_class("android/net/NetworkInfo")?;
                env.call_boolean(info, env.method_id(info_class, "isConnected", "()Z")?, &[])
            };
            let network = env.call_object(
                cm,
                env.method_id(cm_class, "getActiveNetwork", "()Landroid/net/Network;")?,
                &[],
            )?;
            let internet = if network.is_null() {
                None
            } else {
                let caps = env.call_object(
                    cm,
                    env.method_id(
                        cm_class,
                        "getNetworkCapabilities",
                        "(Landroid/net/Network;)Landroid/net/NetworkCapabilities;",
                    )?,
                    &[JValue { l: network }],
                )?;
                if caps.is_null() {
                    None
                } else {
                    let caps_class = env.find_class("android/net/NetworkCapabilities")?;
                    env.call_boolean(
                        caps,
                        env.method_id(caps_class, "hasCapability", "(I)Z")?,
                        &[JValue { i: 16 }],
                    )
                }
            };
            // Chromium registers a NetworkCallback per WebView and unregisters
            // it when the last one goes away; that must not throw.
            let callback_class =
                env.find_class("android/net/ConnectivityManager$NetworkCallback")?;
            let callback = env.new_object(
                callback_class,
                env.method_id(callback_class, "<init>", "()V")?,
                &[],
            )?;
            env.call_void(
                cm,
                env.method_id(
                    cm_class,
                    "registerDefaultNetworkCallback",
                    "(Landroid/net/ConnectivityManager$NetworkCallback;)V",
                )?,
                &[JValue { l: callback }],
            );
            let unregistered = env.call_void(
                cm,
                env.method_id(
                    cm_class,
                    "unregisterNetworkCallback",
                    "(Landroid/net/ConnectivityManager$NetworkCallback;)V",
                )?,
                &[JValue { l: callback }],
            );
            println!(
                "webview: probe connectivity activeNetworkInfo.connected={connected:?} validated={internet:?} callback unregisters={unregistered}"
            );
            Some(())
        })();
    }
    let title = (|| -> Option<String> {
        let _frame = env.local_frame(16)?;
        let class = env.find_class("android/webkit/WebView")?;
        let get = env.method_id(class, "getTitle", "()Ljava/lang/String;")?;
        let title = env.call_object(view as JObject, get, &[])?;
        env.get_string(title)
    })();
    // A custom probe page may append its own measurements after the marker.
    if let Some(title) = title
        .as_deref()
        .filter(|t| t.starts_with("PenguDroid JS OK"))
    {
        if title.len() > "PenguDroid JS OK".len() {
            println!("webview: probe page reports: {title}");
        }
        println!("webview: HTML and JavaScript page probe passed");
    } else if started.elapsed().as_secs() < 15 {
        return;
    } else {
        eprintln!("webview: page probe failed, title={title:?}");
    }
    env.delete_global_ref(view as JObject);
    *probe = None;
}

fn archive_package_manager(env: &JniEnv, context: JObject) -> Option<JObject> {
    if context.is_null() { return None; }
    let class = env.find_class("android/content/Context")?;
    let get = env.method_id(class, "getPackageManager", "()Landroid/content/pm/PackageManager;")?;
    let pm = env.call_object(context, get, &[])?;
    (!pm.is_null()).then_some(pm)
}

fn verify_archive(env: &JniEnv, pm: JObject, apk: &Path) -> Option<JObject> {
    let _span = crate::launcher::launch_span("webview.verify_provider_archive");
    let pm_class = env.find_class("android/content/pm/PackageManager")?;
    let parse = env.method_id(
        pm_class,
        "getPackageArchiveInfo",
        "(Ljava/lang/String;I)Landroid/content/pm/PackageInfo;",
    )?;
    // GET_SIGNATURES | GET_META_DATA: the framework collects and verifies the
    // APK certificates; never substitute the hosted app's placeholder signer.
    let info = env.call_object(
        pm,
        parse,
        &[
            JValue {
                l: env.new_string(&apk.display().to_string()),
            },
            JValue { i: 0xc0 },
        ],
    )?;
    (!info.is_null()).then_some(info)
}

/// Opt-in: use the same Android archive parser via the system context while
/// handleBindApplication runs. Publish services and LoadedApk only on the main
/// thread, in their original order, before creating the first Activity.
pub(super) struct ArchiveJob<'a> {
    env: &'a JniEnv,
    pm: JObject,
    joined: JObject,
    task: Option<std::thread::JoinHandle<Option<usize>>>,
}

impl<'a> ArchiveJob<'a> {
    pub(super) fn start(env: &'a JniEnv, thread: JObject) -> Option<Self> {
        if std::env::var_os("PENGUDROID_WEBVIEW_PARALLEL").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return None;
        }
        let _frame = env.local_frame(16)?;
        let apk = std::path::PathBuf::from(std::env::var_os("ANDROID_ROOT")?)
            .join("product/app/webview/webview.apk");
        if !apk.is_file() { return None; }
        let class = env.find_class("android/app/ActivityThread")?;
        let get = env.method_id(class, "getSystemContext", "()Landroid/app/ContextImpl;")?;
        let context = env.call_object(thread, get, &[])?;
        let vm = env.get_java_vm()? as usize;
        let pm = env.new_global_ref(archive_package_manager(env, context)?)?;
        let pm_addr = pm as usize;
        let task = std::thread::Builder::new().name("pengudroid-webview-verify".into()).spawn(move || {
            let vm = vm as *mut c_void;
            let env = attach_current_thread(vm)?;
            let result = verify_archive(&env, pm_addr as JObject, &apk)
                .and_then(|info| env.new_global_ref(info)).map(|info| info as usize);
            // SAFETY: this worker attached itself above. It returns only a
            // global reference, released on the ART main thread after join.
            unsafe {
                let table = *(vm as *const *const *const c_void);
                let detach: unsafe extern "C" fn(*mut c_void) -> i32 = std::mem::transmute(*table.add(5));
                detach(vm);
            }
            result
        });
        match task {
            Ok(task) => Some(Self { env, pm, joined: std::ptr::null_mut(), task: Some(task) }),
            Err(_) => { env.delete_global_ref(pm); None }
        }
    }

    fn result(&mut self) -> Option<JObject> {
        if let Some(task) = self.task.take() {
            self.joined = task.join().ok().flatten().map_or(std::ptr::null_mut(), |r| r as JObject);
        }
        (!self.joined.is_null()).then_some(self.joined)
    }
}

impl Drop for ArchiveJob<'_> {
    fn drop(&mut self) {
        if let Some(info) = self.result() {
            self.env.delete_global_ref(info);
        }
        self.env.delete_global_ref(self.pm);
    }
}

struct ProviderPaths {
    root: PathBuf,
    apk: PathBuf,
    libdir: PathBuf,
    packaged: bool,
    data: PathBuf,
    uid: i32,
}

impl ProviderPaths {
    fn new(spec: &AppSpec<'_>) -> Option<Self> {
        let root = PathBuf::from(std::env::var_os("ANDROID_ROOT")?);
        let apk = root.join("product/app/webview/webview.apk");
        if !apk.is_file() {
            return None;
        }
        // Sailjail mounts the home prefix noexec. Prefer installed libraries;
        // desktop launchers can prepare an extracted copy on first use.
        let installed = crate::launcher::aurora_package_data_dir()
            .and_then(|data| {
                crate::launcher::aurora_webview_provider_dir(&data.join("lib").join(spec.package))
            })
            .or_else(|| {
                spec.native_lib_dir
                    .starts_with("/opt/app/")
                    .then(|| spec.native_lib_dir.to_path_buf())
            });
        let data = spec.data_dir.join("webview-provider");
        let packaged = installed.is_some();
        let libdir = installed.unwrap_or_else(|| data.join("lib"));
        Some(Self {
            root,
            apk,
            libdir,
            packaged,
            data,
            uid: spec.uid,
        })
    }
}

fn single_process() -> bool {
    std::env::var_os("PENGUDROID_WEBVIEW_SINGLE_PROCESS").is_some()
}

fn transaction_code(env: &JniEnv, stub: &str, name: &str) -> Option<i32> {
    let class = env.find_class(stub)?;
    let code = env.static_int_field(class, env.static_field_id(class, name, "I")?);
    (code > 0).then_some(code)
}

const PACKAGE_STUB: &str = "android/content/pm/IPackageManager$Stub";
const UPDATE_STUB: &str = "android/webkit/IWebViewUpdateService$Stub";

fn update_codes(env: &JniEnv) -> Option<[i32; 3]> {
    Some([
        transaction_code(env, UPDATE_STUB, "TRANSACTION_waitForAndGetProvider")?,
        transaction_code(env, UPDATE_STUB, "TRANSACTION_getCurrentWebViewPackageName")?,
        transaction_code(env, UPDATE_STUB, "TRANSACTION_getCurrentWebViewPackage")?,
    ])
}

pub(super) fn prepare(
    env: &JniEnv,
    spec: &AppSpec<'_>,
    job: Option<&mut ArchiveJob<'_>>,
) -> Option<()> {
    let _frame = env.local_frame(64)?;
    let paths = ProviderPaths::new(spec)?;
    let info = {
        let _span = crate::launcher::launch_span("webview.await_verified_archive");
        if let Some(info) = job.and_then(ArchiveJob::result) {
            info
        } else {
            let globals = env.find_class("android/app/AppGlobals")?;
            let get = env.static_method_id(
                globals,
                "getInitialApplication",
                "()Landroid/app/Application;",
            )?;
            let app = env.call_static_object(globals, get, &[])?;
            verify_archive(env, archive_package_manager(env, app)?, &paths.apk).or_else(|| {
                eprintln!("webview: framework rejected provider APK");
                None
            })?
        }
    };
    let loaded = publish_provider(env, &paths, info, false)?;
    set_feature(env, true)?;
    if single_process() {
        let factory = env.find_class("android/webkit/WebViewFactory")?;
        let get_provider = env.static_method_id(
            factory,
            "getProvider",
            "()Landroid/webkit/WebViewFactoryProvider;",
        )?;
        if env
            .call_static_object(factory, get_provider, &[])?
            .is_null()
        {
            return None;
        }
        configure_renderer(env, loaded)?;
    }
    if std::env::var_os("PENGUDROID_WEBVIEW_PREWARM").is_some() {
        prewarm(env)?;
    }
    Some(())
}

// Publish only verified package data and the loader; don't enter WebViewFactory
// here. The lazy path runs this while the caller is already inside the factory.
fn publish_provider(
    env: &JniEnv,
    paths: &ProviderPaths,
    info: JObject,
    retain: bool,
) -> Option<JObject> {
    let _span = crate::launcher::launch_span("webview.publish_provider");
    let class = env.find_class("android/content/pm/PackageInfo")?;
    let name = env.get_string(env.object_field(
        info,
        env.field_id(class, "packageName", "Ljava/lang/String;")?,
    ))?;
    let version = env.get_string(env.object_field(
        info,
        env.field_id(class, "versionName", "Ljava/lang/String;")?,
    ))?;
    let signatures = env.object_field(
        info,
        env.field_id(class, "signatures", "[Landroid/content/pm/Signature;")?,
    );
    if name != "com.android.webview" || signatures.is_null() || env.array_length(signatures) == 0 {
        eprintln!("webview: unexpected package or missing verified signatures");
        return None;
    }
    if single_process() && version != PROVIDER_VERSION {
        eprintln!("webview: unsupported single-process provider version {version}");
        return None;
    }
    println!(
        "webview: framework verified {name} {version}, {} signer(s)",
        env.array_length(signatures)
    );
    let application = env.object_field(
        info,
        env.field_id(
            class,
            "applicationInfo",
            "Landroid/content/pm/ApplicationInfo;",
        )?,
    );
    let ai = env.find_class("android/content/pm/ApplicationInfo")?;
    if application.is_null() {
        return None;
    }
    let ProviderPaths {
        root,
        apk,
        libdir,
        packaged,
        data,
        uid,
    } = paths;
    let native = libdir.join("libwebviewchromium.so");
    let metadata = std::fs::metadata(apk).ok()?;
    let identity = format!(
        "{version}:{}:{:?}",
        metadata.len(),
        metadata.modified().ok()?
    );
    let marker = libdir.join("provider.identity");
    if !packaged
        && (!native.is_file()
            || std::fs::read_to_string(&marker).ok().as_deref() != Some(identity.as_str()))
    {
        let rawdir = data.join("raw");
        let prefix = format!("lib/{}/", crate::nativelib::host_abi());
        crate::apk::extract_prefix(&apk.display().to_string(), &prefix, &rawdir).ok()?;
        std::fs::create_dir_all(libdir).ok()?;
        for entry in std::fs::read_dir(&rawdir).ok()? {
            let entry = entry.ok()?;
            let bytes = std::fs::read(entry.path()).ok()?;
            let bytes = pengudroid_elf::strip_android_versions(&bytes).ok()?;
            publish_file(&libdir.join(entry.file_name()), &bytes)?;
        }
        publish_file(&marker, identity.as_bytes())?;
    }
    if !native.is_file() {
        return None;
    }
    if !packaged {
        let support = std::fs::read(root.join("lib64/libwebviewchromium_plat_support.so")).ok()?;
        let support = pengudroid_elf::strip_android_versions(&support).ok()?;
        publish_file(&libdir.join("libwebviewchromium_plat_support.so"), &support)?;
    }
    for (field, value) in [
        ("sourceDir", apk.display().to_string()),
        ("publicSourceDir", apk.display().to_string()),
        ("nativeLibraryDir", libdir.display().to_string()),
        ("dataDir", data.display().to_string()),
        ("deviceProtectedDataDir", data.display().to_string()),
        ("credentialProtectedDataDir", data.display().to_string()),
        ("primaryCpuAbi", crate::nativelib::host_abi().to_string()),
    ] {
        env.set_object_field(
            application,
            env.field_id(ai, field, "Ljava/lang/String;")?,
            env.new_string(&value),
        );
    }
    let flags = env.field_id(ai, "flags", "I")?;
    env.set_int_field(
        application,
        flags,
        env.int_field(application, flags) | 0x800000 | 4,
    );
    env.set_int_field(application, env.field_id(ai, "uid", "I")?, *uid);
    env.set_boolean_field(application, env.field_id(ai, "enabled", "Z")?, true);
    let manifest = {
        let _span = crate::launcher::launch_span("webview.read_service_metadata");
        crate::apk::read_apk(&apk.display().to_string()).ok()?
    };
    publish_service_info_replies(env, application, &name, &manifest.services)?;
    let response_class = env.find_class("android/webkit/WebViewProviderResponse")?;
    let ctor = env.method_id(
        response_class,
        "<init>",
        "(Landroid/content/pm/PackageInfo;I)V",
    )?;
    // No shared RELRO is prepared: use the platform's documented fallback.
    let response = env.new_object(response_class, ctor, &[JValue { l: info }, JValue { i: 3 }])?;
    let [wait, name_code, package] = update_codes(env)?;
    let codes = [
        transaction_code(env, PACKAGE_STUB, "TRANSACTION_hasSystemFeature")?,
        wait,
        name_code,
        package,
    ]
    .map(|code| code as u32);
    let package_bytes = marshal_object(env, info, "android/content/pm/PackageInfo")?;
    let app_bytes = marshal_object(env, application, "android/content/pm/ApplicationInfo")?;
    let response_bytes = marshal_object(env, response, "android/webkit/WebViewProviderResponse")?;
    let publish: unsafe extern "C" fn(
        *const u32,
        *const u8,
        usize,
        *const u8,
        usize,
        *const u8,
        usize,
    ) = unsafe { std::mem::transmute(shim_symbol("__pengudroid_binder_set_webview")?) };
    // Supply the real loader for this package, as for the hosted application's
    // own LoadedApk; keep the framework's provider verification in the path.
    let thread_class = env.find_class("android/app/ActivityThread")?;
    let current = env.static_method_id(
        thread_class,
        "currentActivityThread",
        "()Landroid/app/ActivityThread;",
    )?;
    let thread = env.call_static_object(thread_class, current, &[])?;
    let compat_class = env.find_class("android/content/res/CompatibilityInfo")?;
    let compat = env.static_object_field(
        compat_class,
        env.static_field_id(
            compat_class,
            "DEFAULT_COMPATIBILITY_INFO",
            "Landroid/content/res/CompatibilityInfo;",
        )?,
    );
    let get = env.method_id(thread_class, "getPackageInfoNoCheck", "(Landroid/content/pm/ApplicationInfo;Landroid/content/res/CompatibilityInfo;)Landroid/app/LoadedApk;")?;
    let loaded = env.call_object(
        thread,
        get,
        &[JValue { l: application }, JValue { l: compat }],
    )?;
    // Use only the verified provider's APK and the boot class path. The
    // hosted application's Chromium classes are not WebView dependencies.
    if !install_class_loader_on(
        env,
        loaded,
        apk,
        libdir,
        &name,
        None,
        None,
        ApkLoaderParent::Boot,
    ) {
        return None;
    }
    let loader_class = env.find_class("android/webkit/WebViewLibraryLoader")?;
    let reserve = env.static_method_id(loader_class, "reserveAddressSpaceInZygote", "()V")?;
    if !env.call_static_void(loader_class, reserve, &[]) {
        return None;
    }
    // ActivityThread caches LoadedApk weakly. Keep it alive until the
    // framework creates the provider context, possibly much later.
    let loaded = if retain {
        env.new_global_ref(loaded)?
    } else {
        loaded
    };
    unsafe {
        publish(
            codes.as_ptr(),
            package_bytes.as_ptr(),
            package_bytes.len(),
            app_bytes.as_ptr(),
            app_bytes.len(),
            response_bytes.as_ptr(),
            response_bytes.len(),
        )
    };
    println!("webview: verified provider package, loader and update service installed");
    Some(loaded)
}

/// An explicitly selected, in-process framework provider, not a replacement
/// APK. Never use this path as a fallback for failed Chromium verification.
pub(super) fn install_aurora(env: &JniEnv, socket: std::os::fd::OwnedFd) -> Option<()> {
    use std::os::fd::AsRawFd;
    let _frame = env.local_frame(32)?;
    let factory = env.find_class("android/webkit/WebViewFactory")?;
    let instance = env.static_field_id(factory, "sProviderInstance", "Landroid/webkit/WebViewFactoryProvider;")?;
    if !env.static_object_field(factory, instance).is_null() {
        return None;
    }
    let class = env.load_embedded_class(
        include_bytes!("../../../runtime/aurora-webview/classes.dex"),
        "org.pengudroid.runtime.AuroraWebView",
    )?;
    let create = env.static_method_id(class, "create", "(I)Ljava/lang/Object;")?;
    let provider = env.call_static_object(class, create, &[JValue { i: socket.as_raw_fd() }])?;
    if provider.is_null() || !env.set_static_object_field(factory, instance, provider) {
        return None;
    }
    set_feature(env, true)?;
    println!("webview: Aurora system provider installed");
    Some(())
}

// Compare only explicit diagnostic launches. A fresh random value shared
// between the two runs makes the opaque route tags comparable only in that pair.
pub(super) fn take_navigation_probe() -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let marker = crate::runtime::cache_root()?.join("webview-compare-once");
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&marker)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    std::fs::remove_file(marker).ok()?;
    let mut nonce = String::new();
    file.take(65).read_to_string(&mut nonce).ok()?;
    (nonce.len() == 64 && nonce.bytes().all(|b| b.is_ascii_hexdigit())).then_some(nonce)
}

pub(super) fn observe_navigation(env: &JniEnv, nonce: &str) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let factory = env.find_class("android/webkit/WebViewFactory")?;
    let instance = env.static_field_id(factory, "sProviderInstance", "Landroid/webkit/WebViewFactoryProvider;")?;
    let provider = env.static_object_field(factory, instance);
    if provider.is_null() {
        return None;
    }
    let class = env.load_embedded_class(
        include_bytes!("../../../runtime/aurora-webview/classes.dex"),
        "org.pengudroid.runtime.NavigationProbe",
    )?;
    let wrap = env.static_method_id(class, "wrap", "(Ljava/lang/Object;Ljava/lang/String;)Ljava/lang/Object;")?;
    let wrapped = env.call_static_object(class, wrap, &[JValue { l: provider }, JValue { l: env.new_string(nonce) }])?;
    if wrapped.is_null() || !env.set_static_object_field(factory, instance, wrapped) {
        return None;
    }
    println!("web-compare: armed");
    Some(())
}

fn set_feature(env: &JniEnv, available: bool) -> Option<()> {
    // API 37 answers SDK feature queries from the shared cache before IPC.
    let _frame = env.local_frame(16)?;
    let pm_class = env.find_class("android/content/pm/PackageManager")?;
    let features = env.find_class("android/content/pm/SystemFeaturesCache")?;
    let get = env.static_method_id(
        features,
        "getInstance",
        "()Landroid/content/pm/SystemFeaturesCache;",
    )?;
    let cache = env.call_static_object(features, get, &[])?;
    let versions = env.method_id(features, "getSdkFeatureVersions", "()[I")?;
    let versions = env.call_object(cache, versions, &[])?;
    let index =
        env.static_method_id(pm_class, "maybeGetSdkFeatureIndex", "(Ljava/lang/String;)I")?;
    let index = env.call_static_int(
        pm_class,
        index,
        &[JValue {
            l: env.new_string(FEATURE),
        }],
    )?;
    if index < 0 {
        return None;
    }
    let array = env.find_class("java/lang/reflect/Array")?;
    let set = env.static_method_id(array, "setInt", "(Ljava/lang/Object;II)V")?;
    if !env.call_static_void(
        array,
        set,
        &[
            JValue { l: versions },
            JValue { i: index },
            JValue {
                i: if available { 0 } else { i32::MIN },
            },
        ],
    ) {
        return None;
    }
    // ApplicationSharedMemory's feature snapshot is write-once. Java package
    // queries use this cache; leave the native bootstrap snapshot untouched.
    let factory = env.find_class("android/webkit/WebViewFactory")?;
    let supported = env.static_field_id(factory, "sWebViewSupported", "Ljava/lang/Boolean;")?;
    env.set_static_object_field(factory, supported, std::ptr::null_mut());
    Some(())
}

fn configure_renderer(env: &JniEnv, loaded: JObject) -> Option<()> {
    // This pinned provider's CommandLine class is R8-renamed WV.iu. Use
    // its switch API before Chromium starts the browser process.
    let _frame = env.local_frame(32)?;
    let loaded_class = env.find_class("android/app/LoadedApk")?;
    let loader = env.object_field(
        loaded,
        env.field_id(loaded_class, "mClassLoader", "Ljava/lang/ClassLoader;")?,
    );
    let cl = env.find_class("java/lang/ClassLoader")?;
    let load = env.method_id(cl, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;")?;
    let command = env.call_object(
        loader,
        load,
        &[JValue {
            l: env.new_string("WV.iu"),
        }],
    )?;
    let instance = env.static_object_field(command, env.static_field_id(command, "d", "LWV/iu;")?);
    // WebView selects its renderer mode with its own switch, independently
    // of content's generic single-process flag (AwBrowserProcess.java).
    let remove = env.method_id(command, "e", "(Ljava/lang/String;)V")?;
    if !env.call_void(
        instance,
        remove,
        &[JValue {
            l: env.new_string("webview-sandboxed-renderer"),
        }],
    ) {
        return None;
    }
    let append = env.method_id(command, "a", "(Ljava/lang/String;Ljava/lang/String;)V")?;
    if !env.call_void(
        instance,
        append,
        &[
            JValue {
                l: env.new_string("single-process"),
            },
            JValue {
                l: std::ptr::null_mut(),
            },
        ],
    ) {
        return None;
    }
    println!("webview: Chromium single-process renderer switch installed");
    // `PENGUDROID_WEBVIEW_SWITCHES=name[=value];...`: extra Chromium switches.
    if let Ok(list) = std::env::var("PENGUDROID_WEBVIEW_SWITCHES") {
        for item in list.split(';').map(str::trim).filter(|i| !i.is_empty()) {
            let (name, value) = match item.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (item, None),
            };
            let value = value
                .map(|v| env.new_string(v))
                .unwrap_or(std::ptr::null_mut());
            if env.call_void(
                instance,
                append,
                &[
                    JValue {
                        l: env.new_string(name),
                    },
                    JValue { l: value },
                ],
            ) {
                println!("webview: Chromium switch --{item}");
            }
        }
    }
    Some(())
}

// A single ActivityThread and VM live for the lifetime of this guest. JNI
// globals in this state belong to that VM, never to the requesting thread.
struct LazyProvider {
    paths: ProviderPaths,
    package_manager: usize,
    loaded: OnceLock<Option<usize>>,
    armed: AtomicBool,
}

static LAZY_PROVIDER: OnceLock<LazyProvider> = OnceLock::new();

thread_local! {
    static PREPARING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn arm_lazy(env: &JniEnv, thread: JObject, spec: &AppSpec<'_>) -> bool {
    if std::env::var_os("PENGUDROID_WEBVIEW_LAZY").as_deref() != Some(std::ffi::OsStr::new("1"))
        || std::env::var_os("PENGUDROID_WEBVIEW_PREWARM").is_some()
    {
        return false;
    }
    let armed = install_lazy_listener(env, thread, spec).is_some();
    if !armed {
        eprintln!("webview: lazy bootstrap unavailable, using eager preparation");
    }
    armed
}

fn install_lazy_listener(env: &JniEnv, thread: JObject, spec: &AppSpec<'_>) -> Option<()> {
    const DEX: &[u8] = include_bytes!("../../../runtime/webview/classes.dex");
    const LISTENER: &str = "Landroid/os/Binder$ProxyTransactListener;";
    let _frame = env.local_frame(32)?;
    let paths = ProviderPaths::new(spec)?;
    if paths.packaged && !paths.libdir.join("libwebviewchromium.so").is_file() {
        return None;
    }
    let activity = env.find_class("android/app/ActivityThread")?;
    let system = env.method_id(activity, "getSystemContext", "()Landroid/app/ContextImpl;")?;
    let system = env.call_object(thread, system, &[])?;
    let pm = archive_package_manager(env, system)?;
    let services = env.find_class("android/os/ServiceManager")?;
    let get = env.static_method_id(
        services,
        "getService",
        "(Ljava/lang/String;)Landroid/os/IBinder;",
    )?;
    let service = |name| {
        let binder = env.call_static_object(
            services,
            get,
            &[JValue {
                l: env.new_string(name),
            }],
        )?;
        (!binder.is_null()).then_some(binder)
    };
    let update = service("webviewupdate")?;
    let packages = service("package")?;
    let proxy = env.find_class("android/os/BinderProxy")?;
    let previous = env.static_field_id(proxy, "sTransactListener", LISTENER)?;
    let previous = env.static_object_field(proxy, previous);
    let binder = env.find_class("android/os/Binder")?;
    let set = env.static_method_id(
        binder,
        "setProxyTransactListener",
        "(Landroid/os/Binder$ProxyTransactListener;)V",
    )?;
    let [wait, name, package] = update_codes(env)?;
    let component = if single_process() {
        transaction_code(env, PACKAGE_STUB, "TRANSACTION_getComponentEnabledSetting")?
    } else {
        0
    };
    let class = env.load_embedded_class(DEX, "org.pengudroid.runtime.LazyWebView")?;
    if !env.register_natives(
        class,
        &[
            JNativeMethod::new(
                c"prepareProvider",
                c"()Z",
                prepare_provider_jni as *mut c_void,
            ),
            JNativeMethod::new(
                c"configureRenderer",
                c"()Z",
                configure_renderer_jni as *mut c_void,
            ),
        ],
    ) {
        return None;
    }
    let ctor = env.method_id(
        class,
        "<init>",
        "(Landroid/os/Binder$ProxyTransactListener;Landroid/os/IBinder;Landroid/os/IBinder;IIII)V",
    )?;
    let listener = env.new_object(
        class,
        ctor,
        &[
            JValue { l: previous },
            JValue { l: update },
            JValue { l: packages },
            JValue { i: wait },
            JValue { i: name },
            JValue { i: package },
            JValue { i: component },
        ],
    )?;
    let pm = env.new_global_ref(pm)?;
    if LAZY_PROVIDER
        .set(LazyProvider {
            paths,
            package_manager: pm as usize,
            loaded: OnceLock::new(),
            armed: AtomicBool::new(false),
        })
        .is_err()
    {
        env.delete_global_ref(pm);
        return None;
    }
    // The feature means a provider is present in the hosted runtime, not that
    // it has been authenticated yet. No package data or executable loader is
    // exposed before verifier success. Withdraw the feature on failure.
    if set_feature(env, true).is_none()
        || !env.call_static_void(binder, set, &[JValue { l: listener }])
    {
        let _ = set_feature(env, false);
        env.delete_global_ref(pm);
        return None;
    }
    LAZY_PROVIDER.get()?.armed.store(true, Ordering::Release);
    println!("webview: provider preparation deferred until first request");
    Some(())
}

// A coordinate hit-test in the MAX input fallback must not start WebView.
// A pending request can take the real route; only a known failure needs the stub.
pub(super) fn lazy_may_be_available() -> bool {
    LAZY_PROVIDER.get().is_some_and(|state| {
        state.armed.load(Ordering::Acquire) && state.loaded.get() != Some(&None)
    })
}

fn prepare_lazy_if_armed(env: &JniEnv) -> bool {
    let Some(state) = LAZY_PROVIDER
        .get()
        .filter(|s| s.armed.load(Ordering::Acquire))
    else {
        return false;
    };
    // A recursive provider lookup cannot wait on its own initializer.
    if PREPARING.with(std::cell::Cell::get) {
        return false;
    }
    state
        .loaded
        .get_or_init(|| {
            let _span = crate::launcher::launch_span("webview.prepare_on_request");
            PREPARING.with(|preparing| preparing.set(true));
            let loaded = (|| {
                let _frame = env.local_frame(64)?;
                let info = verify_archive(env, state.package_manager as JObject, &state.paths.apk)?;
                publish_provider(env, &state.paths, info, true).map(|object| object as usize)
            })();
            PREPARING.with(|preparing| preparing.set(false));
            if loaded.is_none() {
                eprintln!("webview: deferred provider preparation failed");
                let _ = set_feature(env, false);
            }
            loaded
        })
        .is_some()
}

extern "C" fn prepare_provider_jni(env: *mut c_void, _: JClass) -> u8 {
    u8::from(prepare_lazy_if_armed(&JniEnv(env)))
}

extern "C" fn configure_renderer_jni(env: *mut c_void, _: JClass) -> u8 {
    let loaded = LAZY_PROVIDER
        .get()
        .and_then(|state| state.loaded.get().copied().flatten());
    u8::from(
        loaded.is_some_and(|loaded| configure_renderer(&JniEnv(env), loaded as JObject).is_some()),
    )
}

fn prewarm(env: &JniEnv) -> Option<()> {
    let cookies = env.find_class("android/webkit/CookieManager")?;
    let get = env.static_method_id(cookies, "getInstance", "()Landroid/webkit/CookieManager;")?;
    let manager = env.call_static_object(cookies, get, &[])?;
    if manager.is_null() {
        return None;
    }
    println!("webview: real CookieManager initialized");
    Some(())
}

fn make_probe(env: &JniEnv, activity: JObject) -> Option<JObject> {
    let view_class = env.find_class("android/webkit/WebView")?;
    let ctor = env.method_id(view_class, "<init>", "(Landroid/content/Context;)V")?;
    let view = env.new_object(view_class, ctor, &[JValue { l: activity }])?;
    report_aux_bitmap_flag(env);
    if software_enabled() {
        SoftwareLayers::new(env)?.apply(env, view)?;
    }
    let settings = env.method_id(view_class, "getSettings", "()Landroid/webkit/WebSettings;")?;
    let settings = env.call_object(view, settings, &[])?;
    let settings_class = env.find_class("android/webkit/WebSettings")?;
    let enable = env.method_id(settings_class, "setJavaScriptEnabled", "(Z)V")?;
    if !env.call_void(settings, enable, &[JValue { z: 1 }]) {
        return None;
    }
    let load = env.method_id(view_class, "loadDataWithBaseURL", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V")?;
    // `PENGUDROID_PROBE_WEBVIEW_HTML=<file>` (test only) loads another page;
    // it must set `document.title = 'PenguDroid JS OK'` once it worked.
    let custom = std::env::var_os("PENGUDROID_PROBE_WEBVIEW_HTML")
        .and_then(|path| std::fs::read_to_string(path).ok());
    let html = custom.as_deref().unwrap_or(concat!(
            "<!doctype html><meta name='viewport' content='width=device-width, initial-scale=1'>",
            "<title>Loading</title><h1>PenguDroid WebView</h1>",
            "<img alt='Rendering test' width='260' height='180' ",
            "onload=\"document.title='PenguDroid JS OK';document.querySelector('p').textContent='Image and JavaScript OK'\" ",
            "src=\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 260 180'%3E",
            "%3Crect width='260' height='180' fill='%230e7490'/%3E",
            "%3Ccircle cx='130' cy='90' r='58' fill='%23facc15'/%3E%3C/svg%3E\"><p>Loading image…</p>"
        ));
    if !env.call_void(
        view,
        load,
        &[
            JValue {
                l: env.new_string("https://pengudroid.invalid/"),
            },
            JValue {
                l: env.new_string(html),
            },
            JValue {
                l: env.new_string("text/html"),
            },
            JValue {
                l: env.new_string("UTF-8"),
            },
            JValue {
                l: std::ptr::null_mut(),
            },
        ],
    ) {
        return None;
    }
    println!("webview: HTML/JavaScript page probe queued");
    Some(view)
}

/// Probe diagnostic: WebView 145 keeps `FORCE_AUXILIARY_BITMAP_RENDERING`
/// (= `!HasRequiredHardwareExtensions()`, i.e. Chromium's
/// `gpu_info.can_support_threaded_texture_mailbox` is false) in the
/// obfuscated static `WV.ld.a`. When set, hardware canvases are drawn through
/// a software bitmap and GPU-only content (WebGL) never reaches the screen.
fn report_aux_bitmap_flag(env: &JniEnv) -> Option<()> {
    let factory = env.find_class("android/webkit/WebView")?;
    let get = env.static_method_id(
        factory,
        "getWebViewClassLoader",
        "()Ljava/lang/ClassLoader;",
    )?;
    let loader = env.call_static_object(factory, get, &[])?;
    let loader_class = env.find_class("java/lang/ClassLoader")?;
    let load = env.method_id(
        loader_class,
        "loadClass",
        "(Ljava/lang/String;)Ljava/lang/Class;",
    )?;
    let class = env.call_object(
        loader,
        load,
        &[JValue {
            l: env.new_string("WV.ld"),
        }],
    )?;
    if class.is_null() {
        return None;
    }
    let field = env.static_field_id(class as JClass, "a", "Z")?;
    let forced = env.static_boolean_field(class as JClass, field);
    println!("webview: force auxiliary bitmap rendering = {forced}");
    Some(())
}
