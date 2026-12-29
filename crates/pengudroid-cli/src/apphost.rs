//! Bind an application into a running `ActivityThread`.
//!
//! On a device `system_server` answers `IActivityManager.attachApplication` by
//! calling back into the app's `ApplicationThread.bindApplication(...)` with an
//! `AppBindData` parcel. Faking that parcel is fragile: it is a 20-field AIDL
//! call whose layout changes between releases and which starts with an
//! interface-token check.
//!
//! JNI can do the same thing without any parcel. `GetMethodID` and `GetFieldID`
//! ignore Java access modifiers, so a native caller can:
//!
//! 1. `ActivityThread.currentActivityThread()` — the instance `main()` created;
//! 2. `new ActivityThread$AppBindData()` and set its fields directly;
//! 3. post `H.BIND_APPLICATION` to its Handler and drive the main queue.
//!
//! That is what the binder callback does, minus the marshalling.

use std::ffi::c_void;

use crate::android_id;
#[path = "package_archive.rs"]
mod package_archive;
use package_archive::Archive;
#[path = "package_query.rs"]
mod package_query;
pub use package_query::probe as probe_package_queries;
#[path = "webview.rs"]
mod webview;
#[path = "attachment_provider.rs"]
mod attachment_provider;
#[path = "authenticator_types.rs"]
mod authenticator_types;
use crate::camera_discovery;
#[path = "host_visibility.rs"]
mod host_visibility;
#[path = "location.rs"]
mod location;
#[path = "max_camera.rs"]
mod max_camera;
#[cfg(any(target_arch = "aarch64", test))]
#[path = "yandex_taxi_test.rs"]
mod yandex_taxi_test;
#[path = "input_probe.rs"]
mod input_probe;
#[path = "motion_batch.rs"]
mod motion_batch;
#[path = "notifications.rs"]
mod notifications;
#[path = "power.rs"]
mod power;
#[path = "rotation.rs"]
mod rotation;
#[path = "service_connections.rs"]
mod service_connections;
#[path = "surface_view.rs"]
mod surface_view;
#[path = "window_scene.rs"]
mod window_scene;
#[path = "window_status_bar.rs"]
mod window_status_bar;
#[path = "telecom.rs"]
mod telecom;
#[path = "text_menu.rs"]
mod text_menu;
#[path = "theme.rs"]
mod theme;

/// The PenguDroid surface geometry, in pixels.
///
/// The size is not a constant here: the launcher picks it from `--width`/
/// `--height` (see [`crate::geometry`]) and exports
/// `PENGUDROID_SURFACE_W`/`_H`/`_DENSITY_DPI`. Everything that has to agree
/// about it reads these accessors: the `DisplayInfo` the framework sees, the
/// `SurfaceControl` handed to `ViewRootImpl`, the window frame, and the EGL
/// surface the gleshim renders into. Before this existed the defaults disagreed
/// — portrait in two places and landscape in two others — so hwui rendered
/// 1280x720 into an FBO the window frame described as 720x1280.
///
/// The density is part of the same policy. Everything the framework lays out is
/// scaled by it (`dp = px * 160 / dpi`), so a 1024x768 window at 320 dpi would
/// report only 512x384 dp and lay out like a phone in a big frame; the policy
/// lowers the density until such a window reports at least 600 dp on its short
/// side and the framework switches to tablet layouts.
fn geometry() -> crate::geometry::Geometry {
    rotation::current(crate::geometry::Geometry::from_env())
}

/// `(width, height)` of the surface in pixels.
fn surface_size() -> (i32, i32) {
    let g = geometry();
    (g.width, g.height)
}

/// Surface width in pixels.
fn surface_w() -> i32 {
    geometry().width
}

/// Surface height in pixels.
fn surface_h() -> i32 {
    geometry().height
}

/// The display density, in dpi.
fn density_dpi() -> i32 {
    geometry().density_dpi
}

/// The surface width in dp (`Configuration.screenWidthDp`).
fn surface_w_dp() -> i32 {
    geometry().width_dp()
}

/// The surface height in dp.
fn surface_h_dp() -> i32 {
    geometry().height_dp()
}

/// `Configuration.ORIENTATION_*` for a surface of this size.
const fn configuration_orientation(width: i32, height: i32) -> i32 {
    const ORIENTATION_PORTRAIT: i32 = 1;
    const ORIENTATION_LANDSCAPE: i32 = 2;
    if width > height {
        ORIENTATION_LANDSCAPE
    } else {
        ORIENTATION_PORTRAIT
    }
}

use std::path::Path;

use crate::jni::{JClass, JFieldId, JMethodId, JObject, JValue, JniEnv};

#[path = "open_uri.rs"]
mod open_uri;
#[path = "activity_probe.rs"]
mod activity_probe;
pub use activity_probe::run as probe_activity_requests;

/// Everything `handleBindApplication` needs to know about the app.
pub struct AppSpec<'a> {
    pub package: &'a str,
    pub apk: &'a Path,
    /// Additional APKs of a split bundle (`.apkm`/`.xapk` `config.<abi>` etc.).
    ///
    /// They are not just native libraries: a split can also carry dex. The app's
    /// `PathClassLoader` is built from `ApplicationInfo.sourceDir` plus
    /// `splitSourceDirs`, so without this a class that lives in the split is
    /// invisible — which is how Roblox died, with
    /// "ClassNotFoundException: com.roblox.client.gmasdk...GmaWebViewInitializerProvider"
    /// for a provider its own manifest declares.
    pub splits: &'a [std::path::PathBuf],
    pub split_names: Option<&'a [String]>,
    pub data_dir: &'a Path,
    pub native_lib_dir: &'a Path,
    /// ABI whose native libraries were selected for this launch. An ARM64
    /// guest uses the native bridge instead of the host's x86_64 ABI.
    pub native_abi: &'a str,
    pub target_sdk: i32,
    pub min_sdk: i32,
    pub declares_nfc: bool,
    pub declares_calls: bool,
    pub declares_wake_lock: bool,
    pub declares_precise_location: bool,
    pub declares_coarse_location: bool,
    /// `android:name` of the `<application>` element, if the manifest has one.
    ///
    /// `LoadedApk.makeApplicationInner` reads it from
    /// `ApplicationInfo.className`; leaving it null makes the framework
    /// instantiate a plain `android.app.Application`, so the app's own
    /// `onCreate` (where Roblox loads its native library) never runs.
    pub app_class: Option<&'a str>,
    pub app_component_factory: Option<&'a str>,
    pub application_flags: i32,
    pub process_name: &'a str,
    /// The manifest's `<provider>` entries.
    ///
    /// `handleBindApplication` calls `installContentProviders(app, providers)`,
    /// and that is how `androidx.startup.InitializationProvider` runs — which is
    /// what initialises WorkManager, EmojiCompat and friends. With an empty list
    /// every one of those stays uninitialised and the app dies on
    /// "WorkManager is not initialized properly".
    pub providers: &'a [crate::apk::Component],
    /// Manifest services, including SDK component-discovery metadata.
    pub services: &'a [crate::apk::Component],
    /// The manifest's `<activity>` entries.
    ///
    /// A hosted `startActivity` needs the same `ActivityInfo` a device's package
    /// manager would supply: at minimum the component's theme, otherwise an
    /// AppCompat activity falls back to the platform theme and throws. Only
    /// components in this list (and in the hosted package) can be launched.
    pub activities: &'a [crate::apk::Component],
    /// `android:theme` of `<application>`, used when an activity declares none.
    pub application_theme: Option<u32>,
    /// Resource ID of the application label, not the launch activity's label.
    pub label_res: Option<u32>,
    /// `android:networkSecurityConfig` resource from the real application
    /// manifest. Android's NetworkSecurityConfigProvider reads this field.
    pub network_security_config: Option<u32>,
    /// Explicit `android:usesCleartextTraffic` value from the manifest.
    pub uses_cleartext_traffic: Option<bool>,
    /// `android:theme` resource id for the launched activity, if the manifest
    /// declares one.
    pub theme: Option<u32>,
    /// Android uid for the app. There is no package manager here, so a fixed
    /// value is used; it only has to be stable and non-zero.
    pub uid: i32,
    /// `android:versionName` from the manifest.
    ///
    /// Games compare it against a minimum the update server advertises. A
    /// hardcoded value makes a current build look ancient: Beach Buggy Racing 2
    /// answered the version check with an "Important Update — please update to
    /// 2026.10.05, your current version is 1.0" dialog instead of the game.
    pub version_name: Option<&'a str>,
    /// Combined versionCodeMajor and versionCode from the manifest.
    pub long_version_code: i64,
    /// `<application>`'s `<meta-data>`, references already resolved.
    pub application_meta: &'a [(String, crate::apk::MetaValue)],
}

fn new_instance(env: &JniEnv, class_name: &str) -> Option<(JClass, JObject)> {
    let class = env.find_class(class_name)?;
    let ctor = env.method_id(class, "<init>", "()V")?;
    let obj = env.new_object(class, ctor, &[])?;
    Some((class, obj))
}

/// Build an `ApplicationInfo` describing the APK we are about to run.
fn build_app_info(env: &JniEnv, spec: &AppSpec<'_>, archive: Option<&Archive>) -> Option<JObject> {
    let (class, info) = match archive {
        Some(parsed) => (env.find_class("android/content/pm/ApplicationInfo")?, parsed.application),
        None => new_instance(env, "android/content/pm/ApplicationInfo")?,
    };

    let set_str = |field: &str, value: &str| match env.field_id(class, field, "Ljava/lang/String;")
    {
        Some(id) => {
            let s = env.new_string(value);
            env.set_object_field(info, id, s);
        }
        None => eprintln!("apphost: ApplicationInfo.{field} not found"),
    };
    let set_int = |field: &str, value: i32| match env.field_id(class, field, "I") {
        Some(id) => env.set_int_field(info, id, value),
        None => eprintln!("apphost: ApplicationInfo.{field} not found"),
    };

    if archive.is_none() {
        set_str("packageName", spec.package);
        if let Some(app_class) = spec.app_class {
            set_str("className", app_class);
            set_str("name", app_class);
        }
        if let Some(factory) = spec.app_component_factory {
            set_str("appComponentFactory", factory);
        }
        if let Some(theme) = spec.application_theme {
            set_int("theme", theme as i32);
        }
        let set_version = env.method_id(class, "setVersionCode", "(J)V")?;
        if !env.call_void(info, set_version, &[JValue { j: spec.long_version_code }]) {
            return None;
        }
        set_int("targetSdkVersion", spec.target_sdk);
        set_int("minSdkVersion", spec.min_sdk);
        let mut application_flags = spec.application_flags;
        if spec.uses_cleartext_traffic.unwrap_or(spec.target_sdk < 28) {
            application_flags |= 1 << 27;
        }
        set_int("flags", application_flags);
        if let Some(resource) = spec.label_res {
            set_int("labelRes", resource as i32);
        }
        if let Some(resource) = spec.network_security_config {
            set_int("networkSecurityConfigRes", resource as i32);
            println!("apphost: ApplicationInfo.networkSecurityConfigRes = 0x{resource:08x}");
        }
        // `BillingClient$Builder.build()` calls `metaData.getBoolean(...)` straight
        // off ApplicationInfo; a null metaData NPEs there (seen in BBR2's
        // VuBillingHelper). Fill it from the manifest's `<application>` meta-data:
        // GMS reads `com.google.android.gms.version` out of it and throws when the
        // tag is missing entirely (seen in Genshin's `OSParamsProvider.attachInfo`).
        if let Some(id) = env.field_id(class, "metaData", "Landroid/os/Bundle;") {
            // `android:value="@integer/..."` references must land in the Bundle as
            // the resolved literal (GMS compares against 12451000, not the 0x7f id),
            // while `android:resource` ids stay raw. Resolve value references
            // through the APK's own resources.arsc here; provider meta-data is
            // built separately and keeps its ids.
            let arsc =
                crate::apk::extract_named(&spec.apk.display().to_string(), "resources.arsc").ok();
            let resolved: Vec<(String, crate::apk::MetaValue)> = spec
                .application_meta
                .iter()
                .map(|(k, v)| {
                    let v = match (v, &arsc) {
                        (crate::apk::MetaValue::ValueRef(r), Some(data)) => {
                            crate::apk::resolve_value_reference(data, *r)
                                .map(crate::apk::MetaValue::Int)
                                .unwrap_or(crate::apk::MetaValue::Ref(*r))
                        }
                        _ => v.clone(),
                    };
                    (k.clone(), v)
                })
                .collect();
            let bundle = build_meta_bundle(env, &resolved)
                .or_else(|| new_instance(env, "android/os/Bundle").map(|(_, b)| b));
            match bundle {
                Some(bundle) => env.set_object_field(info, id, bundle),
                None => eprintln!("apphost: could not instantiate metaData Bundle"),
            }
        }
    } else {
        // Preserve the framework's manifest-derived flags and defaults.
        let installed = env.static_int_field(class, env.static_field_id(class, "FLAG_INSTALLED", "I")?);
        let flags = env.field_id(class, "flags", "I")?;
        env.set_int_field(info, flags, env.int_field(info, flags) | installed);
    }
    set_str("processName", spec.process_name);
    set_int("uid", spec.uid);
    set_str("sourceDir", &spec.apk.display().to_string());
    set_str("publicSourceDir", &spec.apk.display().to_string());
    // A split bundle's other APKs go into `splitSourceDirs`, which is what
    // `LoadedApk.createOrUpdateClassLoaderLocked` appends to the dex path. Without
    // this, every class that lives in a split is "not found" even though the file
    // is right there.
    if !spec.splits.is_empty() {
        let joined: Vec<String> = spec
            .splits
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        let text = joined.join(":");
        if let Some(names) = spec.split_names {
            if let Some(id) = env.field_id(class, "splitNames", "[Ljava/lang/String;") {
                if let Some(arr) = env.string_array(names) {
                    env.set_object_field(info, id, arr);
                }
            }
        }
        match env.field_id(class, "splitSourceDirs", "[Ljava/lang/String;") {
            Some(id) => match env.string_array(&joined) {
                Some(arr) => {
                    env.set_object_field(info, id, arr);
                    println!("apphost: ApplicationInfo.splitSourceDirs = {text}");
                }
                None => eprintln!("apphost: could not build splitSourceDirs"),
            },
            None => eprintln!("apphost: ApplicationInfo.splitSourceDirs not found"),
        }
        // `splitPublicSourceDirs` mirrors it for callers that only look at public
        // paths (package manager dumps, some asset loaders).
        if let Some(id) = env.field_id(class, "splitPublicSourceDirs", "[Ljava/lang/String;") {
            if let Some(arr) = env.string_array(&joined) {
                env.set_object_field(info, id, arr);
            }
        }
    }
    set_str("dataDir", &spec.data_dir.display().to_string());
    // `ContextImpl.createDeviceProtectedStorageContext()` resolves its data
    // directory through `LoadedApk.getDeviceProtectedDataDirFile()`, which is
    // built from these two fields. Leaving them null makes
    // `setupGraphicsSupport` throw "No data directory found for package".
    set_str(
        "deviceProtectedDataDir",
        &spec.data_dir.join("device_protected").display().to_string(),
    );
    set_str(
        "credentialProtectedDataDir",
        &spec.data_dir.display().to_string(),
    );
    set_str(
        "nativeLibraryDir",
        &spec.native_lib_dir.display().to_string(),
    );
    // The launcher stages one ABI in a flat directory (no ISA subdirectory).
    set_str("nativeLibraryRootDir", &spec.native_lib_dir.display().to_string());
    set_str("primaryCpuAbi", spec.native_abi);

    // Read back the fields `LoadedApk` depends on: a silently failed write here
    // shows up much later as "No data directory found for package".
    if let Some(id) = env.field_id(class, "dataDir", "Ljava/lang/String;") {
        let back = env.object_field(info, id);
        match env.get_string(back) {
            Some(s) => println!("apphost: ApplicationInfo.dataDir = {s}"),
            None => eprintln!("apphost: ApplicationInfo.dataDir is null after the write"),
        }
    }
    for field in [
        "deviceProtectedDataDir",
        "credentialProtectedDataDir",
        "sourceDir",
    ] {
        if let Some(id) = env.field_id(class, field, "Ljava/lang/String;") {
            let back = env.object_field(info, id);
            match env.get_string(back) {
                Some(s) => println!("apphost: ApplicationInfo.{field} = {s}"),
                None => eprintln!("apphost: ApplicationInfo.{field} is null after the write"),
            }
        }
    }
    Some(info)
}

fn new_configuration(env: &JniEnv) -> Option<JObject> {
    let (class, config) = new_instance(env, "android/content/res/Configuration")?;
    if let Some(m) = env.method_id(class, "setToDefaults", "()V") {
        env.call_void(config, m, &[]);
    }
    // `LoadApk`/`LocaleList.setDefault` reject an empty locale list, and
    // `setToDefaults()` leaves it empty.
    if let Some(loc) = locale_list(env) {
        if let Some(m) = env.method_id(class, "setLocales", "(Landroid/os/LocaleList;)V") {
            env.call_void(config, m, &[JValue { l: loc }]);
        }
        // `Configuration.updateFrom` only copies the locale list when the delta
        // has `userSetLocale` set, and `setLocales` does not set it. Without
        // this the activity's `Resources` keeps a null locale list and
        // `ConfigurationCompat.getLocales(...)` NPEs.
        if let Some(id) = env.field_id(class, "userSetLocale", "Z") {
            env.set_boolean_field(config, id, true);
        }
    }
    // `setToDefaults()` leaves `densityDpi` at DPI_UNDEFINED (0), which makes
    // `DisplayMetrics.scaledDensity` zero -- and then every `sp` dimension
    // resolves to 0px (NewPipe's auto-size text sizes hit exactly that).
    let set_int = |field: &str, value: i32| {
        if let Some(id) = env.field_id(class, field, "I") {
            env.set_int_field(config, id, value);
        }
    };
    set_int("densityDpi", density_dpi());
    if let Some((mode, field)) = theme::configured().zip(env.field_id(class, "uiMode", "I")) {
        env.set_int_field(config, field, mode.apply(env.int_field(config, field)));
    }
    // Derived from the surface so the two can never disagree again.
    set_int("screenWidthDp", surface_w_dp());
    set_int("screenHeightDp", surface_h_dp());
    set_int("smallestScreenWidthDp", surface_w_dp().min(surface_h_dp()));
    // `setToDefaults()` leaves this ORIENTATION_UNDEFINED. Resources pick
    // `layout-land`/`-port` from it, and engines read it to decide which way up
    // to render, so it has to follow the surface like the dp fields do.
    set_int(
        "orientation",
        configuration_orientation(surface_w(), surface_h()),
    );
    // WindowLayout.computeFrames uses Configuration.windowConfiguration bounds
    // for local relayout, not DisplayInfo or screenWidthDp. Empty bounds made a
    // later relayoutAsync collapse a previously valid activity window to 0x0.
    // Build the real window-manager configuration before Resources copies it.
    let window_class = env.find_class("android/app/WindowConfiguration")?;
    let field = env.field_id(
        class,
        "windowConfiguration",
        "Landroid/app/WindowConfiguration;",
    )?;
    let window = env.object_field(config, field);
    if window.is_null() {
        return None;
    }
    let rect_class = env.find_class("android/graphics/Rect")?;
    let ctor = env.method_id(rect_class, "<init>", "(IIII)V")?;
    let coords = [
        JValue { i: 0 },
        JValue { i: 0 },
        JValue { i: surface_w() },
        JValue { i: surface_h() },
    ];
    let bounds = env.new_object(rect_class, ctor, &coords)?;
    if bounds.is_null() {
        return None;
    }
    let set_bounds = env.method_id(window_class, "setBounds", "(Landroid/graphics/Rect;)V")?;
    if !env.call_void(window, set_bounds, &[JValue { l: bounds }]) {
        return None;
    }
    for name in ["setAppBounds", "setMaxBounds"] {
        let set = env.method_id(window_class, name, "(IIII)V")?;
        if !env.call_void(window, set, &coords) {
            return None;
        }
    }
    let mode = env.method_id(window_class, "setWindowingMode", "(I)V")?;
    if !env.call_void(window, mode, &[JValue { i: 1 }]) {
        return None;
    } // FULLSCREEN
    Some(config)
}

/// Use the same locale as Java's default, initialized with ART's user.locale.
fn locale_list(env: &JniEnv) -> Option<JObject> {
    let class = env.find_class("android/os/LocaleList")?;
    let get_default = env.static_method_id(class, "getDefault", "()Landroid/os/LocaleList;")?;
    env.call_static_object(class, get_default, &[])
}

/// Give the app's `Resources` a usable `Configuration`.
///
/// `Resources` keeps its own `Configuration` instance, separate from the one in
/// `AppBindData`, and `ConfigurationCompat.getLocales(...)` NPEs when that
/// instance's locale list is null (NewPipe's `Localization.getAppLocale`).
fn fix_app_configuration(env: &JniEnv, data: JObject) {
    let Some(bind_class) = env.find_class("android/app/ActivityThread$AppBindData") else {
        return;
    };
    let Some(info_field) = env.field_id(bind_class, "info", "Landroid/app/LoadedApk;") else {
        return;
    };
    let loaded_apk = env.object_field(data, info_field);
    if loaded_apk.is_null() {
        return;
    }
    let Some(apk_class) = env.find_class("android/app/LoadedApk") else {
        return;
    };
    let Some(get_res) = env.method_id(
        apk_class,
        "getResources",
        "()Landroid/content/res/Resources;",
    ) else {
        return;
    };
    let Some(res) = env.call_object(loaded_apk, get_res, &[]) else {
        return;
    };
    if res.is_null() {
        return;
    }
    let Some(res_class) = env.find_class("android/content/res/Resources") else {
        return;
    };
    let Some(get_cfg) = env.method_id(
        res_class,
        "getConfiguration",
        "()Landroid/content/res/Configuration;",
    ) else {
        return;
    };
    let Some(cfg) = env.call_object(res, get_cfg, &[]) else {
        return;
    };
    if cfg.is_null() {
        return;
    }
    let Some(cfg_class) = env.find_class("android/content/res/Configuration") else {
        return;
    };
    if let Some(loc) = locale_list(env) {
        if let Some(m) = env.method_id(cfg_class, "setLocales", "(Landroid/os/LocaleList;)V") {
            env.call_void(cfg, m, &[JValue { l: loc }]);
        } else {
            eprintln!("apphost: Configuration.setLocales missing");
        }
    } else {
        eprintln!("apphost: cannot build a LocaleList");
    }
    if let Some(get_locales) = env.method_id(cfg_class, "getLocales", "()Landroid/os/LocaleList;") {
        let locales = env.call_object(cfg, get_locales, &[]);
        match locales {
            Some(l) if !l.is_null() => println!("apphost: app Resources locales = ok"),
            _ => eprintln!("apphost: app Resources locales = NULL"),
        }
    }
    if let Some(id) = env.field_id(cfg_class, "densityDpi", "I") {
        env.set_int_field(cfg, id, density_dpi());
    }
    // `ResourcesManager` builds every new `Resources` from its process-wide
    // configuration, and `Resources.getSystem()` exposes that same instance.
    // Patching it directly is the only way to reach the copy the activity gets.
    if let Some(get_system) =
        env.static_method_id(res_class, "getSystem", "()Landroid/content/res/Resources;")
    {
        if let Some(sys) = env.call_static_object(res_class, get_system, &[]) {
            if let Some(sys_cfg) = env.call_object(sys, get_cfg, &[]) {
                if !sys_cfg.is_null() {
                    if let Some(loc) = locale_list(env) {
                        if let Some(m) =
                            env.method_id(cfg_class, "setLocales", "(Landroid/os/LocaleList;)V")
                        {
                            env.call_void(sys_cfg, m, &[JValue { l: loc }]);
                        }
                    }
                    if let Some(id) = env.field_id(cfg_class, "densityDpi", "I") {
                        env.set_int_field(sys_cfg, id, density_dpi());
                    }
                    if let Some(get_locales) =
                        env.method_id(cfg_class, "getLocales", "()Landroid/os/LocaleList;")
                    {
                        let l = env.call_object(sys_cfg, get_locales, &[]);
                        match l {
                            Some(v) if !v.is_null() => println!("apphost: system locales = ok"),
                            _ => eprintln!("apphost: system locales = NULL"),
                        }
                    }
                }
            }
        }
    }
    // `ResourcesManager` keeps a process-wide configuration that every new
    // `Resources` is built from; the system server normally pushes it with
    // `applyConfigurationToResources`. Without it the activity's own
    // `Resources` gets a bare `Configuration` whose locale list is null.
    if let Some(rm_class) = env.find_class("android/app/ResourcesManager") {
        // `applyConfigurationToResources` is an *instance* method returning
        // boolean; the singleton comes from `ResourcesManager.getInstance()`.
        if let (Some(get_instance), Some(apply)) = (
            env.static_method_id(rm_class, "getInstance", "()Landroid/app/ResourcesManager;"),
            env.method_id(
                rm_class,
                "applyConfigurationToResources",
                "(Landroid/content/res/Configuration;Landroid/content/res/CompatibilityInfo;)Z",
            ),
        ) {
            if let Some(rm) = env.call_static_object(rm_class, get_instance, &[]) {
                let compat = system_compat_info(env).unwrap_or(std::ptr::null_mut());
                if env
                    .call_boolean(rm, apply, &[JValue { l: cfg }, JValue { l: compat }])
                    .is_some()
                {
                    println!("apphost: applied the configuration to ResourcesManager");
                } else {
                    eprintln!("apphost: applyConfigurationToResources threw");
                }
                // JNI field access ignores `private`, so the process-wide
                // configuration can be inspected (and patched) directly.
                if let Some(f) = env.field_id(
                    rm_class,
                    "mResConfiguration",
                    "Landroid/content/res/Configuration;",
                ) {
                    let res_cfg = env.object_field(rm, f);
                    if !res_cfg.is_null() {
                        if let Some(get_locales) =
                            env.method_id(cfg_class, "getLocales", "()Landroid/os/LocaleList;")
                        {
                            let l = env.call_object(res_cfg, get_locales, &[]);
                            match l {
                                Some(v) if !v.is_null() => {
                                    println!("apphost: mResConfiguration locales = ok")
                                }
                                _ => eprintln!("apphost: mResConfiguration locales = NULL"),
                            }
                        }
                        if let Some(loc) = locale_list(env) {
                            if let Some(m) =
                                env.method_id(cfg_class, "setLocales", "(Landroid/os/LocaleList;)V")
                            {
                                env.call_void(res_cfg, m, &[JValue { l: loc }]);
                            }
                        }
                    }
                }
            }
        }
    }
    println!("apphost: patched the app Resources configuration");
}

/// Print how many families `Typeface`'s system font map holds.
///
/// `loadPreinstalledSystemFontMap()` is normally called from
/// `ActivityThread.handleBindApplication`, so the diagnostic triggers it too -
/// otherwise the map is simply still empty.
pub fn font_map_size(env: &JniEnv) {
    let Some(tf) = env.find_class("android/graphics/Typeface") else {
        eprintln!("--fontmap: no Typeface");
        return;
    };
    if let Some(load) = env.static_method_id(tf, "loadPreinstalledSystemFontMap", "()V") {
        if !env.call_static_void(tf, load, &[]) {
            eprintln!("--fontmap: loadPreinstalledSystemFontMap threw");
        }
    } else {
        eprintln!("--fontmap: no loadPreinstalledSystemFontMap");
    }
    let Some(get) = env.static_method_id(tf, "getSystemFontMap", "()Ljava/util/Map;") else {
        eprintln!("--fontmap: no Typeface.getSystemFontMap");
        return;
    };
    let Some(map) = env.call_static_object(tf, get, &[]) else {
        eprintln!("--fontmap: getSystemFontMap threw");
        return;
    };
    let Some(map_class) = env.find_class("java/util/Map") else {
        return;
    };
    let Some(size) = env.method_id(map_class, "size", "()I") else {
        return;
    };
    let n = env.call_static_object(map, size, &[]);
    let _ = n;
    let f: unsafe extern "C" fn(*mut c_void, JObject, JMethodId, *const JValue) -> i32 =
        unsafe { self::call_int_method(env) };
    let count = unsafe { f(env.0, map, size, std::ptr::null()) };
    println!("--fontmap: {count} families");
}

fn call_int_method(
    env: &JniEnv,
) -> unsafe extern "C" fn(*mut c_void, JObject, JMethodId, *const JValue) -> i32 {
    // JNINativeInterface slot 51 = CallIntMethodA (49 is the varargs variant).
    unsafe {
        let table = *(env.0 as *const *const *const c_void);
        std::mem::transmute(*table.add(51))
    }
}

/// `list.size()` through the `java.util.List` interface.
fn list_size(env: &JniEnv, list: JObject) -> Option<i32> {
    let class = env.find_class("java/util/List")?;
    let method = env.method_id(class, "size", "()I")?;
    let f = unsafe { call_int_method(env) };
    let value = unsafe { f(env.0, list, method, std::ptr::null()) };
    env.exception_check().then_some(value)
}

/// `map.size()` through the `java.util.Map` interface.
fn map_size(env: &JniEnv, map: JObject) -> Option<i32> {
    let class = env.find_class("java/util/Map")?;
    let method = env.method_id(class, "size", "()I")?;
    let f = unsafe { call_int_method(env) };
    let value = unsafe { f(env.0, map, method, std::ptr::null()) };
    env.exception_check().then_some(value)
}

/// `PENGUDROID_FONTDEBUG=2`: step through the fonts.xml parse by hand.
///
/// `FontListParser.readFamilies` returns an empty list without throwing, so the
/// only way to see where it collapses is to drive the same `XmlPullParser`
/// calls and report the event stream.
pub fn font_parse_debug(env: &JniEnv) {
    let Some(xml) = env.find_class("android/util/Xml") else {
        eprintln!("fontparse: android.util.Xml not found");
        return;
    };
    let Some(new_parser) =
        env.static_method_id(xml, "newPullParser", "()Lorg/xmlpull/v1/XmlPullParser;")
    else {
        eprintln!("fontparse: Xml.newPullParser missing");
        return;
    };
    let Some(parser) = env.call_static_object(xml, new_parser, &[]) else {
        eprintln!("fontparse: newPullParser threw");
        return;
    };
    if parser.is_null() {
        eprintln!("fontparse: newPullParser returned null");
        return;
    }
    let Some(parser_class) = env.find_class("org/xmlpull/v1/XmlPullParser") else {
        return;
    };

    // setInput(InputStream, String)
    let Some(file_class) = env.find_class("java/io/FileInputStream") else {
        return;
    };
    let Some(file_ctor) = env.method_id(file_class, "<init>", "(Ljava/lang/String;)V") else {
        return;
    };
    let path = env.new_string("/system/etc/fonts.xml");
    let Some(stream) = env.new_object(file_class, file_ctor, &[JValue { l: path }]) else {
        eprintln!("fontparse: FileInputStream threw");
        return;
    };
    let Some(set_input) = env.method_id(
        parser_class,
        "setInput",
        "(Ljava/io/InputStream;Ljava/lang/String;)V",
    ) else {
        eprintln!("fontparse: setInput missing");
        return;
    };
    if !env.call_void(
        parser,
        set_input,
        &[
            JValue { l: stream },
            JValue {
                l: std::ptr::null_mut(),
            },
        ],
    ) {
        eprintln!("fontparse: setInput threw");
        return;
    }

    let Some(next_tag) = env.method_id(parser_class, "nextTag", "()I") else {
        return;
    };
    let Some(next) = env.method_id(parser_class, "next", "()I") else {
        return;
    };
    let Some(get_name) = env.method_id(parser_class, "getName", "()Ljava/lang/String;") else {
        return;
    };
    let Some(get_event) = env.method_id(parser_class, "getEventType", "()I") else {
        return;
    };
    let Some(get_text) = env.method_id(parser_class, "getText", "()Ljava/lang/String;") else {
        return;
    };

    let int_call = unsafe { call_int_method(env) };
    let event = unsafe { int_call(env.0, parser, next_tag, std::ptr::null()) };
    if !env.exception_check() {
        eprintln!("fontparse: nextTag threw");
        return;
    }
    let root = env
        .call_object(parser, get_name, &[])
        .and_then(|n| env.get_string(n));
    println!("fontparse: nextTag -> event {event}, root {root:?}");

    let mut families = 0;
    let mut fonts = 0;
    let mut texts = 0;
    let mut first_text: Option<String> = None;
    for _ in 0..4000 {
        let ev = unsafe { int_call(env.0, parser, next, std::ptr::null()) };
        if !env.exception_check() {
            eprintln!("fontparse: next() threw after {families} families");
            return;
        }
        match ev {
            1 => break, // END_DOCUMENT
            2 => {
                let name = env
                    .call_object(parser, get_name, &[])
                    .and_then(|n| env.get_string(n));
                match name.as_deref() {
                    Some("family") => families += 1,
                    Some("font") => fonts += 1,
                    _ => {}
                }
            }
            4 => {
                texts += 1;
                if first_text.is_none() {
                    first_text = env
                        .call_object(parser, get_text, &[])
                        .and_then(|t| env.get_string(t));
                }
            }
            _ => {}
        }
    }
    println!(
        "fontparse: families={families} fonts={fonts} text-events={texts} first-text={first_text:?}"
    );
    let _ = get_event;

    // Does `File.isFile()` agree with the shell?
    let Some(file) = env.find_class("java/io/File") else {
        return;
    };
    let Some(ctor) = env.method_id(file, "<init>", "(Ljava/lang/String;)V") else {
        return;
    };
    let Some(is_file) = env.method_id(file, "isFile", "()Z") else {
        return;
    };
    let Some(exists) = env.method_id(file, "exists", "()Z") else {
        return;
    };
    let bool_call: unsafe extern "C" fn(*mut c_void, JObject, JMethodId, *const JValue) -> u8 = unsafe {
        let table = *(env.0 as *const *const *const c_void);
        std::mem::transmute(*table.add(39)) // CallBooleanMethodA
    };
    for p in ["/system/fonts/Roboto-Regular.ttf", "/system/etc/fonts.xml"] {
        let s = env.new_string(p);
        let Some(f) = env.new_object(file, ctor, &[JValue { l: s }]) else {
            continue;
        };
        let e = unsafe { bool_call(env.0, f, exists, std::ptr::null()) };
        let r = unsafe { bool_call(env.0, f, is_file, std::ptr::null()) };
        println!("fontparse: {p} exists={e} isFile={r}");
    }
}

/// `PENGUDROID_FONTDEBUG=1`: pinpoint why the system font map comes out empty.
///
/// Walks the chain `FontListParser` -> `SystemFonts.buildSystemFallback` ->
/// `Font.Builder.build` and reports where it collapses, so the fix can target
/// the native call that actually fails instead of guessing.
pub fn font_debug(env: &JniEnv) {
    let Some(sf) = env.find_class("android/graphics/fonts/SystemFonts") else {
        eprintln!("fontdebug: SystemFonts not found");
        return;
    };
    let Some(get_cfg) = env.static_method_id(
        sf,
        "getSystemPreinstalledFontConfig",
        "()Landroid/text/FontConfig;",
    ) else {
        eprintln!("fontdebug: getSystemPreinstalledFontConfig missing");
        return;
    };
    let Some(config) = env.call_static_object(sf, get_cfg, &[]) else {
        eprintln!("fontdebug: getSystemPreinstalledFontConfig threw");
        return;
    };
    if config.is_null() {
        eprintln!("fontdebug: font config is null");
        return;
    }
    let families = env
        .method_id(
            env.find_class("android/text/FontConfig")
                .unwrap_or(std::ptr::null_mut()),
            "getFontFamilies",
            "()Ljava/util/List;",
        )
        .and_then(|m| env.call_object(config, m, &[]));
    match families {
        Some(list) => println!("fontdebug: config families = {:?}", list_size(env, list)),
        None => eprintln!("fontdebug: getFontFamilies threw"),
    }

    let Some(build) = env.static_method_id(
        sf,
        "buildSystemFallback",
        "(Landroid/text/FontConfig;)Ljava/util/Map;",
    ) else {
        eprintln!("fontdebug: buildSystemFallback missing");
        return;
    };
    match env.call_static_object(sf, build, &[JValue { l: config }]) {
        Some(map) if map.is_null() => eprintln!("fontdebug: buildSystemFallback returned null"),
        Some(map) => println!("fontdebug: fallback families = {:?}", map_size(env, map)),
        None => eprintln!("fontdebug: buildSystemFallback threw"),
    }

    // The single most informative step: can a Font be built from a real file?
    let Some(file_class) = env.find_class("java/io/File") else {
        return;
    };
    let Some(file_ctor) = env.method_id(file_class, "<init>", "(Ljava/lang/String;)V") else {
        return;
    };
    let path = env.new_string("/system/fonts/Roboto-Regular.ttf");
    let Some(file) = env.new_object(file_class, file_ctor, &[JValue { l: path }]) else {
        eprintln!("fontdebug: File ctor threw");
        return;
    };
    let Some(font_builder) = env.find_class("android/graphics/fonts/Font$Builder") else {
        eprintln!("fontdebug: Font$Builder not found");
        return;
    };
    let Some(ctor) = env.method_id(font_builder, "<init>", "(Ljava/io/File;)V") else {
        eprintln!("fontdebug: Font$Builder(File) missing");
        return;
    };
    let Some(builder) = env.new_object(font_builder, ctor, &[JValue { l: file }]) else {
        eprintln!("fontdebug: Font$Builder ctor threw");
        return;
    };
    let Some(build_font) = env.method_id(font_builder, "build", "()Landroid/graphics/fonts/Font;")
    else {
        eprintln!("fontdebug: Font$Builder.build missing");
        return;
    };
    match env.call_object(builder, build_font, &[]) {
        Some(font) if font.is_null() => eprintln!("fontdebug: Font.Builder.build returned null"),
        Some(_) => println!("fontdebug: Font.Builder.build ok"),
        None => eprintln!("fontdebug: Font.Builder.build threw (see above)"),
    }
}

/// The package being hosted, for per-app host configuration.
///
/// [`bind_application`] is the only path that reaches [`loop_forever`], so the
/// input pump can read the keymap for this package without threading a
/// parameter through the JNI setup.
static APP_PACKAGE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static WEBVIEW_PROVIDER_READY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static WEBVIEW_STUB_TOAST_PENDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static MEMORY_GC_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const MEMORY_GC_DEFAULT_THRESHOLD_MIB: u64 = 512;
const MEMORY_GC_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);
const MEMORY_GC_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);

fn parse_smaps_rollup_pss(input: &str) -> Option<u64> {
    input
        .lines()
        .find_map(|line| line.strip_prefix("Pss:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

fn process_pss_bytes() -> Option<u64> {
    std::fs::read_to_string("/proc/self/smaps_rollup")
        .ok()
        .and_then(|smaps| parse_smaps_rollup_pss(&smaps))
}

fn memory_gc_threshold_bytes() -> Option<u64> {
    let mib = std::env::var("PENGUDROID_GC_MEMORY_MIB")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(MEMORY_GC_DEFAULT_THRESHOLD_MIB);
    (mib != 0).then(|| mib.checked_mul(1024 * 1024)).flatten()
}

fn digital_id_uses_stub(
    package: &str,
    qt_provider_ready: bool,
    override_value: Option<&std::ffi::OsStr>,
) -> bool {
    package == "ru.oneme.app"
        && override_value.map_or(!qt_provider_ready, |value| value == "0")
}

fn webview_stub_enabled() -> bool {
    APP_PACKAGE.get().is_some_and(|package| {
        let available = (WEBVIEW_PROVIDER_READY.load(std::sync::atomic::Ordering::Acquire)
            || webview::lazy_may_be_available())
            && std::env::var_os("PENGUDROID_QT_HOST").is_some();
        digital_id_uses_stub(
            package,
            available,
            std::env::var_os("PENGUDROID_WEBVIEW_REAL").as_deref(),
        )
    })
}

fn show_toast(env: &JniEnv, message: &str) {
    let _ = (|| -> Option<()> {
        let globals = env.find_class("android/app/AppGlobals")?;
        let get_app = env.static_method_id(
            globals,
            "getInitialApplication",
            "()Landroid/app/Application;",
        )?;
        let app = env.call_static_object(globals, get_app, &[])?;
        let toast_class = env.find_class("android/widget/Toast")?;
        let make_text = env.static_method_id(
            toast_class,
            "makeText",
            "(Landroid/content/Context;Ljava/lang/CharSequence;I)Landroid/widget/Toast;",
        )?;
        let text = env.new_string(message);
        let toast = env.call_static_object(
            toast_class,
            make_text,
            &[JValue { l: app }, JValue { l: text }, JValue { i: 0 }],
        )?;
        let show = env.method_id(toast_class, "show", "()V")?;
        env.call_void(toast, show, &[]);
        Some(())
    })();
}

fn show_webview_stub_toast(env: &JniEnv) {
    if WEBVIEW_STUB_TOAST_PENDING.swap(false, std::sync::atomic::Ordering::AcqRel) {
        show_toast(env, "WebView недоступен в этой сборке");
    }
}

/// API 37's ApplicationThread.bindApplication initializes this before posting
/// AppBindData. The host builds AppBindData itself, so reproduce that step.
/// Validate the loaded framework, not the APK's declared target SDK.
fn require_android17(env: &JniEnv) -> Option<()> {
    let version = env.find_class("android/os/Build$VERSION")?;
    let field = env.static_field_id(version, "SDK_INT", "I")?;
    let sdk = env.static_int_field(version, field);
    if sdk != pengudroid_proto::abi::ANDROID_API_LEVEL {
        eprintln!("apphost: Android 17 / API 37 is required; loaded framework SDK_INT={sdk}");
        return None;
    }
    Some(())
}

fn install_system_features_cache(env: &JniEnv, nfc: bool, wifi: bool, camera_video: bool) -> Option<()> {
    let _frame = env.local_frame(32)?;
    require_android17(env)?;
    let class = env.find_class("android/content/pm/SystemFeaturesCache")?;
    let has = env.static_method_id(class, "hasInstance", "()Z")?;
    if env.call_static_boolean(class, has, &[])? {
        return Some(());
    }
    let (list_class, list) = new_instance(env, "java/util/ArrayList")?;
    let add = env.method_id(list_class, "add", "(Ljava/lang/Object;)Z")?;
    // Describe implemented virtual input/audio, screen modes, and Vulkan WSI.
    // Advertise camera only with the foreground recording bridge installed.
    for (name, version) in [
        ("android.hardware.audio.output", 0i32),
        ("android.hardware.touchscreen", 0),
        ("android.hardware.screen.portrait", 0),
        ("android.hardware.screen.landscape", 0),
        ("android.hardware.vulkan.level", 1),
        ("android.hardware.vulkan.version", 0x0040_1000),
        ("android.hardware.vulkan.compute", 0),
    ]
    .into_iter()
    .chain(nfc.then_some(("android.hardware.nfc", 0)))
    .chain(camera_video.then_some(("android.hardware.camera.any", 0)))
    // WifiFrameworkInitializer returns no WifiManager without this feature.
    // Advertise the compatibility manager only once its WifiInfo reply exists.
    .chain(wifi.then_some(("android.hardware.wifi", 0)))
    {
        let (feature_class, feature) = new_instance(env, "android/content/pm/FeatureInfo")?;
        let name_field = env.field_id(feature_class, "name", "Ljava/lang/String;")?;
        env.set_object_field(feature, name_field, env.new_string(name));
        if version != 0 {
            if let Some(ver_field) = env.field_id(feature_class, "version", "I") {
                env.set_int_field(feature, ver_field, version);
            }
        }
        if env.call_boolean(list, add, &[JValue { l: feature }])? != true {
            return None;
        }
    }
    let ctor = env.method_id(class, "<init>", "(Ljava/util/Collection;)V")?;
    let cache = env.new_object(class, ctor, &[JValue { l: list }])?;
    let install = env.static_method_id(
        class,
        "setInstance",
        "(Landroid/content/pm/SystemFeaturesCache;)V",
    )?;
    if !env.call_static_void(class, install, &[JValue { l: cache }]) {
        return None;
    }
    // Normal bindApplication receives this descriptor from system_server.
    // Our hosted bootstrap creates the real native mapping locally for now.
    let shared_class = env.find_class("com/android/internal/os/ApplicationSharedMemory")?;
    let create = env.static_method_id(
        shared_class,
        "create",
        "()Lcom/android/internal/os/ApplicationSharedMemory;",
    )?;
    let shared = env.call_static_object(shared_class, create, &[])?;
    if shared.is_null() {
        return None;
    }
    let versions = env.method_id(class, "getSdkFeatureVersions", "()[I")?;
    let versions = env.call_object(cache, versions, &[])?;
    let write = env.method_id(shared_class, "writeSystemFeaturesCache", "([I)V")?;
    if !env.call_void(shared, write, &[JValue { l: versions }]) {
        return None;
    }
    let set_shared = env.static_method_id(
        shared_class,
        "setInstance",
        "(Lcom/android/internal/os/ApplicationSharedMemory;)V",
    )?;
    if !env.call_static_void(shared_class, set_shared, &[JValue { l: shared }]) {
        return None;
    }
    println!("features: installed hosted system feature cache and native shared memory");
    Some(())
}

pub fn probe_platform_state(env: &JniEnv) -> bool {
    let run = || -> Option<()> {
        let _frame = env.local_frame(32)?;
        install_system_features_cache(env, false, false, false)?;
        install_media_transactions(env)?;
        install_media_session_transactions(env)?;
        install_user_thermal_transactions(env)?;
        let class = env.find_class("android/content/pm/SystemFeaturesCache")?;
        let get = env.static_method_id(
            class,
            "getInstance",
            "()Landroid/content/pm/SystemFeaturesCache;",
        )?;
        let cache = env.call_static_object(class, get, &[])?;
        let get_versions = env.method_id(class, "getSdkFeatureVersions", "()[I")?;
        let expected = env.call_object(cache, get_versions, &[])?;
        let shared_class = env.find_class("com/android/internal/os/ApplicationSharedMemory")?;
        let get_shared = env.static_method_id(
            shared_class,
            "getInstance",
            "()Lcom/android/internal/os/ApplicationSharedMemory;",
        )?;
        let shared = env.call_static_object(shared_class, get_shared, &[])?;
        let read = env.method_id(shared_class, "readSystemFeaturesCache", "()[I")?;
        let actual = env.call_object(shared, read, &[])?;
        let arrays = env.find_class("java/util/Arrays")?;
        let equals = env.static_method_id(arrays, "equals", "([I[I)Z")?;
        if !env.call_static_boolean(
            arrays,
            equals,
            &[JValue { l: expected }, JValue { l: actual }],
        )? {
            return None;
        }
        println!("platform: feature cache native shared-memory roundtrip passed");
        Some(())
    };
    run().is_some()
}

/// Use the framework's logcat-only ProtoLog implementation when no Perfetto
/// producer daemon exists. Android 17 otherwise constructs and registers a
/// Perfetto data source during the first Activity launch, before onCreate.
/// PENGUDROID_PERFETTO=1 keeps the native Perfetto path for a future backend.
fn configure_protolog(env: &JniEnv) -> bool {
    if std::env::var_os("PENGUDROID_PERFETTO").is_some() {
        return true;
    }
    let Some(proto_log) = env.find_class("com/android/internal/protolog/ProtoLog") else {
        return false;
    };
    let Some(controller_field) = env.static_field_id(
        proto_log,
        "sController",
        "Lcom/android/internal/protolog/ProtoLogController;",
    ) else {
        return false;
    };
    let controller = env.static_object_field(proto_log, controller_field);
    if controller.is_null() {
        return false;
    }
    let Some(controller_class) = env.find_class("com/android/internal/protolog/ProtoLogController")
    else {
        return false;
    };
    let Some(instance_field) = env.field_id(
        controller_class,
        "mProtoLogInstance",
        "Lcom/android/internal/protolog/common/IProtoLog;",
    ) else {
        return false;
    };
    if !env.object_field(controller, instance_field).is_null() {
        return true;
    }
    let Some((_, logcat)) =
        new_instance(env, "com/android/internal/protolog/LogcatOnlyProtoLogImpl")
    else {
        return false;
    };
    env.set_object_field(controller, instance_field, logcat);
    println!("apphost: ProtoLog uses logcat (no Perfetto daemon)");
    true
}

/// Bind the app into `thread`, the object returned by
/// `ActivityThread.currentActivityThread()`.
pub fn bind_application(env: &JniEnv, thread: JObject, spec: &AppSpec<'_>) -> bool {
    crate::launcher::report_launch_stage("19/25 CONFIGURING ANDROID SERVICES...");
    rotation::initial_viewport();
    let _ = APP_PACKAGE.set(spec.package.to_string());
    install_hosted_uid(spec.uid);
    if install_hosted_package(env, spec.package).is_none()
        || install_hosted_activities(spec.activities.iter().map(|entry| entry.name.as_str()))
            .is_none()
    {
        eprintln!("apphost: cannot publish the hosted package to the binder broker");
        return false;
    }
    if !crate::process_identity::install(env, spec.uid) {
        eprintln!("apphost: cannot install the Android application process identity");
        return false;
    }
    if install_service_manager_abi(env).is_none() {
        eprintln!("apphost: cannot resolve framework ServiceManager ABI");
        return false;
    }
    // Identity, target SDK and the service manager are established. The
    // verifier needs none of the camera/audio/UI bridges being set up next.
    let signing = SigningJob::start(env, spec);
    let camera = camera_discovery::install(env);
    if !camera.discovery {
        max_camera::configure(spec.package, spec.long_version_code as u32);
    }
    if install_application_transactions(env).is_none() {
        eprintln!("apphost: cannot resolve application service transactions");
        return false;
    }
    if install_running_app_process(env, spec).is_none() {
        env.describe_exception();
        eprintln!("apphost: cannot publish the hosted app in ActivityManager.getRunningAppProcesses");
    }
    if install_user_thermal_transactions(env).is_none() {
        eprintln!("apphost: cannot resolve Android 17 user/thermal service transactions");
        return false;
    }
    if install_netstats_stubs(env).is_none() {
        env.describe_exception();
        eprintln!("apphost: Android traffic statistics stubs unavailable");
    }
    if install_service_transactions(
        env,
        "android/app/IActivityManager$Stub",
        "__pengudroid_binder_set_pending_broadcast_transactions",
        &["getIntentSender", "getIntentSenderWithFeature"],
    )
    .is_none()
    {
        env.describe_exception();
        eprintln!("apphost: local broadcast PendingIntent tokens unavailable");
    }
    if install_all_files_access_transactions(env).is_none() {
        env.exception_check();
        eprintln!("apphost: cannot install Android all-files access checks");
    }
    if location::install_permissions(env, spec).is_none() {
        env.describe_exception();
        eprintln!("apphost: permission checks or location bridge unavailable");
    }
    if std::env::var_os("PENGUDROID_QT_HOST").is_some() {
        install_popup_frame_resolver();
        if power::install(env, spec.package, spec.declares_wake_lock).is_none() {
            eprintln!("apphost: Aurora power bridge unavailable");
        }
        if notifications::install(env, spec.package).is_some() {
            println!("apphost: Aurora local notifications installed");
        } else {
            env.describe_exception();
            eprintln!("apphost: Aurora notifications unavailable; using notification stubs");
        }
    }
    if spec.declares_calls && std::env::var_os("PENGUDROID_QT_HOST").is_some() {
        let services = spec.services.iter()
            .filter(|s| {
                s.enabled && !s.isolated_process
                    && s.service_actions.iter().any(|a| a == "android.telecom.ConnectionService")
            })
            .map(|s| s.name.as_str()).collect::<Vec<_>>().join("\n");
        if telecom::install(env, spec.package, &services).is_some() {
            println!("apphost: Aurora Telecom bridge installed");
        } else {
            env.describe_exception();
            eprintln!("apphost: Aurora Telecom bridge unavailable");
        }
    }
    // Non-fatal: without it BillingClient retries its bind forever, but a
    // framework revision without the broker symbols must not block the launch.
    if install_billing(env).is_none() {
        eprintln!("apphost: hosted Play Billing replies unavailable; billing binds will stall");
    }
    if install_vending_query_reply(env).is_none() {
        eprintln!(
            "apphost: vending queryIntentServices reply unavailable; the billing probe will stall"
        );
    }
    if install_audio_focus_transactions(env).is_none() {
        eprintln!("apphost: cannot resolve framework audio focus transactions");
        return false;
    }
    if install_audio_player_transactions(env).is_none() {
        eprintln!("apphost: cannot resolve framework audio player transactions");
        return false;
    }
    // Non-fatal: an empty audio-port cache only costs log noise, so a
    // framework revision that renames the field must not block the launch.
    if install_audio_policy_transactions(env).is_none() {
        eprintln!("apphost: audio policy transaction codes unavailable; the framework audio-port cache stays empty");
    } else {
        install_audio_attributes_reply(env);
    }
    if install_media_transactions(env).is_none() {
        eprintln!("apphost: cannot resolve Android 17 media session/metrics transactions");
        return false;
    }
    if install_media_session_transactions(env).is_none() {
        eprintln!("apphost: cannot resolve Android 17 media session setter transactions");
        return false;
    }
    if install_virtual_keyboard(env).is_none() {
        eprintln!("apphost: cannot install the Android virtual keyboard");
        return false;
    }
    if install_virtual_gamepad(env).is_none() {
        env.exception_check();
        eprintln!("apphost: warning: could not install the virtual Xbox 360 gamepad");
    }
    let nfc = crate::nfc::install(env, spec.package, spec.declares_nfc);
    if !spec.services.is_empty() && service_connections::install(env).is_none() {
        env.describe_exception();
        eprintln!("apphost: service connection bridge unavailable; hosted binds will be rejected");
    }
    let (connected, wifi) = install_connectivity(env).unwrap_or_default();
    if !connected {
        env.exception_check();
        eprintln!("apphost: no active network published; apps will report no connectivity");
    }
    if install_system_features_cache(env, nfc, wifi, camera.video).is_none() {
        eprintln!("apphost: cannot initialize the framework system feature cache");
        return false;
    }
    crate::launcher::report_launch_stage("20/25 BUILDING APPLICATION INFO...");
    let Some((bind_class, data)) = new_instance(env, "android/app/ActivityThread$AppBindData")
    else {
        eprintln!("apphost: cannot allocate AppBindData");
        return false;
    };

    let archive = Archive::parse(env, thread, spec);
    if archive.is_none() {
        println!("apphost: using bundle manifest metadata (split APK or archive parser unavailable)");
    }
    let Some(app_info) = build_app_info(env, spec, archive.as_ref()) else {
        eprintln!("apphost: cannot build ApplicationInfo");
        return false;
    };
    if !install_package_manager_replies(env, app_info, spec, signing, archive.as_ref()) {
        eprintln!("apphost: cannot initialize PackageManager metadata");
        return false;
    }
    if install_storage_volumes(env, spec).is_none() {
        env.exception_check();
        eprintln!("apphost: no primary storage volume; getExternalFilesDir() will be null");
    }
    if std::env::var_os("PENGUDROID_QT_HOST").is_some() {
        crate::battery::refresh(env);
    }
    // `RobloxApplication.onCreate` reads `Settings.Global` (through
    // `Settings.NameValueCache`), which resolves the `settings` provider via
    // `IActivityManager.getContentProvider` *during* the bind. The reply has to
    // be in place before `handleBindApplication` runs, not after it.
    let android_id = match android_id::load_or_create(spec.data_dir) {
        Ok(id) => id,
        Err(error) => {
            eprintln!("apphost: cannot load or persist Android ID for {}: {error}", spec.package);
            return false;
        }
    };
    install_provider_replies(env, app_info, spec.package, &android_id);
    // `RobloxApplication.onCreate` also asks `DisplayManager` for the default
    // display's size, which goes through `IDisplayManager.getDisplayInfo`.
    install_display_replies(env, camera.discovery);
    if std::env::var_os("PENGUDROID_DUMP_IME_AIDL").is_some() {
        dump_ime_aidl(env);
    }
    install_window_replies(env);
    // `MediaSessionManager` resolves the `media_session` binder through
    // `MediaFrameworkPlatformInitializer`, whose `MediaServiceManager` is
    // installed by `system_server` during boot. Without it, the constructor of
    // `MediaSession` NPEs and NewPipe's `PlayerService.onCreate` dies with
    // "Unable to create service ... on a null object reference".
    install_platform_service_managers(env);
    // `handleBindApplication` calls `Typeface.loadPreinstalledSystemFontMap()`
    // itself, and that now works: the shim rewrites `stat64`/`lstat64` too, so
    // `FontListParser` accepts the font files and the map is built from
    // fonts.xml. Seeding a hand-made map here would only shadow the real one.
    let Some(config) = new_configuration(env) else {
        eprintln!("apphost: cannot build Configuration");
        return false;
    };
    let Some((_, providers)) = new_instance(env, "java/util/ArrayList") else {
        eprintln!("apphost: cannot build provider list");
        return false;
    };
    install_provider_list(env, providers, app_info, spec, archive.as_ref());
    if std::env::var_os("PENGUDROID_PROBE_BIND_APPLICATION").is_some()
        && std::env::var_os("PENGUDROID_LAUNCH_ACTIVITY").is_none()
        && archive.is_some()
        && package_query::probe_archive(env, app_info, providers).is_none()
    {
        eprintln!("apphost: archive Binder round trip failed");
        return false;
    }
    // `LoadedApk` needs a CompatibilityInfo. There is no public constant or
    // constructor to build one in this release, so borrow the system's:
    // `ActivityThread.currentActivityThread().getSystemContext()` exposes the
    // resources-backed instance via `Resources`.
    let compat = system_compat_info(env);

    let process_name = env.new_string(spec.process_name);

    let mut set_obj =
        |field: &str, sig: &str, value: JObject| match env.field_id(bind_class, field, sig) {
            Some(id) => env.set_object_field(data, id, value),
            None => eprintln!("apphost: AppBindData has no field {field}"),
        };
    set_obj("processName", "Ljava/lang/String;", process_name);
    set_obj("appInfo", "Landroid/content/pm/ApplicationInfo;", app_info);
    set_obj("config", "Landroid/content/res/Configuration;", config);
    set_obj("providers", "Ljava/util/List;", providers);
    if let Some(compat) = compat {
        set_obj(
            "compatInfo",
            "Landroid/content/res/CompatibilityInfo;",
            compat,
        );
    } else {
        eprintln!("apphost: no CompatibilityInfo available (compatInfo stays null)");
    }

    let mut set_bool = |field: &str, value: bool| {
        if let Some(id) = env.field_id(bind_class, field, "Z") {
            env.set_boolean_field(data, id, value);
        }
    };
    set_bool("restrictedBackupMode", false);
    set_bool("persistent", false);
    set_bool("trackAllocation", false);
    set_bool("enableBinderTracking", false);

    if let Some(id) = env.field_id(bind_class, "debugMode", "I") {
        env.set_int_field(data, id, 0);
    }
    // Respect the image's default compat policy for this APK, rather than
    // implicitly enabling all optional platform changes with an empty list.
    let disabled = match std::env::var_os("PENGUDROID_ROOT") {
        Some(root) => match crate::compat::disabled_changes(
            std::path::Path::new(&root),
            spec.target_sdk.max(0) as u32,
        ) {
            Ok(changes) => changes,
            Err(e) => {
                eprintln!("apphost: platform compat policy: {e}");
                return false;
            }
        },
        None => Vec::new(),
    };
    if let Some(id) = env.field_id(bind_class, "disabledCompatChanges", "[J") {
        let Some(array) = env.new_long_array(disabled.len() as i32) else {
            return false;
        };
        if !env.set_long_array_region(array, &disabled) {
            return false;
        }
        env.set_object_field(data, id, array);
    }
    println!(
        "compat: {} changes disabled for APK targetSdk {}",
        disabled.len(),
        spec.target_sdk
    );

    let Some(thread_class) = env.find_class("android/app/ActivityThread") else {
        return false;
    };
    // ApplicationThread.bindApplication normally queues setCoreSettings
    // before BIND_APPLICATION. The hosted bind does not receive that IPC.
    ensure_core_settings(env, thread_class, thread);
    crate::launcher::report_launch_stage("21/25 CREATING APK CLASS LOADER...");
    // Create the `LoadedApk` and give it a working class loader *before* the
    // bind: `handleBindApplication` instantiates the Application through it, so
    // the app's own class has to be reachable by then. `getPackageInfoNoCheck`
    // caches the instance in `ActivityThread.mPackages`, and the bind reuses it
    // (the app uid is in user 0, so the cache is not skipped).
    let qt_host = std::env::var_os("PENGUDROID_QT_HOST").is_some();
    let mut attachments_installed = false;
    let mut accounts_installed = false;
    if let Some(compat) = compat {
        if let Some(get_info) = env.method_id(
            thread_class,
            "getPackageInfoNoCheck",
            "(Landroid/content/pm/ApplicationInfo;Landroid/content/res/CompatibilityInfo;)Landroid/app/LoadedApk;",
        ) {
            match env.call_object(thread, get_info, &[JValue { l: app_info }, JValue { l: compat }]) {
                Some(apk) if !apk.is_null() => {
                    // A stored, aligned split APK needs no unpacked DEX cache.
                    // Its classes must still be visible to the app loader when
                    // the system class path no longer contains the APKs.
                    let split_path = (!spec.splits.is_empty()).then(|| {
                        std::iter::once(spec.apk)
                            .chain(spec.splits.iter().map(|p| p.as_path()))
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join(":")
                    });
                    if !install_class_loader_on(
                        env,
                        apk,
                        spec.apk,
                        spec.native_lib_dir,
                        spec.package,
                        spec.version_name,
                        crate::apk::runtime_dex_class_path().or(split_path.as_deref()),
                        ApkLoaderParent::System { factory: spec.app_component_factory },
                    ) {
                        return false;
                    }
                    accounts_installed =
                        authenticator_types::install(env, thread, Some(apk), spec).is_some();
                    if qt_host {
                        // Apps can prefetch and cache MediaStore results from
                        // Application.onCreate, before the first activity.
                        attachments_installed = attachment_provider::install(
                            env, thread, Some(apk), app_info, spec.package, spec.data_dir,
                        );
                    }
                }
                Some(_) => eprintln!("apphost: getPackageInfoNoCheck returned null"),
                None => eprintln!("apphost: getPackageInfoNoCheck threw"),
            }
        }
    }
    if !configure_protolog(env) {
        eprintln!("apphost: warning: could not select logcat-only ProtoLog");
    }
    if install_android_keystore_provider(env).is_some() {
        println!("apphost: AndroidKeyStoreProvider installed (Zygote JCA warmup equivalent)");
    } else {
        eprintln!("apphost: warning: AndroidKeyStoreProvider installation unavailable");
    }
    if std::env::var_os("PENGUDROID_TEST_KEYSTORE").is_some() {
        if run_android_keystore_smoke(env).is_some() {
            println!("keystore-smoke: AndroidKeyStore AES-GCM generate/get/encrypt/decrypt/delete passed");
        } else {
            eprintln!("keystore-smoke: FAILED");
        }
    }
    crate::launcher::report_launch_stage("22/25 BINDING APPLICATION AND PROVIDERS...");
    println!(
        "apphost: dispatching BIND_APPLICATION for {} (Application={}, providers={})",
        spec.package,
        spec.app_class.unwrap_or("android.app.Application"),
        spec.providers.len()
    );
    let system_webview = crate::qt_transport::ART_WEBVIEW.lock().unwrap().take();
    let wants_webview = system_webview.is_none()
        && std::env::var_os("PENGUDROID_WEBVIEW").is_some_and(|value| value != "0");
    if let Some(fd) = system_webview {
        if webview::install_aurora(env, fd).is_none() {
            eprintln!("webview: Aurora provider installation failed");
            return false;
        }
        WEBVIEW_PROVIDER_READY.store(true, std::sync::atomic::Ordering::Release);
    }
    let navigation_probe = webview::take_navigation_probe();
    let lazy_webview = wants_webview && navigation_probe.is_none() && webview::arm_lazy(env, thread, spec);
    let mut webview_job = (wants_webview && !lazy_webview)
        .then(|| webview::ArchiveJob::start(env, thread))
        .flatten();
    report_runtime_environment(env);
    crate::bind_trace::report_providers(env, thread, data, providers, "before");
    let bind_started = std::time::Instant::now();
    let bind_trace = crate::bind_trace::BindTrace::start(env, bind_started, spec.providers);
    let bind = {
        let _span = crate::launcher::launch_span("android.handle_bind_application");
        crate::main_dispatch::bind_application(env, thread, data)
    };
    if let Some(trace) = bind_trace {
        trace.finish();
    }
    if let Err(error) = bind {
        eprintln!("apphost: BIND_APPLICATION dispatch failed: {error}");
        false
    } else {
        println!(
            "apphost: handleBindApplication returned normally in {} ms (main Handler)",
            bind_started.elapsed().as_millis()
        );
        crate::bind_trace::report_providers(env, thread, data, providers, "after");
        if !accounts_installed && authenticator_types::install(env, thread, None, spec).is_none() {
            eprintln!("apphost: local AccountManager unavailable");
        }
        #[cfg(any(target_arch = "aarch64", test))]
        yandex_taxi_test::after_bind(env, spec.package, spec.app_class);
        if qt_host && !attachments_installed {
            attachment_provider::install(env, thread, None, app_info, spec.package, spec.data_dir);
        }
        if wants_webview && !lazy_webview {
            let ready = webview::prepare(env, spec, webview_job.as_mut()).is_some();
            WEBVIEW_PROVIDER_READY.store(ready, std::sync::atomic::Ordering::Release);
            if !ready {
                eprintln!("webview: experimental provider setup failed");
            }
        }
        if let Some(nonce) = navigation_probe {
            if webview::observe_navigation(env, &nonce).is_none() {
                eprintln!("web-compare: unavailable");
            }
        }
        if let Some(compat) = compat {
            report_include_code(env, thread, app_info, compat, data);
        }
        if let Ok(name) = std::env::var("PENGUDROID_PROBE_APP_CLASS") {
            probe_app_class(env, data, &name);
        }
        report_display_metrics(env);
        fix_app_configuration(env, data);
        report_application(env, thread);
        crate::psb_compat::diagnose(env, thread, spec.package);
        if let Ok(name) = std::env::var("PENGUDROID_LOAD_LIB") {
            probe_load_library(env, &name);
        }
        if std::env::var_os("PENGUDROID_PROBE_MEDIA").is_some() {
            probe_media_codecs(env);
        }
        if std::env::var_os("PENGUDROID_PROBE_AUDIO").is_some() {
            probe_audio_track(env);
        }
        if std::env::var_os("PENGUDROID_TEXTURE_VIEW").is_some() {
            enable_texture_view(env, thread, spec.package);
        }
        if let Ok(name) = std::env::var("PENGUDROID_LAUNCH_ACTIVITY") {
            if let Err(error) = crate::main_dispatch::before_activity(env, thread) {
                eprintln!("apphost: main dispatch failed after application bind: {error}");
                return false;
            }
            println!("apphost: reached initial Activity on the main queue");
            if !launch_activity(env, thread, data, spec, &name) {
                eprintln!("apphost: initial Activity launch failed: {name}");
                return false;
            }
        }
        true
    }
}

/// Print the state of every `SurfaceView` in the window hierarchy.
///
/// `SurfaceView` only creates its `SurfaceControl`/`BLASTBufferQueue` once it has
/// a frame and a `ViewRootImpl`, and it bails silently otherwise. These are the
/// fields that decide it, so printing them says exactly which precondition is
/// missing instead of guessing from the absence of a log line.
fn surface_video_dimensions(env: &JniEnv, view: JObject) -> (i32, i32) {
    let configured = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.trim().parse::<i32>().ok())
            .filter(|v| *v > 0)
    };
    if let (Some(w), Some(h)) = (
        configured("PENGUDROID_VIDEO_W"),
        configured("PENGUDROID_VIDEO_H"),
    ) {
        return (w, h);
    }

    // The root frame is refreshed by relayout/dispatchResized. Use it to adapt
    // the forced 16:9 video frame when Android rotates the window. During early
    // startup this can still be 0x0, so retain the documented portrait default.
    let root_size = (|| -> Option<(i32, i32)> {
        let view_class = env.find_class("android/view/View")?;
        let get_root = env.method_id(
            view_class,
            "getViewRootImpl",
            "()Landroid/view/ViewRootImpl;",
        )?;
        let root = env.call_object(view, get_root, &[])?;
        if root.is_null() {
            return None;
        }
        let class = env.find_class("android/view/ViewRootImpl")?;
        let width = env
            .field_id(class, "mWidth", "I")
            .map(|f| env.int_field(root, f))?;
        let height = env
            .field_id(class, "mHeight", "I")
            .map(|f| env.int_field(root, f))?;
        (width > 0 && height > 0).then_some((width, height))
    })();
    let (container_w, container_h) = root_size.unwrap_or(surface_size());
    let (mut w, mut h) = if container_w.saturating_mul(9) > container_h.saturating_mul(16) {
        (container_h.saturating_mul(16) / 9, container_h)
    } else {
        (container_w, container_w.saturating_mul(9) / 16)
    };
    if let Some(configured_w) = configured("PENGUDROID_VIDEO_W") {
        w = configured_w;
    }
    if let Some(configured_h) = configured("PENGUDROID_VIDEO_H") {
        h = configured_h;
    }
    (w.max(1), h.max(1))
}

/// Milliseconds on `CLOCK_MONOTONIC`, the same clock the binder trace stamps its
/// lines with. Probe output and relayout traces come from one process, so this
/// is what makes "which came first" answerable from a log.
fn monotonic_ms() -> u128 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid `timespec`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u128 * 1000 + ts.tv_nsec as u128 / 1_000_000
}

/// Print the fields of a `SurfaceView` that decide whether the video layer
/// exists at all.
///
/// `SurfaceView` only creates its `BLASTBufferQueue` once it has a frame
/// (`mHaveFrame`), is visible, and its `ViewRootImpl` has a valid surface; it
/// bails silently otherwise, so these fields are the only way to tell *which*
/// precondition is missing.
fn dump_surface_fields(env: &JniEnv, view: JObject, class: JClass) {
    if class.is_null() {
        return;
    }
    for (field, sig) in [
        ("mHaveFrame", "Z"),
        ("mSurfaceControl", "Landroid/view/SurfaceControl;"),
        ("mBlastBufferQueue", "Landroid/graphics/BLASTBufferQueue;"),
        ("mSurface", "Landroid/view/Surface;"),
        ("mSurfaceCreated", "Z"),
        ("mVisible", "Z"),
        ("mRequestedVisible", "Z"),
        ("mSurfaceWidth", "I"),
        ("mSurfaceHeight", "I"),
        ("mFormat", "I"),
    ] {
        let Some(id) = env.field_id(class, field, sig) else {
            continue;
        };
        let value = match sig {
            "Z" => format!("{}", env.boolean_field(view, id)),
            "I" => format!("{}", env.int_field(view, id)),
            _ => {
                let o = env.object_field(view, id);
                if o.is_null() {
                    "null".to_string()
                } else if field == "mSurface" {
                    // The native pointer is the only thing that says *which*
                    // surface the app will hand the decoder.
                    let native = env
                        .find_class("android/view/Surface")
                        .and_then(|c| env.field_id(c, "mNativeObject", "J"))
                        .map(|f| env.long_field(o, f))
                        .unwrap_or(-1);
                    format!("set (native={native:#x})")
                } else {
                    "set".to_string()
                }
            }
        };
        println!("views:   {field} = {value}");
    }
    let w = env
        .method_id(class, "getWidth", "()I")
        .and_then(|m| env.call_int(view, m, &[]))
        .unwrap_or(-1);
    let h = env
        .method_id(class, "getHeight", "()I")
        .and_then(|m| env.call_int(view, m, &[]))
        .unwrap_or(-1);
    println!("views:   size = {w}x{h}");
}

/// Print the `SurfaceView` fields that decide whether the video layer exists,
/// once per call.
///
/// `PENGUDROID_TRACE_SURFACE=1` calls this every couple of seconds: the
/// interesting question is *when* `mSurface` becomes valid, and that is only
/// visible as a timeline (a single dump at the end cannot tell "the decoder got
/// a stale surface" from "the decoder got ours").
fn trace_surface_views(env: &JniEnv) {
    let Some(wmg_class) = env.find_class("android/view/WindowManagerGlobal") else {
        return;
    };
    let Some(get_instance) = env.static_method_id(
        wmg_class,
        "getInstance",
        "()Landroid/view/WindowManagerGlobal;",
    ) else {
        return;
    };
    let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
        return;
    };
    let Some(roots_field) = env.field_id(wmg_class, "mViews", "Ljava/util/ArrayList;") else {
        return;
    };
    let roots = env.object_field(wmg, roots_field);
    if roots.is_null() {
        return;
    }
    let Some(list_class) = env.find_class("java/util/ArrayList") else {
        return;
    };
    let (Some(size_m), Some(get_m)) = (
        env.method_id(list_class, "size", "()I"),
        env.method_id(list_class, "get", "(I)Ljava/lang/Object;"),
    ) else {
        return;
    };
    let Some(view_class) = env.find_class("android/view/View") else {
        return;
    };
    let Some(get_class) = env.method_id(view_class, "getClass", "()Ljava/lang/Class;") else {
        return;
    };
    let Some(class_class) = env.find_class("java/lang/Class") else {
        return;
    };
    let Some(get_name) = env.method_id(class_class, "getName", "()Ljava/lang/String;") else {
        return;
    };

    fn walk(env: &JniEnv, view: JObject, depth: usize, get_class: JMethodId, get_name: JMethodId) {
        if view.is_null() || depth > 24 {
            return;
        }
        let class = env
            .call_object(view, get_class, &[])
            .unwrap_or(std::ptr::null_mut());
        if class.is_null() {
            return;
        }
        let name = env
            .call_object(class, get_name, &[])
            .and_then(|s| env.get_string(s))
            .unwrap_or_default();
        if name.contains("SurfaceView") {
            let native_of = |field: &str| -> i64 {
                let Some(id) = env.field_id(class, field, "Landroid/view/Surface;") else {
                    return -1;
                };
                let obj = env.object_field(view, id);
                if obj.is_null() {
                    return 0;
                }
                let Some(sc) = env.find_class("android/view/Surface") else {
                    return -2;
                };
                let Some(f) = env.field_id(sc, "mNativeObject", "J") else {
                    return -3;
                };
                env.long_field(obj, f)
            };
            let queue = env
                .field_id(
                    class,
                    "mBlastBufferQueue",
                    "Landroid/graphics/BLASTBufferQueue;",
                )
                .map(|id| env.object_field(view, id))
                .unwrap_or(std::ptr::null_mut());
            let queue_native = if queue.is_null() {
                0
            } else {
                env.find_class("android/graphics/BLASTBufferQueue")
                    .and_then(|c| env.field_id(c, "mNativeObject", "J"))
                    .map(|f| env.long_field(queue, f))
                    .unwrap_or(-1)
            };
            let have_frame = env
                .field_id(class, "mHaveFrame", "Z")
                .map(|f| env.boolean_field(view, f))
                .unwrap_or(false);
            let w = env
                .method_id(class, "getWidth", "()I")
                .and_then(|m| env.call_int(view, m, &[]))
                .unwrap_or(-1);
            let h = env
                .method_id(class, "getHeight", "()I")
                .and_then(|m| env.call_int(view, m, &[]))
                .unwrap_or(-1);
            println!(
                "surface-trace: {name} {w}x{h} haveFrame={have_frame} surface={:#x} queue={queue_native:#x}",
                native_of("mSurface") as usize
            );
        }
        // `getChildCount` must not be looked up on the object's own class: a
        // `SurfaceView` is not a `ViewGroup`, and the failed lookup leaves a
        // pending `NoSuchMethodError` behind, after which every JNI call on this
        // thread silently returns null. `Class.isInstance` is the safe test.
        let Some(view_group) = env.find_class("android/view/ViewGroup") else {
            return;
        };
        let is_group = env
            .find_class("java/lang/Class")
            .and_then(|c| env.method_id(c, "isInstance", "(Ljava/lang/Object;)Z"))
            .map(|m| env.call_boolean(view_group, m, &[JValue { l: view }]) == Some(true))
            .unwrap_or(false);
        if !is_group {
            return;
        }
        let (Some(count_m), Some(get_child)) = (
            env.method_id(view_group, "getChildCount", "()I"),
            env.method_id(view_group, "getChildAt", "(I)Landroid/view/View;"),
        ) else {
            return;
        };
        let count = env.call_int(view, count_m, &[]).unwrap_or(0);
        for i in 0..count {
            if let Some(child) = env.call_object(view, get_child, &[JValue { i }]) {
                walk(env, child, depth + 1, get_class, get_name);
            }
        }
    }

    let root_count = env.call_int(roots, size_m, &[]).unwrap_or(0);
    for i in 0..root_count {
        env.describe_exception();
        if let Some(root) = env.call_object(roots, get_m, &[JValue { i }]) {
            walk(env, root, 0, get_class, get_name);
        }
    }
}

// This is recovery for a collapsed view, not a way to choose the size of a
// live producer. In particular a Qt SurfaceView is not necessarily video.
fn should_recover_surface_view(
    view_size: (i32, i32),
    requested_size: (i32, i32),
    has_frame: bool,
    visible: bool,
) -> bool {
    visible && !has_frame
        && (view_size.0 <= 0 || view_size.1 <= 0)
        && requested_size.0 <= 0 && requested_size.1 <= 0
}

fn report_surface_views(env: &JniEnv, verbose: bool) {
    let Some(wmg_class) = env.find_class("android/view/WindowManagerGlobal") else {
        return;
    };
    let Some(get_instance) = env.static_method_id(
        wmg_class,
        "getInstance",
        "()Landroid/view/WindowManagerGlobal;",
    ) else {
        return;
    };
    let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
        return;
    };
    let Some(roots_field) = env.field_id(wmg_class, "mViews", "Ljava/util/ArrayList;") else {
        return;
    };
    let roots = env.object_field(wmg, roots_field);
    if roots.is_null() {
        return;
    }
    let Some(list_class) = env.find_class("java/util/ArrayList") else {
        return;
    };
    let (Some(size_m), Some(get_m)) = (
        env.method_id(list_class, "size", "()I"),
        env.method_id(list_class, "get", "(I)Ljava/lang/Object;"),
    ) else {
        return;
    };
    let Some(view_class) = env.find_class("android/view/View") else {
        return;
    };
    let Some(get_class) = env.method_id(view_class, "getClass", "()Ljava/lang/Class;") else {
        return;
    };
    let Some(class_class) = env.find_class("java/lang/Class") else {
        return;
    };
    let Some(get_name) = env.method_id(class_class, "getName", "()Ljava/lang/String;") else {
        return;
    };
    let Some(is_instance) = env.method_id(class_class, "isInstance", "(Ljava/lang/Object;)Z")
    else {
        return;
    };
    let Some(view_group) = env.find_class("android/view/ViewGroup") else {
        return;
    };
    let (Some(child_count), Some(get_child)) = (
        env.method_id(view_group, "getChildCount", "()I"),
        env.method_id(view_group, "getChildAt", "(I)Landroid/view/View;"),
    ) else {
        return;
    };

    // Depth-first walk; the player's SurfaceView is a few levels down.
    fn walk(
        env: &JniEnv,
        view: JObject,
        depth: usize,
        get_class: JMethodId,
        get_name: JMethodId,
        child_count: JMethodId,
        get_child: JMethodId,
        is_instance: JMethodId,
        view_group: JObject,
        done: &mut bool,
        verbose: bool,
    ) {
        if *done || view.is_null() || depth > 24 {
            return;
        }
        // A failed reflective lookup leaves an exception pending, and every JNI
        // call after that silently returns null — which is exactly how the walk
        // "stopped" at the first `ViewStub` (measured: the tree dump ended there
        // and the `SurfaceView` was never reached, so the forced layout never
        // ran).
        env.describe_exception();
        let name = env
            .call_object(view, get_class, &[])
            .and_then(|c| env.call_object(c, get_name, &[]))
            .and_then(|s| env.get_string(s))
            .unwrap_or_default();
        // The object's own `Class` is a valid `jclass`, so no class lookup is
        // needed (and `FindClass` would not see app classes anyway).
        let class = env
            .call_object(view, get_class, &[])
            .unwrap_or(std::ptr::null_mut());
        if verbose {
            println!("views: {:width$}{name}", "", width = depth * 2);
        }
        // Print a `TextView`'s text. A view tree only says *which* screen is
        // up; its text is what says *why* (an error dialog's message, the
        // player's state line). Without it a failure is just "a dialog".
        if !class.is_null() {
            if let Some(text_view) = env.find_class("android/widget/TextView") {
                let is_text_view = env
                    .find_class("java/lang/Class")
                    .and_then(|c| env.method_id(c, "isInstance", "(Ljava/lang/Object;)Z"))
                    .map(|m| env.call_boolean(text_view, m, &[JValue { l: view }]) == Some(true))
                    .unwrap_or(false);
                if is_text_view {
                    let text = env
                        .method_id(class, "getText", "()Ljava/lang/CharSequence;")
                        .and_then(|m| env.call_object(view, m, &[]))
                        .filter(|t| !t.is_null())
                        .and_then(|t| {
                            let tc = env.call_object(t, get_class, &[])?;
                            let to_string =
                                env.method_id(tc, "toString", "()Ljava/lang/String;")?;
                            env.call_object(t, to_string, &[])
                                .and_then(|s| env.get_string(s))
                        })
                        .unwrap_or_default();
                    let text = text.replace('\n', " ");
                    let text = text.trim();
                    if !text.is_empty() {
                        let shown: String = text.chars().take(160).collect();
                        println!("views: {:width$}text: {shown}", "", width = (depth + 1) * 2);
                    }
                }
            }
        }
        // Where the view actually sits. This matters twice: a synthetic tap is
        // a guess without it (the dialog window is real but its content is drawn
        // from an offset, so display coordinates and window coordinates are not
        // the same thing), and a `SurfaceView` that measures 0 is only
        // explainable by looking at its parents.
        {
            let view_class = env
                .find_class("android/view/View")
                .unwrap_or(std::ptr::null_mut());
            let read = |method: &str, sig: &str| -> i32 {
                if view_class.is_null() {
                    return -1;
                }
                env.method_id(view_class, method, sig)
                    .and_then(|m| env.call_int(view, m, &[]))
                    .unwrap_or(-1)
            };
            let indent = (depth + 1) * 2;
            // The view id names the widget (`exo_content_frame`, `exo_shutter`,
            // `player_view`, ...) which is the difference between "a container
            // that is legitimately empty" and "the video surface's parent".
            let id = read("getId", "()I");
            let mut id_name = String::new();
            if id > 0 {
                let resources = env
                    .method_id(
                        view_class,
                        "getResources",
                        "()Landroid/content/res/Resources;",
                    )
                    .and_then(|m| env.call_object(view, m, &[]))
                    .filter(|r| !r.is_null());
                if let (Some(resources), Some(res_class)) =
                    (resources, env.find_class("android/content/res/Resources"))
                {
                    if let Some(name) = env
                        .method_id(res_class, "getResourceName", "(I)Ljava/lang/String;")
                        .and_then(|m| env.call_object(resources, m, &[JValue { i: id }]))
                        .and_then(|s| env.get_string(s))
                    {
                        id_name = format!(" ({name})");
                    }
                    // An unknown id throws `NotFoundException`; leaving it
                    // pending would make every later JNI call on this thread
                    // return null.
                    env.describe_exception();
                }
            }
            // The declared layout size explains a 0×0 measurement: a
            // `wrap_content` parent with a 0×0 child collapses, and no amount of
            // forcing the child's requested size helps until the container is
            // given a size. `-1` is MATCH_PARENT, `-2` WRAP_CONTENT.
            let lp = env
                .method_id(
                    view_class,
                    "getLayoutParams",
                    "()Landroid/view/ViewGroup$LayoutParams;",
                )
                .and_then(|m| env.call_object(view, m, &[]))
                .filter(|o| !o.is_null());
            let (mut lp_w, mut lp_h) = (-999, -999);
            if let Some(lp) = lp {
                if let Some(lp_class) = env.find_class("android/view/ViewGroup$LayoutParams") {
                    if let Some(f) = env.field_id(lp_class, "width", "I") {
                        lp_w = env.int_field(lp, f);
                    }
                    if let Some(f) = env.field_id(lp_class, "height", "I") {
                        lp_h = env.int_field(lp, f);
                    }
                }
            }
            println!(
                "views: {:indent$}bounds [{},{}] {}x{} vis={} lp={}x{}{}",
                "",
                read("getLeft", "()I"),
                read("getTop", "()I"),
                read("getWidth", "()I"),
                read("getHeight", "()I"),
                read("getVisibility", "()I"),
                lp_w,
                lp_h,
                if id > 0 {
                    format!(" id={id:#x}{id_name}")
                } else {
                    String::new()
                },
            );
            if std::env::var_os("PENGUDROID_TRACE_VIEW_RENDER_STATE").is_some()
                || id_name.contains("oneme_bottom_sheet_popup")
                || id_name.contains("oneme_country_container")
            {
                let read_float = |method: &str| -> f32 {
                    let Some(method) = env.method_id(view_class, method, "()F") else {
                        return -1.0;
                    };
                    env.call_float(view, method, &[]).unwrap_or(-1.0)
                };
                println!(
                    "views: {:indent$}translationY={} alpha={} scaleY={}",
                    "",
                    read_float("getTranslationY"),
                    read_float("getAlpha"),
                    read_float("getScaleY"),
                );
            }
        }
        if !class.is_null() && env.find_class("android/view/SurfaceView")
            .is_some_and(|surface_view| env.is_instance_of(view, surface_view))
        {
            // Never mutate a valid producer, an app-specified fixed size, or
            // a TextureView (which is drawn inside Android's owning window).
            // In 2GIS this fallback was overwriting a 1080x2460 Qt SurfaceView
            // with a 1080x607 video buffer after an unrelated window resize.
            let recover = (|| {
                let read = |method| env.call_int(view, env.method_id(class, method, "()I")?, &[]);
                let requested_w = env.field_id(class, "mRequestedWidth", "I")?;
                let requested_h = env.field_id(class, "mRequestedHeight", "I")?;
                let requested_size = (env.int_field(view, requested_w), env.int_field(view, requested_h));
                let have_frame = env.field_id(class, "mHaveFrame", "Z")?;
                should_recover_surface_view(
                    (read("getWidth")?, read("getHeight")?),
                    requested_size,
                    env.boolean_field(view, have_frame),
                    read("getVisibility")? == 0,
                ).then_some((requested_w, requested_h))
            });
            if let Some((requested_w, requested_h)) =
                (std::env::var_os("PENGUDROID_NO_FORCE_SURFACE").is_none()).then(recover).flatten()
            {
                // `PENGUDROID_SURFACE_W`/`_H` are the *window* size (the CLI
                // exports them for the guest), so the video layer needs its own
                // pair.
                // Derive a 16:9 fit from the current root frame so the forced
                // SurfaceView size follows orientation relayout. Explicit video
                // dimensions remain available for controlled runs.
                let (w, h) = surface_video_dimensions(env, view);
                // `SurfaceView.onMeasure` prefers `mRequestedWidth`/`Height`
                // over the parent's spec, so writing those two fields is enough
                // to make the view measure non-zero. They are written directly
                // rather than through `SurfaceHolder.setFixedSize`, because that
                // calls `requestLayout()`, which throws
                // `CalledFromWrongThreadException` from this thread.
                env.set_int_field(view, requested_w, w);
                env.set_int_field(view, requested_h, h);
                // Ask for a real traversal instead of laying the view out here.
                // `View.layout()` does not check the thread, but calling it from
                // this thread races the main thread's own traversal and was
                // measured to SIGSEGV inside the walk (`art: helper killed by
                // signal 11`). `mLayoutRequested` is what
                // `ViewRootImpl.requestLayout()` sets before scheduling, and
                // `scheduleTraversals()` does not check the thread.
                let scheduled = env
                    .method_id(class, "getViewRootImpl", "()Landroid/view/ViewRootImpl;")
                    .and_then(|m| env.call_object(view, m, &[]))
                    .filter(|vri| !vri.is_null())
                    .and_then(|vri| {
                        let vri_class = env.find_class("android/view/ViewRootImpl")?;
                        // The window this `SurfaceView` lives in reports
                        // `mWidth = 0` (measured), so `performMeasure` would
                        // build a 0-wide spec and every view would measure to
                        // nothing. `mWidth`/`mHeight` are what
                        // `getRootMeasureSpec` uses, so writing them is what
                        // makes the whole tree lay out at the window size.
                        let (ww, wh) = (
                            env.field_id(vri_class, "mWidth", "I")
                                .map(|f| env.int_field(vri, f))
                                .unwrap_or(0),
                            env.field_id(vri_class, "mHeight", "I")
                                .map(|f| env.int_field(vri, f))
                                .unwrap_or(0),
                        );
                        if ww <= 0 || wh <= 0 {
                            if let Some(f) = env.field_id(vri_class, "mWidth", "I") {
                                env.set_int_field(vri, f, surface_w());
                            }
                            if let Some(f) = env.field_id(vri_class, "mHeight", "I") {
                                env.set_int_field(vri, f, surface_h());
                            }
                            // Do not write the root's Rect from this worker:
                            // the main thread owns layout and may be reading it.
                            // Frame changes belong in the window-manager reply.
                            println!("views:   ViewRootImpl.mWidth {ww} -> {}", surface_w());
                        }
                        // `layoutRequested` is `mLayoutRequested && (!mStopped ||
                        // mReportNextDraw)`, so a stopped window silently drops
                        // the request.
                        if let Some(f) = env.field_id(vri_class, "mStopped", "Z") {
                            env.set_boolean_field(vri, f, false);
                        }
                        if let Some(f) = env.field_id(vri_class, "mAppVisible", "Z") {
                            env.set_boolean_field(vri, f, true);
                        }
                        if let Some(f) = env.field_id(vri_class, "mLayoutRequested", "Z") {
                            env.set_boolean_field(vri, f, true);
                        }
                        // `relayoutWindow` compares the frames it computed
                        // locally against `mLastLayoutFrame` and takes the
                        // *asynchronous* path when they are equal — one-way, so
                        // the window manager has to call back `IWindow.resized`.
                        // Making the remembered frame differ forces the
                        // synchronous `relayout` on the next traversal, whose
                        // reply this broker already answers correctly.
                        if let Some(f) =
                            env.field_id(vri_class, "mLastLayoutFrame", "Landroid/graphics/Rect;")
                        {
                            let rect = env.object_field(vri, f);
                            if !rect.is_null() {
                                if let Some(rect_class) = env.find_class("android/graphics/Rect") {
                                    if let Some(set) = env.method_id(rect_class, "set", "(IIII)V") {
                                        env.call_void(
                                            rect,
                                            set,
                                            &[
                                                JValue { i: -1 },
                                                JValue { i: -1 },
                                                JValue { i: 0 },
                                                JValue { i: 0 },
                                            ],
                                        );
                                    }
                                }
                            }
                        }
                        let m = env.method_id(vri_class, "scheduleTraversals", "()V")?;
                        env.call_void(vri, m, &[]).then_some(())
                    })
                    .is_some();
                // `performDraw` only dispatches the pre-draw listeners when the
                // dirty region is non-empty, and `SurfaceView`'s own pre-draw
                // listener is what sets `mHaveFrame` and calls
                // `updateSurface()` — on the main thread, which is what ExoPlayer
                // requires. `postInvalidate()` is the one invalidation entry
                // point that does not call `checkThread()`: it posts a message
                // to the main thread's handler instead.
                let invalidated = env
                    .method_id(class, "postInvalidate", "()V")
                    .map(|m| env.call_void(view, m, &[]))
                    .unwrap_or(false);
                if verbose {
                    println!(
                        "views:   requested {w}x{h} (traversal: {scheduled}, postInvalidate: {invalidated})"
                    );
                    dump_surface_fields(env, view, class);
                }
                // Stop here: the main thread is about to traverse. Walking
                // the tree concurrently with traversal crashed ART before.
                *done = true;
                return;
            }
            if verbose {
                dump_surface_fields(env, view, class);
            }
        }
        // `ViewGroup.getChildCount` must not be invoked on a plain `View`: JNI
        // does not check the receiver's class and ART faults on the mismatch.
        // Looking the method up on the object's own class avoided the fault but
        // left a pending `NoSuchMethodError` behind, which silently truncated
        // the walk at the first `ViewStub` — the `SurfaceView` was never
        // reached. `Class.isInstance` is the safe test and leaves no exception.
        if env.call_boolean(view_group, is_instance, &[JValue { l: view }]) != Some(true) {
            return;
        }
        let count = env.call_int(view, child_count, &[]).unwrap_or(0);
        for i in 0..count {
            if *done {
                return;
            }
            if verbose {
                println!("views: {:width$}child {i}/{count}", "", width = depth * 2);
            }
            if let Some(child) = env.call_object(view, get_child, &[JValue { i }]) {
                walk(
                    env,
                    child,
                    depth + 1,
                    get_class,
                    get_name,
                    child_count,
                    get_child,
                    is_instance,
                    view_group,
                    done,
                    verbose,
                );
            }
        }
    }

    let root_count = env.call_int(roots, size_m, &[]).unwrap_or(0);
    println!(
        "views: {root_count} window root(s) at +{} ms",
        monotonic_ms()
    );
    for i in 0..root_count {
        // A failed reflective lookup leaves an exception pending, and every JNI
        // call after that silently returns null — which is exactly how a walk
        // "stops" halfway through a tree.
        env.describe_exception();
        if let Some(root) = env.call_object(roots, get_m, &[JValue { i }]) {
            dump_root_state(env, root, i);
            let mut done = false;
            walk(
                env,
                root,
                0,
                get_class,
                get_name,
                child_count,
                get_child,
                is_instance,
                view_group,
                &mut done,
                verbose,
            );
            if done {
                break;
            }
        }
    }
}

/// Print the `ViewRootImpl` fields that decide whether a layout pass happens.
///
/// A `DecorView` that measures 0×0 means `performLayout` never ran (or ran with
/// `mWidth == 0`), and the reason is always one of these fields.
fn dump_root_state(env: &JniEnv, root: JObject, index: i32) {
    let Some(vri_class) = env.find_class("android/view/ViewRootImpl") else {
        return;
    };
    let Some(view_class) = env.find_class("android/view/View") else {
        return;
    };
    let Some(get_vri) = env.method_id(
        view_class,
        "getViewRootImpl",
        "()Landroid/view/ViewRootImpl;",
    ) else {
        return;
    };
    let Some(vri) = env.call_object(root, get_vri, &[]).filter(|v| !v.is_null()) else {
        println!("views: root {index} has no ViewRootImpl");
        return;
    };
    let mut parts = Vec::new();
    for (field, sig) in [
        ("mWidth", "I"),
        ("mHeight", "I"),
        // `mRelayoutSeq` is bumped every time `relayoutWindow` is about to run,
        // so a window whose frame stayed empty is either a window whose relayout
        // reply was not applied (`mRelayoutSeq > 0`) or one that never asked at
        // all (`== 0`). The other two decide whether a relayout is still due.
        ("mRelayoutSeq", "I"),
        ("mRelayoutRequested", "Z"),
        ("mForceNextWindowRelayout", "Z"),
        ("mAdded", "Z"),
        ("mStopped", "Z"),
        ("mAppVisible", "Z"),
        ("mLayoutRequested", "Z"),
        ("mFirst", "Z"),
        ("mTraversalScheduled", "Z"),
        ("mIsInTraversal", "Z"),
    ] {
        let Some(id) = env.field_id(vri_class, field, sig) else {
            continue;
        };
        let value = if sig == "Z" {
            format!("{}", env.boolean_field(vri, id))
        } else {
            format!("{}", env.int_field(vri, id))
        };
        parts.push(format!("{field}={value}"));
    }
    // Read the API-37 frame used by relayout, not a field from another release.
    if let Some(rect) = client_window_frame(env, vri_class, vri) {
        {
            if let Some(rect_class) = env.find_class("android/graphics/Rect") {
                let read = |name: &str| {
                    env.field_id(rect_class, name, "I")
                        .map(|f| env.int_field(rect, f))
                        .unwrap_or(-9999)
                };
                parts.push(format!(
                    "mClientWindowFrames.frame=({},{})-({},{})",
                    read("left"),
                    read("top"),
                    read("right"),
                    read("bottom")
                ));
            }
        }
    }
    println!("views: root {index} {}", parts.join(" "));
}

/// Tap the centre of the first `TextView` whose text contains `needle`.
///
/// Blind coordinates are fragile: a feed scrolls, rows move when more items load,
/// and a dialog can eat the first tap. Finding the view by its text and using its
/// *global* rectangle makes a navigation step deterministic — the "click item N"
/// problem stops depending on how many rows the server returned.
fn click_text(env: &JniEnv, needle: &str, press: impl FnOnce(f32, f32)) -> bool {
    let Some(wmg_class) = env.find_class("android/view/WindowManagerGlobal") else {
        return false;
    };
    let (Some(get_instance), Some(roots_field)) = (
        env.static_method_id(
            wmg_class,
            "getInstance",
            "()Landroid/view/WindowManagerGlobal;",
        ),
        env.field_id(wmg_class, "mViews", "Ljava/util/ArrayList;"),
    ) else {
        return false;
    };
    let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
        return false;
    };
    let roots = env.object_field(wmg, roots_field);
    if roots.is_null() {
        return false;
    }
    let Some(list_class) = env.find_class("java/util/ArrayList") else {
        return false;
    };
    let (Some(size_m), Some(get_m)) = (
        env.method_id(list_class, "size", "()I"),
        env.method_id(list_class, "get", "(I)Ljava/lang/Object;"),
    ) else {
        return false;
    };
    let Some(view_class) = env.find_class("android/view/View") else {
        return false;
    };
    let Some(get_class) = env.method_id(view_class, "getClass", "()Ljava/lang/Class;") else {
        return false;
    };
    let Some(class_class) = env.find_class("java/lang/Class") else {
        return false;
    };
    let (Some(get_name), Some(is_instance)) = (
        env.method_id(class_class, "getName", "()Ljava/lang/String;"),
        env.method_id(class_class, "isInstance", "(Ljava/lang/Object;)Z"),
    ) else {
        return false;
    };
    let Some(text_view) = env.find_class("android/widget/TextView") else {
        return false;
    };
    let Some(view_group) = env.find_class("android/view/ViewGroup") else {
        return false;
    };
    let (Some(get_text), Some(global_rect)) = (
        env.method_id(text_view, "getText", "()Ljava/lang/CharSequence;"),
        env.method_id(
            view_class,
            "getGlobalVisibleRect",
            "(Landroid/graphics/Rect;)Z",
        ),
    ) else {
        return false;
    };
    let Some(rect_class) = env.find_class("android/graphics/Rect") else {
        return false;
    };
    let Some(rect_ctor) = env.method_id(rect_class, "<init>", "()V") else {
        return false;
    };
    // Returns the global rect of the first matching `TextView`, or `None`.
    fn find(
        env: &JniEnv,
        view: JObject,
        needle: &str,
        depth: usize,
        text_view: JClass,
        view_group: JClass,
        view_class: JClass,
        get_class: JMethodId,
        get_name: JMethodId,
        is_instance: JMethodId,
        get_text: JMethodId,
        global_rect: JMethodId,
        rect_class: JClass,
        rect_ctor: JMethodId,
    ) -> Option<(i32, i32, i32, i32)> {
        if view.is_null() || depth > 24 {
            return None;
        }
        env.describe_exception();
        let class = env
            .call_object(view, get_class, &[])
            .unwrap_or(std::ptr::null_mut());
        if class.is_null() {
            return None;
        }
        if env.call_boolean(text_view, is_instance, &[JValue { l: view }]) == Some(true) {
            let text = env
                .call_object(view, get_text, &[])
                .filter(|t| !t.is_null())
                .and_then(|t| {
                    let tc = env.call_object(t, get_class, &[])?;
                    let to_string = env.method_id(tc, "toString", "()Ljava/lang/String;")?;
                    env.call_object(t, to_string, &[])
                        .and_then(|s| env.get_string(s))
                })
                .unwrap_or_default();
            if text.contains(needle) {
                // `getGlobalVisibleRect` clips to the visible part, which is
                // exactly what a tap can reach.
                if let Some(rect) = env.new_object(rect_class, rect_ctor, &[]) {
                    if env.call_boolean(view, global_rect, &[JValue { l: rect }]) == Some(true) {
                        let read = |name: &str| {
                            env.field_id(rect_class, name, "I")
                                .map(|f| env.int_field(rect, f))
                                .unwrap_or(0)
                        };
                        return Some((read("left"), read("top"), read("right"), read("bottom")));
                    }
                }
            }
        }
        if env.call_boolean(view_group, is_instance, &[JValue { l: view }]) != Some(true) {
            return None;
        }
        let (Some(count_m), Some(get_child)) = (
            env.method_id(view_group, "getChildCount", "()I"),
            env.method_id(view_group, "getChildAt", "(I)Landroid/view/View;"),
        ) else {
            return None;
        };
        let count = env.call_int(view, count_m, &[]).unwrap_or(0);
        for i in 0..count {
            if let Some(child) = env.call_object(view, get_child, &[JValue { i }]) {
                if let Some(found) = find(
                    env,
                    child,
                    needle,
                    depth + 1,
                    text_view,
                    view_group,
                    view_class,
                    get_class,
                    get_name,
                    is_instance,
                    get_text,
                    global_rect,
                    rect_class,
                    rect_ctor,
                ) {
                    return Some(found);
                }
            }
        }
        None
    }

    let count = env.call_int(roots, size_m, &[]).unwrap_or(0);
    for i in 0..count {
        let Some(root) = env.call_object(roots, get_m, &[JValue { i }]) else {
            continue;
        };
        if let Some((left, top, right, bottom)) = find(
            env,
            root,
            needle,
            0,
            text_view,
            view_group,
            view_class,
            get_class,
            get_name,
            is_instance,
            get_text,
            global_rect,
            rect_class,
            rect_ctor,
        ) {
            let x = (left + right) as f32 / 2.0;
            let y = (top + bottom) as f32 / 2.0;
            press(x, y);
            println!(
                "apphost: click-text {:?} at {x},{y} (rect {left},{top}-{right},{bottom})",
                needle
            );
            return true;
        }
    }
    false
}

/// `PENGUDROID_PUMP_RESIZED=1`: run the window-manager `resized` pump on its own
/// thread.
///
/// A separate thread keeps the pump running while the main thread is
/// inside a traversal it is waiting on.
/// How many times the `resized` pump nudges one window before giving up.
const MAX_NUDGES: u32 = 3;

fn spawn_resized_pump(env: &JniEnv) {
    let pump = std::env::var_os("PENGUDROID_PUMP_RESIZED").is_some();
    let follow = std::env::var_os("PENGUDROID_FOLLOW_RESIZE").is_some();
    if !pump && !follow {
        return;
    }
    let Some(vm) = env.get_java_vm() else { return };
    let vm_addr = vm as usize;
    std::thread::spawn(move || {
        let vm = vm_addr as *mut c_void;
        let Some(env) = attach_current_thread(vm) else {
            return;
        };
        let mut seen: std::collections::HashMap<usize, (i32, u32)> =
            std::collections::HashMap::new();
        let mut follow = FollowResize::new();
        loop {
            if pump {
                pump_resized(&env, &mut seen);
            }
            if follow_enabled() && !host_visibility::hidden() {
                follow.poll(&env);
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    });
}

fn follow_enabled() -> bool {
    std::env::var_os("PENGUDROID_FOLLOW_RESIZE").is_some()
}

/// `PENGUDROID_FOLLOW_RESIZE=1`: let the guest relayout when the window changes
/// size.
///
/// The compositor keeps the guest's own buffer and only scales it into the new
/// window, which is what keeps a resized game or video at its internal
/// resolution — but it also means nothing ever tells the guest that the window
/// moved. This asks the daemon what the surface is actually showing and, when
/// that differs from the geometry the session published, publishes the new one
/// and asks the window roots for a synchronous relayout: the reply then carries
/// frames of the new size, and a window that crosses 600 dp switches tablet
/// layouts (`Geometry::for_resize` keeps the density, so text does not rescale).
struct FollowResize {
    client: Option<crate::client::Client>,
    surface_id: Option<u32>,
    qt_viewport: rotation::Viewport,
    /// Last `display_width`/`display_height` published to the environment.
    applied: Option<(u32, u32)>,
    /// Consecutive failed polls, so a surface that goes away reports once and
    /// then every ten seconds instead of on every tick.
    failures: u32,
}

impl FollowResize {
    fn new() -> Self {
        FollowResize {
            client: None,
            surface_id: None,
            qt_viewport: rotation::Viewport::default(),
            applied: None,
            failures: 0,
        }
    }

    fn poll(&mut self, env: &JniEnv) {
        // The GL shim publishes this each time it creates a window. It is re-read
        // on every tick because an app replaces its window — a splash handing over
        // to the game — and the daemon keeps only the live one.
        // The last EGL window can be a map, popup or video. Only the
        // main Qt activity receives page geometry.
        let qt_viewport = std::env::var_os("PENGUDROID_QT_ROTATE").is_some();
        let keys: &[&str] = if qt_viewport {
            &["PENGUDROID_SURFACE_ID"]
        } else {
            &["PENGUDROID_LAST_SURFACE_ID", "PENGUDROID_SURFACE_ID"]
        };
        self.surface_id = keys.iter()
            .find_map(|key| std::env::var(key).ok().and_then(|v| v.parse().ok()));
        let Some(surface_id) = self.surface_id else {
            return;
        };
        if self.client.is_none() {
            self.client = crate::client::Client::connect()
                .and_then(|c| {
                    c.handshake(pengudroid_proto::Role::Cli)?;
                    Ok(c)
                })
                .ok();
            if self.client.is_none() {
                return;
            }
        }
        let sizes = match self.client.as_ref() {
            Some(client) => client.surface_geometry(surface_id),
            None => return,
        };
        let (_, _, display_w, display_h) = match sizes {
            Ok(Some(sizes)) => sizes,
            // Between two windows there is nothing to size against yet.
            Ok(None) => return,
            Err(e) => {
                // A daemon that went away must not wedge the pump: drop the
                // connection and try again on the next tick.
                self.failures += 1;
                if self.failures == 1 || self.failures % 40 == 0 {
                    println!(
                        "apphost: cannot read surface {surface_id} geometry via {}: {e}",
                        pengudroid_proto::default_socket_path().display()
                    );
                }
                self.client = None;
                return;
            }
        };
        self.failures = 0;
        if qt_viewport {
            if self.qt_viewport.changed(display_w, display_h) {
                rotation::request(display_w, display_h);
            }
            return;
        }
        if display_w == 0 || display_h == 0 || self.applied == Some((display_w, display_h)) {
            return;
        }
        self.applied = Some((display_w, display_h));
        let g = geometry().for_resize(display_w, display_h);
        for (key, value) in g.export() {
            std::env::set_var(key, value);
        }
        let Some(_frame) = env.local_frame(64) else { return };
        let roots = window_roots(env);
        let mut poked = 0;
        for root in &roots {
            if poke_relayout(env, *root) {
                poked += 1;
            }
        }
        println!(
            "apphost: window is now {display_w}x{display_h}; guest relayout at {}x{} px \
             ({}x{} dp{}), {poked} root(s) poked",
            g.width,
            g.height,
            g.width_dp(),
            g.height_dp(),
            if g.is_tablet() { ", tablet" } else { "" },
        );
    }
}

/// The `ViewRootImpl` of every window, in `WindowManagerGlobal.mViews` order.
fn window_roots(env: &JniEnv) -> Vec<JObject> {
    let mut roots = Vec::new();
    let Some(wmg_class) = env.find_class("android/view/WindowManagerGlobal") else {
        return roots;
    };
    let (Some(get_instance), Some(views_field)) = (
        env.static_method_id(
            wmg_class,
            "getInstance",
            "()Landroid/view/WindowManagerGlobal;",
        ),
        env.field_id(wmg_class, "mViews", "Ljava/util/ArrayList;"),
    ) else {
        return roots;
    };
    let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
        return roots;
    };
    let views = env.object_field(wmg, views_field);
    if views.is_null() {
        return roots;
    }
    let Some(list_class) = env.find_class("java/util/ArrayList") else {
        return roots;
    };
    let (Some(size_m), Some(get_m)) = (
        env.method_id(list_class, "size", "()I"),
        env.method_id(list_class, "get", "(I)Ljava/lang/Object;"),
    ) else {
        return roots;
    };
    let Some(view_class) = env.find_class("android/view/View") else {
        return roots;
    };
    let Some(get_root) = env.method_id(
        view_class,
        "getViewRootImpl",
        "()Landroid/view/ViewRootImpl;",
    ) else {
        return roots;
    };
    let count = env.call_int(views, size_m, &[]).unwrap_or(0);
    for index in 0..count {
        env.describe_exception();
        let Some(view) = env.call_object(views, get_m, &[JValue { i: index as i32 }]) else {
            continue;
        };
        if view.is_null() {
            continue;
        }
        let Some(root) = env.call_object(view, get_root, &[]) else {
            continue;
        };
        if !root.is_null() {
            roots.push(root);
        }
    }
    roots
}

/// Ask one window for a relayout whose frames come from the window manager.
fn poke_relayout(env: &JniEnv, root: JObject) -> bool {
    let Some(vri_class) = env.find_class("android/view/ViewRootImpl") else {
        return false;
    };
    // `relayoutAsync` is oneway, so the client keeps the frames it computed
    // from a stale `mMeasuredWidth`. `mForceNextWindowRelayout` makes
    // `performTraversals` call `IWindowSession.relayout`, whose reply the host
    // fills from the geometry above.
    if let Some(f) = env.field_id(vri_class, "mForceNextWindowRelayout", "Z") {
        env.set_boolean_field(root, f, true);
    }
    if let Some(f) = env.field_id(vri_class, "mLayoutRequested", "Z") {
        env.set_boolean_field(root, f, true);
    }
    env.method_id(vri_class, "scheduleTraversals", "()V")
        .map(|m| env.call_void(root, m, &[]))
        .unwrap_or(false)
}

/// `PENGUDROID_PUMP_RESIZED=1`: play the window manager's `IWindow.resized`.
///
/// Nudge a collapsed root into synchronous relayout. Frame data comes from the
/// hosted API-37 WindowRelayoutResult, not by writing a Rect on a worker thread.
///
/// Replaying the callback through the emulated binder does not work in this
/// tree (the app's `IWindow.Stub.onTransact` answers `UNKNOWN_TRANSACTION`), so
/// the host requests a traversal whenever `mRelayoutSeq` moves, allowing the
/// main thread to consume the synchronous reply. It does not call a private
/// `dispatchResized` overload or substitute a callback layout.
fn pump_resized(env: &JniEnv, seen: &mut std::collections::HashMap<usize, (i32, u32)>) {
    let Some(wmg_class) = env.find_class("android/view/WindowManagerGlobal") else {
        return;
    };
    let (Some(get_instance), Some(views_field)) = (
        env.static_method_id(
            wmg_class,
            "getInstance",
            "()Landroid/view/WindowManagerGlobal;",
        ),
        env.field_id(wmg_class, "mViews", "Ljava/util/ArrayList;"),
    ) else {
        return;
    };
    let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
        return;
    };
    let views = env.object_field(wmg, views_field);
    if views.is_null() {
        return;
    }
    let Some(list_class) = env.find_class("java/util/ArrayList") else {
        return;
    };
    let (Some(size_m), Some(get_m)) = (
        env.method_id(list_class, "size", "()I"),
        env.method_id(list_class, "get", "(I)Ljava/lang/Object;"),
    ) else {
        return;
    };
    let Some(view_class) = env.find_class("android/view/View") else {
        return;
    };
    let Some(get_root) = env.method_id(
        view_class,
        "getViewRootImpl",
        "()Landroid/view/ViewRootImpl;",
    ) else {
        return;
    };
    let Some(vri_class) = env.find_class("android/view/ViewRootImpl") else {
        return;
    };
    let Some(seq_field) = env.field_id(vri_class, "mRelayoutSeq", "I") else {
        return;
    };

    let count = env.call_int(views, size_m, &[]).unwrap_or(0);
    for index in 0..count {
        env.describe_exception();
        let Some(view) = env.call_object(views, get_m, &[JValue { i: index as i32 }]) else {
            continue;
        };
        if view.is_null() {
            continue;
        }
        let Some(root) = env.call_object(view, get_root, &[]) else {
            continue;
        };
        if root.is_null() {
            continue;
        }
        let seq = env.int_field(root, seq_field);
        // A nudge makes the client relayout, which bumps `mRelayoutSeq`, which
        // would nudge again — measured as an endless `dispatchResized` stream
        // every 250 ms. Cap it so a window that refuses to take the frame does
        // not spin forever.
        // `-1` so the first sight of a window always counts as a change.
        let (previous, nudges) = seen.get(&(index as usize)).copied().unwrap_or((-1, 0));
        if previous == seq || nudges >= MAX_NUDGES {
            continue;
        }
        seen.insert(index as usize, (seq, nudges + 1));
        // A window at width 0 is self-sustaining: `relayoutWindow` sends
        // `mMeasuredWidth` as the requested size, the local frames come back 0,
        // and the next measure is 0 again. Give the traversal the real size to
        // measure with, then hand it the frames the window manager would.
        if env
            .field_id(vri_class, "mWidth", "I")
            .map(|f| env.int_field(root, f))
            .unwrap_or(0)
            > 0
        {
            continue;
        }
        // Force the *synchronous* relayout path instead of writing frames.
        //
        // `relayoutAsync` (oneway) means the client keeps the frames it computed
        // locally, and those come from `mMeasuredWidth`, which is 0 once the
        // window has collapsed. `mForceNextWindowRelayout` makes
        // `performTraversals` call `IWindowSession.relayout` (code 5), whose
        // reply this host fills with the real 720x1280 frames — so the client
        // reads a correct frame without us touching any `Rect`.
        if let Some(f) = env.field_id(vri_class, "mForceNextWindowRelayout", "Z") {
            env.set_boolean_field(root, f, true);
        }
        if let Some(f) = env.field_id(vri_class, "mLayoutRequested", "Z") {
            env.set_boolean_field(root, f, true);
        }
        let ok = env
            .method_id(vri_class, "scheduleTraversals", "()V")
            .map(|m| env.call_void(root, m, &[]))
            .unwrap_or(false);

        println!(
            "apphost: nudge relayout root {index} seq={seq} ok={ok} at +{} ms",
            monotonic_ms()
        );
    }
}

/// `PENGUDROID_TRACE_ROOTS=<ms>`: a timeline of the window roots.
///
/// The one-shot probe says where the state *ended up*; a timeline says *when* it
/// changed, which is what separates "the reply never landed" from "the frame was
/// reset afterwards". It runs on the input-pump thread and only reads fields, so
/// it does not race the main thread's layout the way calling `layout()` did.
fn trace_roots(env: &JniEnv) {
    let Some(wmg_class) = env.find_class("android/view/WindowManagerGlobal") else {
        return;
    };
    let (Some(get_instance), Some(roots_field)) = (
        env.static_method_id(
            wmg_class,
            "getInstance",
            "()Landroid/view/WindowManagerGlobal;",
        ),
        // `mViews` holds the decor views (one per window); `mRoots` holds the
        // `ViewRootImpl`s. The state lives on the `ViewRootImpl`, and the decor
        // view reaches it through `getViewRootImpl()`.
        env.field_id(wmg_class, "mViews", "Ljava/util/ArrayList;"),
    ) else {
        return;
    };
    let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
        return;
    };
    let roots = env.object_field(wmg, roots_field);
    if roots.is_null() {
        return;
    }
    let Some(list_class) = env.find_class("java/util/ArrayList") else {
        return;
    };
    let (Some(size_m), Some(get_m)) = (
        env.method_id(list_class, "size", "()I"),
        env.method_id(list_class, "get", "(I)Ljava/lang/Object;"),
    ) else {
        return;
    };
    let count = env.call_int(roots, size_m, &[]).unwrap_or(0);
    // The identity of the decor view is what tells "the same window lost its
    // frame" apart from "a different window replaced it".
    let identity = {
        let system = env.find_class("java/lang/System");
        let method = system
            .and_then(|c| env.static_method_id(c, "identityHashCode", "(Ljava/lang/Object;)I"));
        match (system, method) {
            (Some(class), Some(method)) => env
                .call_object(roots, get_m, &[JValue { i: 0 }])
                .filter(|view| !view.is_null())
                .and_then(|view| env.call_static_int(class, method, &[JValue { l: view }]))
                .unwrap_or(0),
            _ => 0,
        }
    };
    println!(
        "roots: {count} at +{} ms (view0={identity:#x})",
        monotonic_ms()
    );
    for i in 0..count {
        env.describe_exception();
        if let Some(root) = env.call_object(roots, get_m, &[JValue { i }]) {
            dump_root_state(env, root, i);
        }
    }
}

/// Turn on the app's "use `TextureView` for video" preference.
///
/// `SurfaceView` needs a `BLASTBufferQueue`, which is a `SurfaceFlinger` client —
/// there is no SurfaceFlinger here, so the player's surface is never created and
/// decoded frames have nowhere to go. `TextureView` instead hands the frames to
/// hwui as a GL texture, so the app's own renderer composites the video into the
/// window we already present. NewPipe exposes exactly this as a user setting
/// ("Use TextureView"), stored in the default preferences file under
/// `texture_view`; this flips it before the player is built.
fn enable_texture_view(env: &JniEnv, thread: JObject, package: &str) {
    let Some(thread_class) = env.find_class("android/app/ActivityThread") else {
        return;
    };
    let Some(field) = env.field_id(
        thread_class,
        "mInitialApplication",
        "Landroid/app/Application;",
    ) else {
        eprintln!("apphost: ActivityThread.mInitialApplication not found");
        return;
    };
    let app = env.object_field(thread, field);
    if app.is_null() {
        eprintln!("apphost: no Application to set preferences on");
        return;
    }
    let Some(ctx_class) = env.find_class("android/content/Context") else {
        return;
    };
    let Some(get_prefs) = env.method_id(
        ctx_class,
        "getSharedPreferences",
        "(Ljava/lang/String;I)Landroid/content/SharedPreferences;",
    ) else {
        eprintln!("apphost: Context.getSharedPreferences missing");
        return;
    };
    // `PreferenceManager.getDefaultSharedPreferencesName(context)` is
    // `<package>_preferences`; using the name directly avoids loading androidx
    // classes through the app's class loader.
    let name = env.new_string(&format!("{package}_preferences"));
    let Some(prefs) = env.call_object(app, get_prefs, &[JValue { l: name }, JValue { i: 0 }])
    else {
        eprintln!("apphost: getSharedPreferences threw");
        return;
    };
    let Some(sp_class) = env.find_class("android/content/SharedPreferences") else {
        return;
    };
    let Some(edit) = env.method_id(
        sp_class,
        "edit",
        "()Landroid/content/SharedPreferences$Editor;",
    ) else {
        return;
    };
    let Some(editor) = env.call_object(prefs, edit, &[]) else {
        eprintln!("apphost: SharedPreferences.edit threw");
        return;
    };
    let Some(editor_class) = env.find_class("android/content/SharedPreferences$Editor") else {
        return;
    };
    let Some(put) = env.method_id(
        editor_class,
        "putBoolean",
        "(Ljava/lang/String;Z)Landroid/content/SharedPreferences$Editor;",
    ) else {
        return;
    };
    let key = env.new_string("texture_view");
    env.call_object(editor, put, &[JValue { l: key }, JValue { i: 1 }]);
    let Some(commit) = env.method_id(editor_class, "commit", "()Z") else {
        return;
    };
    let ok = env.call_boolean(editor, commit, &[]);
    println!("apphost: texture_view preference committed = {ok:?}");
}

/// `PENGUDROID_PROBE_AUDIO_API37=1`: build a real `AudioTrack` through the
/// `Builder` path the framework uses and require that it initializes, reports a
/// positive session, and consumes PCM.
///
/// This is the gate for `crates/pengudroid-shim/src/audiotrack/`. Media discovery
/// and a decoded AAC buffer do not prove the audio sink works: the session id and
/// the minimum-buffer query are separate JNI entry points, and a wrong
/// `native_setup` signature would only surface here.
pub fn probe_audio_api37(env: &JniEnv) -> bool {
    // AudioAttributes.USAGE_MEDIA / CONTENT_TYPE_MUSIC, AudioFormat
    // ENCODING_PCM_16BIT / CHANNEL_OUT_STEREO, AudioTrack MODE_STREAM.
    const USAGE_MEDIA: i32 = 1;
    const CONTENT_TYPE_MUSIC: i32 = 2;
    const PCM_16BIT: i32 = 2;
    const CHANNEL_OUT_STEREO: i32 = 0xC;
    const MODE_STREAM: i32 = 1;
    const STATE_INITIALIZED: i32 = 1;
    const RATE: i32 = 44_100;

    let run = || -> Option<()> {
        let trace = std::env::var_os("PENGUDROID_TRACE_AUDIO37").is_some();
        macro_rules! stage {
            ($name:expr) => {
                if trace {
                    eprintln!("audio37: {}", $name);
                }
            };
        }
        stage!("local frame");
        let _frame = env.local_frame(64)?;

        // `AudioSystem.newAudioSessionId` is a static native that the adapter
        // hosts; two calls must not repeat an id.
        stage!("AudioSystem.newAudioSessionId");
        let system = env.find_class("android/media/AudioSystem")?;
        let new_session = env.static_method_id(system, "newAudioSessionId", "()I")?;
        let first = env.call_static_int(system, new_session, &[])?;
        let second = env.call_static_int(system, new_session, &[])?;
        if first <= 0 || second <= 0 || first == second {
            eprintln!("audio: newAudioSessionId returned {first} then {second}");
            return None;
        }

        let track_class = env.find_class("android/media/AudioTrack")?;
        // The static preflight helpers are where the old shim passed a stream type
        // as a sample rate. Both must answer a plausible hosted value.
        stage!("AudioTrack.getMinBufferSize");
        let min_size = env.static_method_id(track_class, "getMinBufferSize", "(III)I")?;
        let minimum = env.call_static_int(
            track_class,
            min_size,
            &[
                JValue { i: RATE },
                JValue {
                    i: CHANNEL_OUT_STEREO,
                },
                JValue { i: PCM_16BIT },
            ],
        )?;
        if minimum <= 0 || minimum % 4 != 0 {
            eprintln!("audio: getMinBufferSize = {minimum}");
            return None;
        }
        let native_rate = env.static_method_id(track_class, "getNativeOutputSampleRate", "(I)I")?;
        let hosted_rate = env.call_static_int(track_class, native_rate, &[JValue { i: 3 }])?;
        if hosted_rate < 8_000 {
            eprintln!("audio: getNativeOutputSampleRate(STREAM_MUSIC) = {hosted_rate}");
            return None;
        }

        let (attributes_class, attributes_builder) =
            new_instance(env, "android/media/AudioAttributes$Builder")?;
        stage!("AudioAttributes.Builder");
        for (method, value) in [
            ("setUsage", USAGE_MEDIA),
            ("setContentType", CONTENT_TYPE_MUSIC),
        ] {
            let id = env.method_id(
                attributes_class,
                method,
                "(I)Landroid/media/AudioAttributes$Builder;",
            )?;
            env.call_object(attributes_builder, id, &[JValue { i: value }]);
        }
        let build_attributes = env.method_id(
            attributes_class,
            "build",
            "()Landroid/media/AudioAttributes;",
        )?;
        let attributes = env.call_object(attributes_builder, build_attributes, &[])?;
        if attributes.is_null() {
            eprintln!("audio: AudioAttributes.Builder.build returned null");
            return None;
        }

        let (format_class, format_builder) =
            new_instance(env, "android/media/AudioFormat$Builder")?;
        stage!("AudioFormat.Builder");
        for (method, value) in [
            ("setEncoding", PCM_16BIT),
            ("setSampleRate", RATE),
            ("setChannelMask", CHANNEL_OUT_STEREO),
        ] {
            let id = env.method_id(
                format_class,
                method,
                "(I)Landroid/media/AudioFormat$Builder;",
            )?;
            env.call_object(format_builder, id, &[JValue { i: value }]);
        }
        let build_format = env.method_id(format_class, "build", "()Landroid/media/AudioFormat;")?;
        let format = env.call_object(format_builder, build_format, &[])?;
        if format.is_null() {
            eprintln!("audio: AudioFormat.Builder.build returned null");
            return None;
        }

        let (builder_class, builder) = new_instance(env, "android/media/AudioTrack$Builder")?;
        stage!("AudioTrack.Builder");
        // `AudioTrack`'s constructor needs an `AttributionSource`. With no context
        // it falls back to `AttributionSource.myAttributionSource()`, which needs
        // `ActivityThread.currentAttributionSource()`, i.e. a bound Application.
        // A device always has one; this standalone gate supplies the framework's
        // own system context instead of faking a global application object.
        let thread_class = env.find_class("android/app/ActivityThread")?;
        stage!("ActivityThread.currentActivityThread");
        let current = env.static_method_id(
            thread_class,
            "currentActivityThread",
            "()Landroid/app/ActivityThread;",
        )?;
        let mut thread = env.call_static_object(thread_class, current, &[])?;
        if thread.is_null() {
            if !prepare_main_thread(env) {
                eprintln!("audio: cannot prepare the main thread for AttributionSource");
                return None;
            }
            thread = env.call_static_object(thread_class, current, &[])?;
            if thread.is_null() {
                eprintln!("audio: ActivityThread.currentActivityThread() is null");
                return None;
            }
        }
        // Android 17 moved `ContextImpl` to `android.app`; the JNI signature has
        // to match the runtime class exactly.
        let system_context = env.method_id(
            thread_class,
            "getSystemContext",
            "()Landroid/app/ContextImpl;",
        )?;
        stage!("ActivityThread.getSystemContext");
        let context = env.call_object(thread, system_context, &[])?;
        stage!("ActivityThread.getSystemContext returned");
        if context.is_null() {
            eprintln!("audio: ActivityThread.getSystemContext() returned null");
            return None;
        }
        for (method, signature, argument) in [
            (
                "setContext",
                "(Landroid/content/Context;)Landroid/media/AudioTrack$Builder;",
                JValue { l: context },
            ),
            (
                "setAudioAttributes",
                "(Landroid/media/AudioAttributes;)Landroid/media/AudioTrack$Builder;",
                JValue { l: attributes },
            ),
            (
                "setAudioFormat",
                "(Landroid/media/AudioFormat;)Landroid/media/AudioTrack$Builder;",
                JValue { l: format },
            ),
        ] {
            let id = env.method_id(builder_class, method, signature)?;
            stage!(method);
            env.call_object(builder, id, &[argument]);
        }
        let set_buffer = env.method_id(
            builder_class,
            "setBufferSizeInBytes",
            "(I)Landroid/media/AudioTrack$Builder;",
        )?;
        env.call_object(builder, set_buffer, &[JValue { i: minimum * 2 }]);
        let set_mode = env.method_id(
            builder_class,
            "setTransferMode",
            "(I)Landroid/media/AudioTrack$Builder;",
        )?;
        env.call_object(builder, set_mode, &[JValue { i: MODE_STREAM }]);
        let build = env.method_id(builder_class, "build", "()Landroid/media/AudioTrack;")?;
        stage!("AudioTrack.Builder.build");
        let track = env.call_object(builder, build, &[])?;
        if track.is_null() {
            eprintln!("audio: AudioTrack.Builder.build returned null");
            return None;
        }

        let state = env.method_id(track_class, "getState", "()I")?;
        stage!("AudioTrack state");
        let session = env.method_id(track_class, "getAudioSessionId", "()I")?;
        let track_state = env.call_int(track, state, &[])?;
        let track_session = env.call_int(track, session, &[])?;
        if track_state != STATE_INITIALIZED || track_session <= 0 {
            eprintln!("audio: track state={track_state} session={track_session}");
            return None;
        }

        let play = env.method_id(track_class, "play", "()V")?;
        let write = env.method_id(track_class, "write", "([BII)I")?;
        let head = env.method_id(track_class, "getPlaybackHeadPosition", "()I")?;
        let stop = env.method_id(track_class, "stop", "()V")?;
        let release = env.method_id(track_class, "release", "()V")?;
        // Exercise the Java float argument ABI explicitly. The stereo gains
        // are checked independently by the isolated PCM capture on ARMv7.
        let gain = env.method_id(track_class, "setStereoVolume", "(FF)I")?;
        if env.call_int(track, gain, &[JValue { f: 0.75 }, JValue { f: 0.5 }])? != 0 {
            eprintln!("audio: AudioTrack.setStereoVolume failed");
            return None;
        }
        if !env.call_void(track, play, &[]) {
            eprintln!("audio: play() threw");
            return None;
        }

        let frames = RATE / 4; // 250 ms of stereo s16
        stage!("AudioTrack write");
        let mut pcm = Vec::with_capacity(frames as usize * 4);
        for n in 0..frames {
            // Avoid an external libm ABI dependency in a known PCM fixture.
            let phase = n * 880 / RATE;
            let sample: i16 = if phase % 2 == 0 { 8_000 } else { -8_000 };
            pcm.extend_from_slice(&sample.to_le_bytes());
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        let array = env.new_byte_array(pcm.len() as i32)?;
        env.set_byte_array_region(array, 0, &pcm);
        let accepted = env.call_int(
            track,
            write,
            &[
                JValue { l: array },
                JValue { i: 0 },
                JValue {
                    i: pcm.len() as i32,
                },
            ],
        )?;
        let before = env.call_int(track, head, &[])?;
        std::thread::sleep(std::time::Duration::from_millis(400));
        let after = env.call_int(track, head, &[])?;
        env.call_void(track, stop, &[]);
        env.call_void(track, release, &[]);

        if accepted != pcm.len() as i32 || after != frames {
            eprintln!("audio: incomplete PCM write {accepted}/{} or playback head {after}/{frames}", pcm.len());
            return None;
        }
        println!(
            "audio: API-37 AudioTrack initialized session={track_session} min={minimum} rate={hosted_rate} \
             wrote={accepted}/{} head {before} -> {after}",
            pcm.len()
        );
        Some(())
    };
    if run().is_some() {
        true
    } else {
        env.describe_exception();
        false
    }
}

/// `PENGUDROID_PROBE_AUDIO=1`: build an `AudioTrack`, play half a second of PCM
/// and report whether the playback head advanced.
///
/// This is the audio path end to end without an app: `AudioTrack`'s Java side
/// (constructor, `native_setup`, buffer sizes), the shim's JNI host
/// (`crates/pengudroid-shim/src/audiotrack.rs`) and the `pw-cat` sink behind
/// it. `getPlaybackHeadPosition` only moves when the sink really consumes the
/// PCM, so a non-zero delta is proof that samples left the process.
fn probe_audio_track(env: &JniEnv) {
    let Some(track_class) = env.find_class("android/media/AudioTrack") else {
        eprintln!("audio: AudioTrack not found");
        return;
    };
    let rate = 44_100i32;
    let mono = 0x4i32; // AudioFormat.CHANNEL_OUT_MONO
    let pcm16 = 2i32; // AudioFormat.ENCODING_PCM_16BIT
    let buffer_bytes = rate * 2; // one second of mono s16
    let Some(ctor) = env.method_id(track_class, "<init>", "(IIIIII)V") else {
        eprintln!("audio: AudioTrack(int,int,int,int,int,int) constructor missing");
        return;
    };
    // The deprecated stream-type constructor is the shortest path to a live
    // track; it builds the same AudioAttributes the `Builder` would.
    let Some(track) = env.new_object(
        track_class,
        ctor,
        &[
            JValue { i: 3 }, // STREAM_MUSIC
            JValue { i: rate },
            JValue { i: mono },
            JValue { i: pcm16 },
            JValue { i: buffer_bytes },
            JValue { i: 1 }, // MODE_STREAM
        ],
    ) else {
        eprintln!("audio: new AudioTrack threw");
        env.describe_exception();
        return;
    };
    let (Some(get_state), Some(play), Some(write), Some(position)) = (
        env.method_id(track_class, "getState", "()I"),
        env.method_id(track_class, "play", "()V"),
        env.method_id(track_class, "write", "([BII)I"),
        env.method_id(track_class, "getPlaybackHeadPosition", "()I"),
    ) else {
        eprintln!("audio: AudioTrack methods missing");
        return;
    };
    println!(
        "audio: state={:?} (1 = STATE_INITIALIZED)",
        env.call_int(track, get_state, &[])
    );
    if !env.call_void(track, play, &[]) {
        eprintln!("audio: play() threw");
        env.describe_exception();
        return;
    }
    // Half a second of a 440 Hz sine, in s16 mono.
    let frames = rate / 2;
    let mut pcm = Vec::with_capacity(frames as usize * 2);
    for n in 0..frames {
        let t = n as f32 / rate as f32;
        let sample = ((t * 440.0 * std::f32::consts::TAU).sin() * 12_000.0) as i16;
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    let Some(array) = env.new_byte_array(pcm.len() as i32) else {
        eprintln!("audio: cannot allocate the PCM array");
        return;
    };
    env.set_byte_array_region(array, 0, &pcm);
    let written = env.call_int(
        track,
        write,
        &[
            JValue { l: array },
            JValue { i: 0 },
            JValue {
                i: pcm.len() as i32,
            },
        ],
    );
    println!("audio: write() accepted {written:?} of {} bytes", pcm.len());
    let first = env.call_int(track, position, &[]).unwrap_or(-1);
    std::thread::sleep(std::time::Duration::from_millis(400));
    let second = env.call_int(track, position, &[]).unwrap_or(-1);
    println!(
        "audio: playback head {first} -> {second} frames ({} advanced)",
        second - first
    );
    let Some(stop) = env.method_id(track_class, "stop", "()V") else {
        return;
    };
    env.call_void(track, stop, &[]);
    if let Some(release) = env.method_id(track_class, "release", "()V") {
        env.call_void(track, release, &[]);
    }
}

/// Enumerate through the real MediaCodecList JNI path without creating a
/// decoder or needing an APK/Wayland. Discovery must finish even when no hosted
/// Codec2 store exists; its result is not evidence that decoding works.
pub fn probe_media_codec_list(env: &JniEnv) -> bool {
    let run = || -> Option<()> {
        install_service_manager_abi(env)?;
        let _frame = env.local_frame(32)?;
        let class = env.find_class("android/media/MediaCodecList")?;
        let count = env.static_method_id(class, "getCodecCount", "()I")?;
        let ctor = env.method_id(class, "<init>", "(I)V")?;
        let infos = env.method_id(class, "getCodecInfos", "()[Landroid/media/MediaCodecInfo;")?;
        let all = env.static_field_id(class, "ALL_CODECS", "I")?;
        let kind = env.static_int_field(class, all);
        let mut previous = None;
        for _ in 0..16 {
            let _iteration = env.local_frame(8)?;
            let regular = env.call_static_int(class, count, &[])?;
            let list = env.new_object(class, ctor, &[JValue { i: kind }])?;
            let array = env.call_object(list, infos, &[])?;
            if array.is_null() {
                return None;
            }
            let total = env.array_length(array);
            if regular < 0 || total < regular {
                return None;
            }
            let result = (regular, total);
            if previous.is_some_and(|old| old != result) {
                return None;
            }
            previous = Some(result);
        }
        let (regular, total) = previous?;
        println!(
            "media: API-37 codec enumeration repeated 16 times: regular={regular}, all={total}"
        );
        Some(())
    };
    if run().is_some() {
        true
    } else {
        env.describe_exception();
        false
    }
}

/// `PENGUDROID_PROBE_MEDIA=1`: ask the framework how many codecs it sees.
///
/// `MediaCodecList` reaches the codec service through `libmedia_jni` →
/// `Codec2Client` → HIDL, so this is the cheapest way to tell whether the
/// codec2 plumbing is in place.
fn probe_media_codecs(env: &JniEnv) {
    let Some(list_class) = env.find_class("android/media/MediaCodecList") else {
        eprintln!("media: MediaCodecList not found");
        return;
    };
    if let Some(count) = env.static_method_id(list_class, "getCodecCount", "()I") {
        match env.call_static_int(list_class, count, &[]) {
            Some(n) => println!("media: MediaCodecList.getCodecCount() = {n}"),
            None => eprintln!("media: getCodecCount threw"),
        }
    }
    // `getCodecInfos()` is an *instance* method (`new MediaCodecList(kind)`),
    // not a static one; asking for it as static throws `NoSuchMethodError`.
    let Some(ctor) = env.method_id(list_class, "<init>", "(I)V") else {
        eprintln!("media: MediaCodecList(int) constructor missing");
        return;
    };
    let Some(list) = env.new_object(list_class, ctor, &[JValue { i: 1 }]) else {
        eprintln!("media: new MediaCodecList(ALL_CODECS) threw");
        return;
    };
    if let Some(infos) = env.method_id(
        list_class,
        "getCodecInfos",
        "()[Landroid/media/MediaCodecInfo;",
    ) {
        if let Some(array) = env.call_object(list, infos, &[]) {
            if !array.is_null() {
                let len = env.array_length(array);
                println!("media: getCodecInfos() returned {len}");
                let Some(info_class) = env.find_class("android/media/MediaCodecInfo") else {
                    return;
                };
                let Some(get_name) = env.method_id(info_class, "getName", "()Ljava/lang/String;")
                else {
                    return;
                };
                for i in 0..len.min(8) {
                    let item = env.array_get(array, i);
                    if item.is_null() {
                        continue;
                    }
                    if let Some(name) = env
                        .call_object(item, get_name, &[])
                        .and_then(|n| env.get_string(n))
                    {
                        println!("media:   codec {i}: {name}");
                    }
                }
            }
        }
    }
    // `createDecoderByType` goes through `Codec2Client::CreateComponentByName`
    // → `IComponentStore::createComponent`, so it exercises the real service.
    if let Some(mc_class) = env.find_class("android/media/MediaCodec") {
        if let Some(create) = env.static_method_id(
            mc_class,
            "createDecoderByType",
            "(Ljava/lang/String;)Landroid/media/MediaCodec;",
        ) {
            let mime = env.new_string("video/avc");
            match env.call_static_object(mc_class, create, &[JValue { l: mime }]) {
                Some(codec) if !codec.is_null() => {
                    println!("media: createDecoderByType(video/avc) ok");
                    probe_codec_configure(env, codec);
                }
                _ => eprintln!("media: createDecoderByType(video/avc) failed"),
            }
        }
    }
}

/// Drive `configure` + `start` on a freshly created decoder.
///
/// Both go through `IComponent` on the local `BnHwComponent`, so they exercise
/// the component side of the codec2 service.
fn probe_codec_configure(env: &JniEnv, codec: JObject) {
    let Some(fmt_class) = env.find_class("android/media/MediaFormat") else {
        return;
    };
    let Some(create_fmt) = env.static_method_id(
        fmt_class,
        "createVideoFormat",
        "(Ljava/lang/String;II)Landroid/media/MediaFormat;",
    ) else {
        return;
    };
    let mime = env.new_string("video/avc");
    let Some(format) = env.call_static_object(
        fmt_class,
        create_fmt,
        &[JValue { l: mime }, JValue { i: 320 }, JValue { i: 240 }],
    ) else {
        eprintln!("media: createVideoFormat threw");
        return;
    };
    let Some(mc_class) = env.find_class("android/media/MediaCodec") else {
        return;
    };
    // `CCodec` logs "ByteBuffer mode decoder w/o color format set: using default
    // planar color format", and then the store hands the decoder a *graphic*
    // gralloc block while CCodec expects linear output. Asking for flexible YUV
    // makes CCodec request a linear block pool instead.
    //
    // In surface mode the opposite is true: setting a colour format forces CCodec
    // to keep ByteBuffer output (`2D-BB-Output`), which makes MediaCodec copy
    // every frame through `SoftwareRenderer` instead of rendering straight into
    // the surface. So the key is only set for the ByteBuffer probe.
    let surface_mode = std::env::var_os("PENGUDROID_PROBE_SURFACE").is_some();
    if !surface_mode {
        if let Some(set_int) = env.method_id(fmt_class, "setInteger", "(Ljava/lang/String;I)V") {
            let key = env.new_string("color-format");
            let ok = env.call_void(format, set_int, &[JValue { l: key }, JValue { i: 21 }]);
            println!("media: set color-format=21 (flexible YUV) = {ok}");
        }
    } else {
        println!("media: surface mode, leaving color-format unset");
    }
    if let Some(configure) = env.method_id(
        mc_class,
        "configure",
        "(Landroid/media/MediaFormat;Landroid/view/Surface;Landroid/media/MediaCrypto;I)V",
    ) {
        // In surface mode the decoder writes straight into the consumer's
        // BufferQueue, so neither a colour format nor a ByteBuffer copy is
        // involved. `ImageReader` is the smallest in-process consumer that can
        // hand the planes back to us without a GL context, which makes it the
        // cheapest way to prove the surface path end to end.
        let mut reader: Option<JObject> = None;
        let mut surface: JObject = std::ptr::null_mut();
        if std::env::var_os("PENGUDROID_PROBE_SURFACE").is_some() {
            match make_image_reader(env, 320, 240, 2) {
                Some((r, s)) => {
                    reader = Some(r);
                    surface = s;
                    println!("media: ImageReader surface ready");
                }
                None => eprintln!("media: ImageReader setup failed; falling back to ByteBuffer"),
            }
        }
        let ok = env.call_void(
            codec,
            configure,
            &[
                JValue { l: format },
                JValue { l: surface },
                JValue {
                    l: std::ptr::null_mut(),
                },
                JValue { i: 0 },
            ],
        );
        println!(
            "media: MediaCodec.configure = {ok} ({} mode)",
            if reader.is_some() {
                "surface"
            } else {
                "bytebuffer"
            }
        );
        if let Some(start) = env.method_id(mc_class, "start", "()V") {
            let ok = env.call_void(codec, start, &[]);
            println!("media: MediaCodec.start = {ok}");
            if ok {
                probe_codec_decode(env, mc_class, fmt_class, codec, reader);
            }
        }
        return;
    }
}

/// Build an `ImageReader` in `ImageFormat.YUV_420_888` and its `Surface`.
fn make_image_reader(
    env: &JniEnv,
    width: i32,
    height: i32,
    max_images: i32,
) -> Option<(JObject, JObject)> {
    let Some(reader_class) = env.find_class("android/media/ImageReader") else {
        eprintln!("media: ImageReader class not found");
        return None;
    };
    let Some(new_instance) = env.static_method_id(
        reader_class,
        "newInstance",
        "(IIII)Landroid/media/ImageReader;",
    ) else {
        eprintln!("media: ImageReader.newInstance(IIII) missing");
        return None;
    };
    const IMAGE_FORMAT_YUV_420_888: i32 = 35;
    // `MediaCodec` renders ByteBuffer output through `SoftwareRenderer`, which
    // calls `Surface::setBuffersFormat(HAL_PIXEL_FORMAT_RGB_565)` before
    // queueing — so the consumer has to be configured for that format, or it
    // rejects every buffer with "Producer output buffer format 0x4 doesn't match
    // the ImageReader's configured buffer format 0x23".
    const PIXEL_FORMAT_RGB_565: i32 = 4;
    let _ = IMAGE_FORMAT_YUV_420_888;
    let Some(reader) = env.call_static_object(
        reader_class,
        new_instance,
        &[
            JValue { i: width },
            JValue { i: height },
            JValue {
                i: PIXEL_FORMAT_RGB_565,
            },
            JValue { i: max_images },
        ],
    ) else {
        eprintln!("media: ImageReader.newInstance threw");
        return None;
    };
    let Some(get_surface) = env.method_id(reader_class, "getSurface", "()Landroid/view/Surface;")
    else {
        eprintln!("media: ImageReader.getSurface missing");
        return None;
    };
    let Some(surface) = env.call_object(reader, get_surface, &[]) else {
        eprintln!("media: ImageReader.getSurface threw");
        return None;
    };
    Some((reader, surface))
}

/// Feed one H.264 access unit through the decoder and report what comes out.
///
/// `tools/make_h264.py` writes the stream: SPS + PPS + one IDR frame coded as a
/// single I_PCM macroblock, so no encoder is needed on the host.
fn probe_codec_decode(
    env: &JniEnv,
    mc_class: JClass,
    fmt_class: JClass,
    codec: JObject,
    reader: Option<JObject>,
) {
    let path = std::env::var("PENGUDROID_H264").unwrap_or_else(|_| "/tmp/test.h264".to_string());
    let Ok(data) = std::fs::read(&path) else {
        eprintln!("media: cannot read {path}");
        return;
    };
    let Some(deq_in) = env.method_id(mc_class, "dequeueInputBuffer", "(J)I") else {
        eprintln!("media: dequeueInputBuffer missing");
        return;
    };
    let Some(idx) = env.call_int(codec, deq_in, &[JValue { j: 1_000_000 }]) else {
        eprintln!("media: dequeueInputBuffer threw");
        return;
    };
    if idx < 0 {
        eprintln!("media: dequeueInputBuffer = {idx}");
        return;
    }
    let Some(get_in) = env.method_id(mc_class, "getInputBuffer", "(I)Ljava/nio/ByteBuffer;") else {
        return;
    };
    let Some(buf) = env.call_object(codec, get_in, &[JValue { i: idx }]) else {
        eprintln!("media: getInputBuffer threw");
        return;
    };
    let dst = env.direct_buffer_address(buf);
    if dst.is_null() {
        eprintln!("media: getInputBuffer is not direct");
        return;
    }
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
    let Some(queue) = env.method_id(mc_class, "queueInputBuffer", "(IIIJI)V") else {
        return;
    };
    let ok = env.call_void(
        codec,
        queue,
        &[
            JValue { i: idx },
            JValue { i: 0 },
            JValue {
                i: data.len() as i32,
            },
            JValue { j: 0 },
            JValue { i: 0 },
        ],
    );
    println!("media: queueInputBuffer({} bytes) = {ok}", data.len());

    // Signal end of stream so the decoder drains whatever it is holding,
    // unless PENGUDROID_NO_EOS asks for a plain steady-state dequeue.
    if std::env::var_os("PENGUDROID_NO_EOS").is_none() {
        if let Some(idx) = env.call_int(codec, deq_in, &[JValue { j: 1_000_000 }]) {
            if idx >= 0 {
                let queued = env.call_void(
                    codec,
                    queue,
                    &[
                        JValue { i: idx },
                        JValue { i: 0 },
                        JValue { i: 0 },
                        JValue { j: 0 },
                        JValue { i: 4 }, // BUFFER_FLAG_END_OF_STREAM
                    ],
                );
                println!("media: queueInputBuffer(EOS) = {queued}");
            }
        }
    }

    let Some(info_class) = env.find_class("android/media/MediaCodec$BufferInfo") else {
        return;
    };
    let Some(info_ctor) = env.method_id(info_class, "<init>", "()V") else {
        return;
    };
    let Some(info) = env.new_object(info_class, info_ctor, &[]) else {
        return;
    };
    let Some(deq_out) = env.method_id(
        mc_class,
        "dequeueOutputBuffer",
        "(Landroid/media/MediaCodec$BufferInfo;J)I",
    ) else {
        return;
    };
    let Some(size_field) = env.field_id(info_class, "size", "I") else {
        return;
    };
    let Some(flags_field) = env.field_id(info_class, "flags", "I") else {
        return;
    };
    for round in 0..6 {
        let out = env.call_int(
            codec,
            deq_out,
            &[JValue { l: info }, JValue { j: 5_000_000 }],
        );
        let size = env.int_field(info, size_field);
        let flags = env.int_field(info, flags_field);
        println!("media: dequeueOutputBuffer[{round}] = {out:?} size={size} flags={flags}");
        if out == Some(-2) {
            // INFO_OUTPUT_FORMAT_CHANGED: the decoder accepted the stream.
            if let Some(get_fmt) =
                env.method_id(mc_class, "getOutputFormat", "()Landroid/media/MediaFormat;")
            {
                if let Some(fmt) = env.call_object(codec, get_fmt, &[]) {
                    if let Some(get_int) =
                        env.method_id(fmt_class, "getInteger", "(Ljava/lang/String;)I")
                    {
                        for key in ["width", "height"] {
                            let k = env.new_string(key);
                            if let Some(v) = env.call_int(fmt, get_int, &[JValue { l: k }]) {
                                println!("media: output format {key}={v}");
                            }
                        }
                    }
                }
            }
            continue;
        }
        if out != Some(0) || flags & 4 != 0 {
            break;
        }
        if let Some(index) = out.filter(|&i| i >= 0) {
            if let Some(reader) = reader {
                // Surface mode: hand the buffer to the consumer, then pull the
                // planes back through `ImageReader`. That is what proves the
                // decoder really rendered into the surface's BufferQueue.
                if let Some(release) = env.method_id(mc_class, "releaseOutputBuffer", "(IZ)V") {
                    env.call_void(codec, release, &[JValue { i: index }, JValue { i: 1 }]);
                }
                report_surface_image(env, reader, index);
            } else {
                report_output_bytes(env, mc_class, codec, index, size);
            }
        }
    }
}

/// Pull the frame the decoder just queued to an `ImageReader` and summarise it.
///
/// Uses `acquireLatestImage` with a short retry loop: the queue and the app run
/// on different threads, so the first attempt after `releaseOutputBuffer` can
/// legitimately find the image not yet available.
fn report_surface_image(env: &JniEnv, reader: JObject, index: i32) {
    let Some(reader_class) = env.find_class("android/media/ImageReader") else {
        return;
    };
    let Some(acquire) = env.method_id(
        reader_class,
        "acquireLatestImage",
        "()Landroid/media/Image;",
    ) else {
        eprintln!("media: acquireLatestImage missing");
        return;
    };
    let mut image: Option<JObject> = None;
    for _ in 0..40 {
        if let Some(img) = env.call_object(reader, acquire, &[]) {
            if !img.is_null() {
                image = Some(img);
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let Some(image) = image else {
        println!("media: surface[{index}] no image available");
        return;
    };
    let Some(image_class) = env.find_class("android/media/Image") else {
        return;
    };
    let width = env
        .method_id(image_class, "getWidth", "()I")
        .and_then(|m| env.call_int(image, m, &[]))
        .unwrap_or(0);
    let height = env
        .method_id(image_class, "getHeight", "()I")
        .and_then(|m| env.call_int(image, m, &[]))
        .unwrap_or(0);
    let planes = env
        .method_id(image_class, "getPlanes", "()[Landroid/media/Image$Plane;")
        .and_then(|m| env.call_object(image, m, &[]));
    let mut plane_stats = Vec::new();
    if let Some(planes) = planes {
        let count = env.array_length(planes);
        let plane_class = env.find_class("android/media/Image$Plane");
        if let (Some(plane_class), Some(get_buffer)) = (
            plane_class,
            plane_class.and_then(|c| env.method_id(c, "getBuffer", "()Ljava/nio/ByteBuffer;")),
        ) {
            for i in 0..count {
                let plane = env.array_get(planes, i);
                if plane.is_null() {
                    continue;
                }
                let Some(buf) = env.call_object(plane, get_buffer, &[]) else {
                    continue;
                };
                let addr = env.direct_buffer_address(buf);
                if addr.is_null() {
                    plane_stats.push(format!("p{i}:not-direct"));
                    continue;
                }
                // Plane 0 is the whole frame: `width * height` bytes for a YUV
                // Y plane, twice that for RGB_565 (2 bytes per pixel).
                let len = if count == 1 {
                    (width * height * 2) as usize
                } else if i == 0 {
                    (width * height) as usize
                } else {
                    ((width / 2) * (height / 2)) as usize
                };
                if len == 0 {
                    continue;
                }
                let bytes = unsafe { std::slice::from_raw_parts(addr as *const u8, len) };
                let sum: u64 = bytes.iter().map(|&b| b as u64).sum();
                let head: Vec<String> = bytes.iter().take(8).map(|b| format!("{b:02x}")).collect();
                plane_stats.push(format!(
                    "p{i}:{}B mean={:.1} head={}",
                    len,
                    sum as f64 / len as f64,
                    head.join(" ")
                ));
            }
        }
    }
    println!(
        "media: surface[{index}] {width}x{height} planes={} | {}",
        env.array_length(planes.unwrap_or(std::ptr::null_mut()))
            .max(0),
        plane_stats.join(" | ")
    );
    if let Some(close) = env.method_id(image_class, "close", "()V") {
        env.call_void(image, close, &[]);
    }
}

/// Read the decoded frame out of the output `ByteBuffer` and summarise it.
///
/// This is the end-to-end check for the video path: `size` alone only proves a
/// buffer of the right length came back, whereas the statistics prove the
/// decoder wrote pixels into it (the generated stream is a known gradient).
fn report_output_bytes(env: &JniEnv, mc_class: JClass, codec: JObject, round: i32, size: i32) {
    let Some(get_out) = env.method_id(mc_class, "getOutputBuffer", "(I)Ljava/nio/ByteBuffer;")
    else {
        eprintln!("media: getOutputBuffer missing");
        return;
    };
    let Some(buf) = env.call_object(codec, get_out, &[JValue { i: round }]) else {
        eprintln!("media: getOutputBuffer({round}) threw");
        return;
    };
    let addr = env.direct_buffer_address(buf);
    if addr.is_null() {
        eprintln!("media: output buffer {round} is not direct");
        return;
    }
    let len = size.max(0) as usize;
    let bytes = unsafe { std::slice::from_raw_parts(addr as *const u8, len) };
    let sum: u64 = bytes.iter().map(|&b| b as u64).sum();
    let mut distinct = std::collections::BTreeSet::new();
    for &b in bytes.iter().take(4096) {
        distinct.insert(b);
    }
    println!(
        "media: frame[{round}] {} bytes, mean={:.1}, min={} max={}, distinct(first 4K)={}",
        len,
        if len > 0 {
            sum as f64 / len as f64
        } else {
            0.0
        },
        bytes.iter().copied().min().unwrap_or(0),
        bytes.iter().copied().max().unwrap_or(0),
        distinct.len()
    );
    let head: Vec<String> = bytes.iter().take(16).map(|b| format!("{b:02x}")).collect();
    println!("media: frame[{round}] head={}", head.join(" "));
}

/// Report a fixed set of runtime signals before app code runs. This does not
/// load guest classes, execute integrity checks, or modify any property.
fn report_runtime_environment(env: &JniEnv) {
    if std::env::var_os("PENGUDROID_ENV_DIAGNOSTICS").is_some_and(|value| value == "0") {
        return;
    }
    let flags = (|| {
        let _frame = env.local_frame(12)?;
        let properties = env.find_class_quiet("android/os/SystemProperties")?;
        let get = env.static_method_id_quiet(
            properties,
            "get",
            "(Ljava/lang/String;)Ljava/lang/String;",
        )?;
        let read = |key| {
            let arg = env.new_string(key);
            env.call_static_object(properties, get, &[JValue { l: arg }])
                .and_then(|value| env.get_string(value))
                .filter(|value| !value.is_empty())
        };
        Some([read("ro.debuggable"), read("ro.secure"), read("ro.build.tags")])
    })();
    let [debuggable, secure, tags] = flags.unwrap_or_default();
    let host_euid_is_root = unsafe { libc::geteuid() } == 0;
    println!(
        "runtime-env: host_euid_is_root={host_euid_is_root} ro.debuggable={debuggable:?} ro.secure={secure:?} ro.build.tags={tags:?}"
    );
}

/// Print the display metrics the app sees.
///
/// `sp` dimensions resolve through `scaledDensity`; if that is zero every
/// `sp` value becomes 0px, which is what breaks NewPipe's auto-size text.
fn report_display_metrics(env: &JniEnv) {
    let Some(res_class) = env.find_class("android/content/res/Resources") else {
        eprintln!("metrics: Resources not found");
        return;
    };
    let Some(get_system) =
        env.static_method_id(res_class, "getSystem", "()Landroid/content/res/Resources;")
    else {
        eprintln!("metrics: Resources.getSystem missing");
        return;
    };
    let Some(res) = env.call_static_object(res_class, get_system, &[]) else {
        eprintln!("metrics: Resources.getSystem threw");
        return;
    };
    let Some(get_metrics) = env.method_id(
        res_class,
        "getDisplayMetrics",
        "()Landroid/util/DisplayMetrics;",
    ) else {
        eprintln!("metrics: getDisplayMetrics missing");
        return;
    };
    let Some(metrics) = env.call_object(res, get_metrics, &[]) else {
        eprintln!("metrics: getDisplayMetrics threw");
        return;
    };
    let Some(metrics_class) = env.find_class("android/util/DisplayMetrics") else {
        eprintln!("metrics: DisplayMetrics not found");
        return;
    };
    let get_int: unsafe extern "C" fn(*mut c_void, JObject, JFieldId) -> i32 = unsafe {
        let table = *(env.0 as *const *const *const c_void);
        std::mem::transmute(*table.add(100)) // GetIntField
    };
    for field in ["density", "scaledDensity"] {
        if let Some(id) = env.field_id(metrics_class, field, "F") {
            println!(
                "apphost: DisplayMetrics.{field} = {}",
                env.get_float_field(metrics, id)
            );
        }
    }
    if let Some(id) = env.field_id(metrics_class, "densityDpi", "I") {
        println!("apphost: DisplayMetrics.densityDpi = {}", unsafe {
            get_int(env.0, metrics, id)
        });
    }
}

/// Use the prepared LoadedApk before bind, or the real Application afterwards.
fn app_context(env: &JniEnv, thread: JObject, loaded_apk: Option<JObject>) -> Option<JObject> {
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

/// Print the `Application` the bind created.
///
/// `handleBindApplication` instantiates it through `Instrumentation`; if that
/// silently produced nothing, the app's own `onCreate` (where Roblox loads its
/// native library) never runs.
fn report_application(env: &JniEnv, thread: JObject) {
    let Some(thread_class) = env.find_class("android/app/ActivityThread") else {
        return;
    };
    let Some(field) = env.field_id(
        thread_class,
        "mInitialApplication",
        "Landroid/app/Application;",
    ) else {
        eprintln!("app: ActivityThread.mInitialApplication not found");
        return;
    };
    let app = env.object_field(thread, field);
    if app.is_null() {
        eprintln!("app: mInitialApplication is null");
        return;
    }
    let Some(obj_class) = env.find_class("java/lang/Object") else {
        return;
    };
    let Some(get_class) = env.method_id(obj_class, "getClass", "()Ljava/lang/Class;") else {
        return;
    };
    let Some(cls) = env.call_object(app, get_class, &[]) else {
        return;
    };
    let Some(class_class) = env.find_class("java/lang/Class") else {
        return;
    };
    let Some(get_name) = env.method_id(class_class, "getName", "()Ljava/lang/String;") else {
        return;
    };
    if let Some(name) = env
        .call_object(cls, get_name, &[])
        .and_then(|n| env.get_string(n))
    {
        println!("app: mInitialApplication = {name}");
    }
}

/// `PENGUDROID_LOAD_LIB=<name>`: call `System.loadLibrary(name)` and report.
///
/// `UnsatisfiedLinkError: No implementation found` means the library never
/// registered its natives; this says whether `loadLibrary` itself fails and, if
/// so, with what.
fn probe_load_library(env: &JniEnv, name: &str) {
    let Some(system_class) = env.find_class("java/lang/System") else {
        return;
    };
    let Some(load) = env.static_method_id(system_class, "loadLibrary", "(Ljava/lang/String;)V")
    else {
        eprintln!("loadlib: System.loadLibrary missing");
        return;
    };
    let arg = env.new_string(name);
    if env.call_static_void(system_class, load, &[JValue { l: arg }]) {
        println!("loadlib: System.loadLibrary({name}) ok");
    } else {
        eprintln!("loadlib: System.loadLibrary({name}) failed (see above)");
    }
}

/// Set up the main thread the way `ActivityThread.main` does, without entering
/// the loop.
///
/// An `Activity` must be created on the thread that owns the *main* `Looper`:
/// androidx's `LifecycleRegistry` enforces it (`addObserver must be called on
/// the main thread`), and so does a lot of framework code. `ActivityThread.main`
/// would give us that thread but then block in `Looper.loop()`, so the pieces
/// are done here instead and the caller enters the loop afterwards.
pub fn prepare_main_thread(env: &JniEnv) -> bool {
    let Some(looper_class) = env.find_class("android/os/Looper") else {
        return false;
    };
    let Some(prepare) = env.static_method_id(looper_class, "prepareMainLooper", "()V") else {
        eprintln!("apphost: Looper.prepareMainLooper missing");
        return false;
    };
    if !env.call_static_void(looper_class, prepare, &[]) {
        eprintln!("apphost: Looper.prepareMainLooper threw");
        return false;
    }
    if std::env::var_os("PENGUDROID_TRACE_EXIT").is_some()
        && install_kill_application_handler(env).is_some()
    {
        println!("apphost: RuntimeInit.KillApplicationHandler installed for exit tracing");
    }
    println!("apphost: prepared the main Looper");

    crate::launcher::report_launch_stage("13/25 ATTACHING ACTIVITY THREAD...");
    let Some(thread_class) = env.find_class("android/app/ActivityThread") else {
        return false;
    };
    let Some(ctor) = env.method_id(thread_class, "<init>", "()V") else {
        eprintln!("apphost: ActivityThread() missing");
        return false;
    };
    let Some(thread) = env.new_object(thread_class, ctor, &[]) else {
        eprintln!("apphost: new ActivityThread() threw");
        return false;
    };
    let Some(attach) = env.method_id(thread_class, "attach", "(ZJ)V") else {
        eprintln!("apphost: ActivityThread.attach missing");
        return false;
    };
    // `ActivityThread.attach` already reaches `ServiceManager`, so the loaded
    // framework's IServiceManager transaction codes have to be installed before
    // it runs. Installing them from `bind_application` is too late: the early
    // call gets `UNKNOWN_TRANSACTION`, `rawGetService` sees a null `Service` and
    // the guest throws before the app is ever bound.
    if install_service_manager_abi(env).is_none() {
        eprintln!("apphost: cannot resolve framework ServiceManager ABI before attach");
        return false;
    }
    if !env.call_void(thread, attach, &[JValue { z: 0 }, JValue { j: 0 }]) {
        eprintln!("apphost: ActivityThread.attach threw");
        return false;
    }
    crate::launcher::report_launch_stage("14/25 PUBLISHING MAIN HANDLER...");
    // ActivityThread.main publishes this after attach, not in attach itself.
    // SharedPreferences' background notifications post through this static;
    // without it a successful commit throws before the app can finish startup.
    let Some(main_handler_field) =
        env.static_field_id(thread_class, "sMainThreadHandler", "Landroid/os/Handler;")
    else {
        eprintln!("apphost: Android 17 ActivityThread.sMainThreadHandler missing");
        return false;
    };
    let main_handler = env.static_object_field(thread_class, main_handler_field);
    if !env.exception_check() {
        return false;
    }
    if main_handler.is_null() {
        let Some(get_handler) = env.method_id(thread_class, "getHandler", "()Landroid/os/Handler;")
        else {
            eprintln!("apphost: Android 17 ActivityThread.getHandler missing");
            return false;
        };
        let Some(handler) = env
            .call_object(thread, get_handler, &[])
            .filter(|handler| !handler.is_null())
        else {
            eprintln!("apphost: ActivityThread.getHandler returned no main handler");
            return false;
        };
        if !env.set_static_object_field(thread_class, main_handler_field, handler) {
            eprintln!("apphost: cannot publish ActivityThread.sMainThreadHandler");
            return false;
        }
    }
    println!("apphost: ActivityThread attached on the main thread");
    println!("apphost: ActivityThread main handler published before application bind");
    true
}

/// `PENGUDROID_BIG_CORES=LIST|auto|0`: keep the calling (main) thread on the
/// big CPU cores.
///
/// The Dialog-S (MT6877) has six Cortex-A55 at 2.0 GHz and two Cortex-A78 at
/// 2.6 GHz (`cpu_capacity` 266 against 1024). The scheduler places a thread
/// by its load over the last few hundred milliseconds, and the main thread of
/// a list that draws at 55 frames per second looks lightly loaded: measured
/// over eight swipes, about half of its busy time was spent on the A55 cores,
/// where a RecyclerView row costs about four times as much as on an A78.
/// Restricting the thread to the big cores removes those placements; the
/// kernel still time-slices it with RenderThread, which already ran there.
/// `auto` (the default) picks the CPUs with the highest `cpu_capacity`,
/// a list such as `6,7` or `6-7` picks those, `0` leaves it to the kernel.
fn pin_to_big_cores() {
    let spec = std::env::var("PENGUDROID_BIG_CORES").unwrap_or_else(|_| "auto".to_string());
    let spec = spec.trim().to_string();
    if spec == "0" {
        return;
    }
    let requested: Vec<usize> = if spec == "auto" {
        match std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|info| big_cores_from_cpuinfo(&info))
        {
            Some(cpus) => cpus,
            None => {
                eprintln!(
                    "apphost: PENGUDROID_BIG_CORES=auto cannot tell the big cores from /proc/cpuinfo; set the list"
                );
                return;
            }
        }
    } else {
        parse_cpu_list(&spec)
    };
    if requested.is_empty() {
        eprintln!("apphost: PENGUDROID_BIG_CORES={spec}: no CPU to pin to");
        return;
    }
    // Raw syscalls: the CPU mask is 128 bytes on Linux, whatever the libc's
    // `cpu_set_t` is.
    let mut allowed = [0u8; 128];
    // SAFETY: plain syscalls on buffers of the size passed in.
    let restricted = unsafe {
        libc::syscall(libc::SYS_sched_getaffinity, 0usize, allowed.len(), allowed.as_mut_ptr()) == 0
    };
    if !restricted {
        // The app sandbox's seccomp filter may refuse the query; assume
        // every CPU is allowed and let the set call tell.
        allowed.iter_mut().for_each(|byte| *byte = 0xff);
    }
    let mut mask = [0u8; 128];
    let chosen: Vec<usize> = requested
        .into_iter()
        .filter(|cpu| *cpu < 1024 && allowed[*cpu / 8] & (1 << (cpu % 8)) != 0)
        .inspect(|cpu| mask[cpu / 8] |= 1 << (cpu % 8))
        .collect();
    if chosen.is_empty() {
        eprintln!("apphost: PENGUDROID_BIG_CORES={spec}: none of the requested CPUs is allowed here");
        return;
    }
    // SAFETY: as above; 0 addresses the calling thread.
    let pinned = unsafe {
        libc::syscall(libc::SYS_sched_setaffinity, 0usize, mask.len(), mask.as_ptr()) == 0
    };
    if pinned {
        if !restricted {
            println!("apphost: sched_getaffinity is refused in this sandbox; sched_setaffinity worked");
        }
        println!("apphost: thread pinned to the big cores {chosen:?} (PENGUDROID_BIG_CORES={spec})");
    } else {
        eprintln!(
            "apphost: cannot pin to {chosen:?}: {}",
            std::io::Error::last_os_error()
        );
    }
}

/// ARM's efficiency cores: a newer part number does not mean a faster core.
const LITTLE_CORE_PARTS: [u32; 6] = [
    0xd01, // Cortex-A32
    0xd03, // Cortex-A53
    0xd04, // Cortex-A35
    0xd05, // Cortex-A55
    0xd46, // Cortex-A510
    0xd82, // Cortex-A520
];

/// The performance cores, from `/proc/cpuinfo`.
///
/// The app sandbox exposes neither the scheduler's `cpu_capacity` nor the
/// cpufreq maximums, only `/proc/cpuinfo`: per processor the ARM implementer
/// and part. Among ARM's cores the newest part on a chip is its fastest once
/// the efficiency cores are set aside. A chip of nothing but efficiency cores
/// (the MT6762 of the ARMv7hl phone is eight Cortex-A53) has no core to
/// prefer, so the scheduler keeps the whole chip; when the parts are missing
/// on some processors, the last quarter is the guess, since SoC vendors
/// enumerate the performance cores last.
fn big_cores_from_cpuinfo(info: &str) -> Option<Vec<usize>> {
    let mut part_of: Vec<(usize, Option<u32>)> = Vec::new();
    let mut arm = false;
    for line in info.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.trim() {
            "processor" => {
                if let Ok(index) = value.parse::<usize>() {
                    part_of.push((index, None));
                    arm = false;
                }
            }
            "CPU implementer" => arm = value.eq_ignore_ascii_case("0x41"),
            "CPU part" => {
                let part = u32::from_str_radix(value.trim_start_matches("0x"), 16)
                    .ok()
                    .filter(|_| arm);
                if let Some(last) = part_of.last_mut() {
                    last.1 = part;
                }
            }
            _ => {}
        }
    }
    let count = part_of.len();
    if count == 0 || part_of.iter().all(|(_, part)| part.is_none()) {
        // No ARM part numbers at all (another architecture): nothing to go by.
        return None;
    }
    let last_quarter = ((count - count / 4).max(count.saturating_sub(4))..count).collect();
    let big = part_of
        .iter()
        .filter_map(|(_, part)| *part)
        .filter(|part| !LITTLE_CORE_PARTS.contains(part))
        .max();
    match big {
        Some(fastest) if part_of.iter().all(|(_, part)| part.is_some()) => Some(
            part_of
                .iter()
                .filter(|(_, part)| *part == Some(fastest))
                .map(|(cpu, _)| *cpu)
                .collect(),
        ),
        // Every part number read is an efficiency core: all cores are alike.
        None if part_of.iter().all(|(_, part)| part.is_some()) => None,
        _ => Some(last_quarter),
    }
}

/// `6,7`, `4-7` or both mixed: the CPUs the list names.
fn parse_cpu_list(spec: &str) -> Vec<usize> {
    let mut cpus = Vec::new();
    for part in spec.split(',') {
        match part.split_once('-') {
            Some((from, to)) => {
                if let (Ok(from), Ok(to)) = (from.trim().parse::<usize>(), to.trim().parse::<usize>()) {
                    cpus.extend(from..=to);
                }
            }
            None => {
                if let Ok(cpu) = part.trim().parse::<usize>() {
                    cpus.push(cpu);
                }
            }
        }
    }
    cpus
}

/// Drive the main Looper until it stops or the supervised Qt task finishes.
pub fn loop_forever(env: &JniEnv) {
    pin_to_big_cores();
    spawn_draw_monitor(env);
    spawn_late_frame_watchdog(env);
    spawn_framework_warmup(env);
    spawn_input_pump(env);
    spawn_service_host(env);
    spawn_resized_pump(env);
    let Some(looper_class) = env.find_class("android/os/Looper") else {
        return;
    };
    // `Looper.loop()` blocks inside `MessageQueue.next()` forever, so the main
    // thread can never replay an activity transition the broker recorded while
    // the queue is idle. API 37's `loopOnce(Looper,long,int)` dispatches exactly
    // one message (it is the body of `loop()`), which leaves control here
    // between messages.
    let Some(once) = env.static_method_id(looper_class, "loopOnce", "(Landroid/os/Looper;JI)Z")
    else {
        eprintln!("apphost: Android 17 Looper.loopOnce is missing; refusing to fake a main loop");
        return;
    };
    let Some(my_looper) = env.static_method_id(looper_class, "myLooper", "()Landroid/os/Looper;")
    else {
        return;
    };
    let Some(main) = env.call_static_object(looper_class, my_looper, &[]) else {
        return;
    };
    if main.is_null() {
        eprintln!("apphost: no main Looper is installed");
        return;
    }
    let in_loop_field = env.field_id(looper_class, "mInLoop", "Z");
    if let Some(field) = in_loop_field {
        env.set_boolean_field(main, field, true);
    }
    // `Looper.loop()` clears and then records the calling identity before every
    // dispatch. Reproduce that so binder work done from a message sees the same
    // identity it would on a device.
    let Some(binder_class) = env.find_class("android/os/Binder") else {
        return;
    };
    let Some(clear_identity) = env.static_method_id(binder_class, "clearCallingIdentity", "()J")
    else {
        return;
    };
    let _ = env.call_static_long(binder_class, clear_identity, &[]);
    let Some(identity) = env.call_static_long(binder_class, clear_identity, &[]) else {
        return;
    };
    println!("apphost: entering the main Looper (API-37 loopOnce driver)");
    install_crash_handler();
    spawn_native_stack_probe();
    let Some(_waker) = ActivityHostWaker::start(env) else {
        eprintln!("apphost: cannot start the activity-host main-queue waker");
        return;
    };
    spawn_dconf_settings_listener();
    open_uri::listen();
    let mut scratch = vec![0u8; ACTIVITY_REQUEST_SCRATCH];
    let mut consecutive_looper_exceptions = 0u32;
    let webview_probe_thread = if std::env::var_os("PENGUDROID_PROBE_WEBVIEW").is_some() {
        current_activity_thread(env)
    } else {
        None
    };
    let webview_software = webview::software_enabled();
    let mut next_webview_scan = std::time::Instant::now();
    let mut popup_screen_origins = Vec::new();
    let mut membership = window_scene::Membership::observe(env);
    let status_bar = window_status_bar::Observer::new(env);
    let mut rotation = rotation::Rotation::default();
    let qt_host = std::env::var_os("PENGUDROID_QT_HOST").is_some();
    loop {
        theme::sync(env);
        open_uri::dispatch(env);
        if drain_activity_requests(env, &mut scratch) && qt_host {
            // The Qt supervisor closes its window on a normal helper exit.
            // Polling an empty task instead leaves the last frame on screen.
            location::shutdown();
            crate::nfc::set_host_active(false);
            break;
        }
        if qt_host {
            host_visibility::sync(env);
        }
        show_webview_stub_toast(env);
        if MEMORY_GC_PENDING.swap(false, std::sync::atomic::Ordering::AcqRel) {
            request_art_gc_and_heap_trim(env, "memory threshold");
        }
        if let Some(thread) = webview_probe_thread {
            webview::probe_tick(env, thread);
        }
        if !host_visibility::hidden() {
            attach_new_windows(env);
        }
        rotation.sync(env);
        let now = std::time::Instant::now();
        if webview_software && !host_visibility::hidden() && now >= next_webview_scan {
            next_webview_scan = now + std::time::Duration::from_millis(500);
            let _ = webview::software_window_tick(env);
        }
        let stack_changed = membership.as_mut().is_some_and(|m| m.changed(env));
        register_window_layers(env, &mut popup_screen_origins, stack_changed);
        if let Some(hidden) = status_bar.as_ref().and_then(|observer| observer.hidden(env)) {
            let old = GUEST_STATUSBAR_HIDDEN.swap(hidden, std::sync::atomic::Ordering::AcqRel);
            if old != hidden {
                power::set_status_bar_hidden(hidden);
                STATUSBAR_INSET_PENDING.store(true, std::sync::atomic::Ordering::Release);
                println!("apphost: active window requests host status bar hidden={hidden}");
            }
        }
        apply_deferred_window_updates(env);
        drain_ime_text_events(env);
        drain_back_key(env);
        text_menu::drain(env);
        power::sync_windows(env);
        match env.call_static_boolean(
            looper_class,
            once,
            &[
                JValue { l: main },
                JValue { j: identity },
                JValue { i: -1 }, // no slow-dispatch threshold override
            ],
        ) {
            Some(true) => {
                consecutive_looper_exceptions = 0;
            }
            Some(false) => break,
            None => {
                consecutive_looper_exceptions += 1;
                eprintln!("apphost: Looper.loopOnce threw ({consecutive_looper_exceptions}/4)");
                // A popup can remove a View between hover hit-testing and
                // dispatch, producing a transient Matrix/RenderNode NPE. The
                // JNI wrapper has already described and cleared it; keep the
                // main loop alive for the next input/frame. A persistent Java
                // failure still terminates after four consecutive exceptions.
                if consecutive_looper_exceptions >= 4 {
                    break;
                }
            }
        }
    }
    if let Some(field) = in_loop_field {
        env.set_boolean_field(main, field, false);
    }
    eprintln!("apphost: main Looper returned");
}

/// Wake MessageQueue.next even when an activity request originates on a worker
/// and the main queue has no scheduled messages. A native Looper wake alone is
/// insufficient: MessageQueue.next polls again until a Java Message is ready.
/// The asynchronous, no-op Handler message also passes synchronization barriers.
struct ActivityHostWaker {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl ActivityHostWaker {
    fn start(env: &JniEnv) -> Option<Self> {
        let vm = env.get_java_vm()? as usize;
        let symbol = shim_symbol("__pengudroid_binder_take_activity_wakeup")?;
        let pending: unsafe extern "C" fn() -> bool = unsafe { std::mem::transmute(symbol) };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopping = stop.clone();
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let Some(env) = attach_current_thread(vm as *mut c_void) else {
                return;
            };
            let mut next_memory_check = std::time::Instant::now() + MEMORY_GC_CHECK_INTERVAL;
            let mut last_memory_request: Option<std::time::Instant> = None;
            let mut run = || -> Option<()> {
                let _frame = env.local_frame(16)?;
                let looper = env.find_class("android/os/Looper")?;
                let get = env.static_method_id(looper, "getMainLooper", "()Landroid/os/Looper;")?;
                let main = env.call_static_object(looper, get, &[])?;
                if main.is_null() {
                    return None;
                }
                let class = env.find_class("android/os/Handler")?;
                let create = env.static_method_id(
                    class,
                    "createAsync",
                    "(Landroid/os/Looper;)Landroid/os/Handler;",
                )?;
                let handler = env.call_static_object(class, create, &[JValue { l: main }])?;
                if handler.is_null() {
                    return None;
                }
                let send = env.method_id(class, "sendEmptyMessage", "(I)Z")?;
                ready.send(()).ok()?;
                while !stopping.load(std::sync::atomic::Ordering::Acquire) {
                    let now = std::time::Instant::now();
                    if now >= next_memory_check {
                        next_memory_check = now + MEMORY_GC_CHECK_INTERVAL;
                        let cooldown_elapsed = last_memory_request.is_none_or(|requested| {
                            now.duration_since(requested) >= MEMORY_GC_COOLDOWN
                        });
                        if cooldown_elapsed {
                            if let (Some(limit), Some(pss)) =
                                (memory_gc_threshold_bytes(), process_pss_bytes())
                            {
                                if pss >= limit {
                                    MEMORY_GC_PENDING
                                        .store(true, std::sync::atomic::Ordering::Release);
                                    last_memory_request = Some(now);
                                    println!(
                                        "apphost: ART PSS {} MiB >= {} MiB; requesting memory-pressure GC",
                                        pss / (1024 * 1024),
                                        limit / (1024 * 1024),
                                    );
                                }
                            }
                        }
                    }
                    let activity = unsafe { pending() };
                    let work = !IME_TEXT_EVENTS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_empty()
                        || !BACK_KEYS.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
                        || deferred_window_updates_pending()
                        || theme::pending()
                        || rotation::pending()
                        || WEBVIEW_STUB_TOAST_PENDING.load(std::sync::atomic::Ordering::Acquire)
                        || MEMORY_GC_PENDING.load(std::sync::atomic::Ordering::Acquire);
                    if (activity || work || open_uri::pending() || host_visibility::pending())
                        && env.call_boolean(handler, send, &[JValue { i: 0 }]) != Some(true)
                    {
                        eprintln!("apphost: main Handler rejected activity/IME wakeup");
                        return None;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Some(())
            };
            let _ = run();
            // All local refs (including the Handler) were popped before detach.
            unsafe {
                let table = *(vm as *const *const *const c_void);
                let detach: unsafe extern "C" fn(*mut c_void) -> i32 =
                    std::mem::transmute(*table.add(5));
                detach(vm as *mut c_void);
            }
        });
        let mut waker = Self {
            stop,
            worker: Some(worker),
        };
        if started
            .recv_timeout(std::time::Duration::from_secs(5))
            .is_err()
        {
            waker.stop.store(true, std::sync::atomic::Ordering::Release);
            return None;
        }
        Some(waker)
    }
}

impl Drop for ActivityHostWaker {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Scratch size for one activity request record.
const ACTIVITY_REQUEST_SCRATCH: usize = 512 * 1024 + 2080;

struct ActivityRequestRecord {
    op: u8,
    result: i32,
    result_who: Option<String>,
    token: u64,
    package: String,
    class: String,
    intent_offset: usize,
    parcel: Vec<u8>,
}

fn parse_activity_request(bytes: &[u8]) -> Option<ActivityRequestRecord> {
    if bytes.len() < 32 {
        return None;
    }
    let word = |at: usize| -> Option<u32> {
        Some(u32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    };
    let op = u8::try_from(word(0)?).ok()?;
    let result = word(4)? as i32;
    let token = u64::from_ne_bytes(bytes[8..16].try_into().ok()?);
    let pkg_len = word(16)? as usize;
    let cls_len = word(20)? as usize;
    let intent_offset = word(24)? as usize;
    let parcel_len = word(28)? as usize;
    let pkg_start = 32usize;
    let cls_start = pkg_start.checked_add(pkg_len)?;
    let parcel_start = cls_start.checked_add(cls_len)?;
    let end = parcel_start.checked_add(parcel_len)?;
    let result_who = if op == 0 && token != 0 && end < bytes.len() {
        let len = word(end)? as usize;
        let who = bytes.get(end + 4..)?;
        if who.len() != len {
            return None;
        }
        Some(String::from_utf8(who.to_vec()).ok()?)
    } else if end == bytes.len() {
        None
    } else {
        return None;
    };
    let has_intent = intent_offset > 0 && intent_offset < parcel_len;
    match op {
        0 if has_intent && (token == 0 || result >= 0) => {}
        1 if token != 0 && pkg_len == 0 && cls_len == 0
            && (has_intent || (intent_offset == 0 && parcel_len == 0)) => {}
        _ => return None,
    }
    Some(ActivityRequestRecord {
        op,
        result,
        result_who,
        token,
        package: String::from_utf8(bytes[pkg_start..cls_start].to_vec()).ok()?,
        class: String::from_utf8(bytes[cls_start..parcel_start].to_vec()).ok()?,
        intent_offset,
        parcel: bytes[parcel_start..end].to_vec(),
    })
}

#[test]
fn activity_result_records_preserve_caller_and_reject_invalid_lengths() {
    let mut start = Vec::new();
    start.extend(0u32.to_ne_bytes());
    start.extend(42i32.to_ne_bytes());
    start.extend(7u64.to_ne_bytes());
    for word in [0u32, 0, 4, 8] {
        start.extend(word.to_ne_bytes());
    }
    start.extend([0u8; 8]);
    let mut finish = start.clone();
    finish[..4].copy_from_slice(&1u32.to_ne_bytes());
    finish[4..8].copy_from_slice(&(-1i32).to_ne_bytes());
    let result = parse_activity_request(&finish).unwrap();
    assert_eq!((result.token, result.result, result.intent_offset), (7, -1, 4));
    start.extend(8u32.to_ne_bytes());
    start.extend(b"fragment");
    let request = parse_activity_request(&start).unwrap();
    assert_eq!((request.token, request.result), (7, 42));
    assert_eq!(request.result_who.as_deref(), Some("fragment"));
    assert_eq!(request.parcel.len(), 8);
    start.pop();
    assert!(parse_activity_request(&start).is_none());
    finish[24..28].copy_from_slice(&8u32.to_ne_bytes());
    assert!(parse_activity_request(&finish).is_none());
}

/// Unmarshall the framework `Intent` from the broker's transaction bytes.
fn unmarshall_activity_intent(env: &JniEnv, bytes_in: &[u8], offset: usize) -> Option<JObject> {
    if offset == 0 || offset >= bytes_in.len() {
        return None;
    }
    let parcel_class = env.find_class("android/os/Parcel")?;
    let obtain = env.static_method_id(parcel_class, "obtain", "()Landroid/os/Parcel;")?;
    let parcel = env.call_static_object(parcel_class, obtain, &[])?;
    if parcel.is_null() {
        return None;
    }
    let unmarshall = env.method_id(parcel_class, "unmarshall", "([BII)V")?;
    let bytes = env.new_byte_array(bytes_in.len() as i32)?;
    env.set_byte_array_region(bytes, 0, bytes_in);
    if !env.call_void(
        parcel,
        unmarshall,
        &[
            JValue { l: bytes },
            JValue { i: offset as i32 },
            JValue {
                i: (bytes_in.len() - offset) as i32,
            },
        ],
    ) {
        return None;
    }
    let reset = env.method_id(parcel_class, "setDataPosition", "(I)V")?;
    if !env.call_void(parcel, reset, &[JValue { i: 0 }]) {
        return None;
    }
    let intent_class = env.find_class("android/content/Intent")?;
    let creator_field =
        env.static_field_id(intent_class, "CREATOR", "Landroid/os/Parcelable$Creator;")?;
    let creator = env.static_object_field(intent_class, creator_field);
    if creator.is_null() {
        eprintln!("apphost: Intent.CREATOR is null");
        return None;
    }
    let creator_class = env.find_class("android/os/Parcelable$Creator")?;
    let create = env.method_id(
        creator_class,
        "createFromParcel",
        "(Landroid/os/Parcel;)Ljava/lang/Object;",
    )?;
    let intent = env.call_object(creator, create, &[JValue { l: parcel }]);
    if let Some(recycle) = env.method_id(parcel_class, "recycle", "()V") {
        env.call_void(parcel, recycle, &[]);
    }
    intent.filter(|intent| !intent.is_null())
}

fn set_activity_component(env: &JniEnv, intent: JObject, package: &str, target: &str) -> bool {
    let Some(intent_class) = env.find_class("android/content/Intent") else {
        return false;
    };
    let Some(set_class_name) = env.method_id(
        intent_class,
        "setClassName",
        "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
    ) else {
        return false;
    };
    let package = env.new_string(package);
    let target = env.new_string(target);
    env.call_object(
        intent,
        set_class_name,
        &[JValue { l: package }, JValue { l: target }],
    )
    .is_some()
}

fn handle_activity_start(env: &JniEnv, request: &ActivityRequestRecord) -> bool {
    let Some(_frame) = env.local_frame(64) else {
        return false;
    };
    #[cfg(any(target_arch = "aarch64", test))]
    if yandex_taxi_test::unavailable(&request.package, &request.class) {
        return false;
    }
    let intent = match unmarshall_activity_intent(env, &request.parcel, request.intent_offset) {
        Some(intent) => intent,
        None => {
            eprintln!(
                "apphost: cannot unmarshall the Intent for {}/{}",
                request.package, request.class
            );
            return false;
        }
    };
    // As on Android, the delivered Intent carries the resolved component,
    // including for an implicit VIEW. Keep the original data and extras.
    if !set_activity_component(env, intent, &request.package, &request.class) {
        return false;
    }
    let mut single_top = false;
    // Keep the launch parameters visible: PSB's unauthenticated restart loop
    // can originate either in its auto-logout/AppRestartRouter path or in an
    // ordinary navigation Intent, and the flags distinguish those sources.
    if let Some(intent_class) = env.find_class("android/content/Intent") {
        let flags = env
            .method_id(intent_class, "getFlags", "()I")
            .and_then(|method| env.call_int(intent, method, &[]))
            .unwrap_or(0);
        single_top = flags & 0x2000_0000 != 0; // FLAG_ACTIVITY_SINGLE_TOP
        let action = env
            .method_id(intent_class, "getAction", "()Ljava/lang/String;")
            .and_then(|method| env.call_object(intent, method, &[]))
            .and_then(|value| env.get_string(value));
        let is_app_start = env
            .method_id(intent_class, "hasExtra", "(Ljava/lang/String;)Z")
            .and_then(|method| {
                let key = env.new_string("IsAppStart");
                env.call_boolean(intent, method, &[JValue { l: key }])
            })
            .unwrap_or(false);
        println!(
            "apphost: startActivity {} intent flags={flags:#x} action={action:?} IsAppStart={is_app_start}",
            request.class
        );
    }
    let mut guard = HOSTED_ACTIVITY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = guard.as_mut() else {
        eprintln!(
            "apphost: startActivity for {}/{} arrived without a hosted activity",
            request.package, request.class
        );
        return false;
    };
    let Some(entry) = state
        .activities
        .iter()
        .find(|entry| entry.name == request.class)
        .cloned()
    else {
        eprintln!(
            "apphost: {} is not declared in the APK manifest",
            request.class
        );
        return false;
    };
    let thread = state.thread as JObject;
    let thread_class = state.thread_class as JClass;
    let (previous, forwarding) = launch_predecessor(&state.stack);
    let already_paused = forwarding || host_visibility::hidden();
    if let Some(previous) = previous {
        if entry.reuse_top || single_top {
            match deliver_top_intent(
                env,
                thread,
                thread_class,
                previous.record as JObject,
                intent,
                &request.class,
                &request.package,
                already_paused,
            ) {
                Some(true) => {
                    println!("apphost: delivered onNewIntent to {}", request.class);
                    return true;
                }
                Some(false) => {}
                None => {
                    eprintln!("apphost: cannot deliver onNewIntent to {}", request.class);
                    return false;
                }
            }
        }
        if !already_paused && !pause_activity(env, thread, thread_class, previous.record as JObject, false) {
            eprintln!("apphost: cannot pause the previous activity");
        }
    }
    let Some(record) = launch_hosted_activity(
        env,
        thread_class,
        thread,
        state.loaded_apk as JObject,
        state.app_info as JObject,
        &request.package,
        &request.class,
        entry.theme,
        entry.config_changes,
        &entry.meta,
        intent,
        false,
    ) else {
        // The transition failed after the previous activity was paused; put it
        // back in front rather than leaving the app with no resumed activity.
        if let Some(previous) = previous.filter(|_| !already_paused) {
            resume_existing_activity(env, thread, thread_class, previous.record as JObject);
        }
        return false;
    };
    if request.token != 0 && state.stack.iter().any(|r| r.token == request.token) {
        state.result_callers.insert(record.token, ActivityResultCaller {
            token: request.token,
            request_code: request.result,
            who: request.result_who.clone(),
        });
    }
    if record.finished_in_create {
        // Keep its token until the matching finish transaction is drained.
        // Its caller is paused (not stopped) and may receive a new intent first.
        state.stack.push(record);
        return true;
    }
    if host_visibility::hidden() {
        // A service may launch an activity while the task is off screen.
        // Leave the previous record stopped and stop the replacement too.
        host_visibility::stop(env, thread, thread_class, record.record as JObject);
    } else if let Some(previous) = previous {
        stop_activity(env, thread, thread_class, previous.record as JObject);
    }
    state.stack.push(record);
    let depth = state.stack.len();
    println!(
        "apphost: activity stack now {depth} deep; top={}",
        request.class
    );
    true
}

/// ActivityThread drains pendingResults on resume, before calling onResume.
/// Do not deliver directly to a stopped activity or guess the recipient from
/// the stack position: another activity may have launched in the meantime.
fn queue_activity_result(
    env: &JniEnv,
    record: JObject,
    caller: &ActivityResultCaller,
    request: &ActivityRequestRecord,
) -> Option<()> {
    let class = env.find_class("android/app/ActivityThread$ActivityClientRecord")?;
    let field = env.field_id(class, "pendingResults", "Ljava/util/List;")?;
    let intent = if request.intent_offset == 0 {
        std::ptr::null_mut()
    } else {
        unmarshall_activity_intent(env, &request.parcel, request.intent_offset)?
    };
    let who = caller.who.as_deref().map_or(std::ptr::null_mut(), |s| env.new_string(s));
    let info = env.find_class("android/app/ResultInfo")?;
    let ctor = env.method_id(info, "<init>", "(Ljava/lang/String;IILandroid/content/Intent;)V")?;
    let result = env.new_object(info, ctor, &[
        JValue { l: who },
        JValue { i: caller.request_code },
        JValue { i: request.result },
        JValue { l: intent },
    ])?;
    let mut list = env.object_field(record, field);
    if list.is_null() {
        list = new_instance(env, "java/util/ArrayList")?.1;
        env.set_object_field(record, field, list);
        if !env.exception_check() {
            return None;
        }
    }
    let add = env.method_id(env.find_class("java/util/List")?, "add", "(Ljava/lang/Object;)Z")?;
    env.call_boolean(list, add, &[JValue { l: result }])?.then_some(())
}

fn handle_activity_finish(env: &JniEnv, request: &ActivityRequestRecord) -> bool {
    let token = request.token;
    let Some(_frame) = env.local_frame(32) else {
        return false;
    };
    let mut guard = HOSTED_ACTIVITY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = guard.as_mut() else {
        return false;
    };
    let Some(index) = state.stack.iter().position(|record| record.token == token) else {
        eprintln!("apphost: finishActivity for unknown token {token}");
        return false;
    };
    let was_top = index + 1 == state.stack.len();
    let record = state.stack.remove(index);
    let thread = state.thread as JObject;
    let thread_class = state.thread_class as JClass;
    if was_top && !record.finished_in_create && !host_visibility::hidden()
        && !pause_activity(env, thread, thread_class, record.record as JObject, true)
    {
        eprintln!("apphost: cannot pause the finishing activity");
    }
    destroy_activity(env, thread, thread_class, record.record as JObject);
    forget_activity_token(record.token);
    env.delete_global_ref(record.record as JObject);
    if let Some(caller) = state.result_callers.remove(&token) {
        if let Some(parent) = state.stack.iter().find(|r| r.token == caller.token) {
            if queue_activity_result(env, parent.record as JObject, &caller, request).is_some() {
                println!("apphost: queued activity result for token {}", caller.token);
            } else {
                env.describe_exception();
                eprintln!("apphost: cannot queue activity result");
            }
        }
    }
    if was_top && !host_visibility::hidden() {
        if let Some(previous) = state.stack.last().copied() {
            if previous.finished_in_create {
                return true; // its queued finish will resume the caller
            }
            if resume_existing_activity(env, thread, thread_class, previous.record as JObject) {
                println!("apphost: activity finished; the previous one is resumed");
            } else {
                eprintln!("apphost: could not resume the previous activity");
            }
        }
    }
    true
}

/// Replay every activity transition the binder broker recorded since the last
/// message.
///
/// This runs on the main thread between `Looper.loopOnce` calls. It must not run
/// inside a dispatch: `handleLaunchActivity` creates a `Handler` and drives
/// `Activity` callbacks, and the framework expects those to happen from the
/// thread that owns the main `Looper`. Return true only if a successful
/// finish left no activity after processing the entire batch. An activity
/// can enqueue a replacement launch while it is being destroyed.
fn drain_activity_requests(env: &JniEnv, scratch: &mut [u8]) -> bool {
    let Some(take) = shim_symbol("__pengudroid_binder_take_activity_request") else {
        return false;
    };
    let mut finished = false;
    // SAFETY: the shim exports this exact signature.
    let take: unsafe extern "C" fn(*mut u8, usize, *mut usize) -> i32 =
        unsafe { std::mem::transmute(take) };
    loop {
        let mut len = 0usize;
        let rc = unsafe { take(scratch.as_mut_ptr(), scratch.len(), &mut len) };
        if rc != 0 {
            break;
        }
        if len == 0 || len > scratch.len() {
            continue;
        }
        let Some(request) = parse_activity_request(&scratch[..len]) else {
            eprintln!("apphost: malformed activity request record ({len} bytes)");
            continue;
        };
        match request.op {
            0 => {
                handle_activity_start(env, &request);
            }
            1 => {
                finished |= handle_activity_finish(env, &request);
            }
            other => eprintln!("apphost: unknown activity operation {other}"),
        }
    }
    if finished {
        let host = HOSTED_ACTIVITY.lock().unwrap_or_else(|e| e.into_inner());
        if host.as_ref().is_some_and(|state| state.stack.is_empty()) {
            println!("apphost: last activity finished");
            return true;
        }
    }
    drain_file_picks(env, scratch);
    false
}

/// Android result recipient captured from the startActivity transaction.
struct ActivityResultCaller {
    token: u64,
    request_code: i32,
    who: Option<String>,
}

/// A file selection in progress, waiting for the Qt host's reply.
struct FilePickState {
    client: crate::client::Client,
    caller: ActivityResultCaller,
}

static FILE_PICK: std::sync::Mutex<Option<FilePickState>> = std::sync::Mutex::new(None);

/// Dispatch the result to the original caller (which may be a fragment),
/// not whichever activity happens to be resumed when the picker closes.
fn deliver_file_pick_result(env: &JniEnv, caller: &ActivityResultCaller, path: Option<&str>) -> bool {
    let _frame = env.local_frame(32);
    let record_class = env.find_class("android/app/ActivityThread$ActivityClientRecord");
    let Some(record_class) = record_class else {
        return false;
    };
    let Some(activity_field) = env.field_id(record_class, "activity", "Landroid/app/Activity;")
    else {
        return false;
    };
    let activity = {
        let guard = HOSTED_ACTIVITY.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = guard.as_ref() else {
            return false;
        };
        let Some(record) = state.stack.iter().find(|r| r.token == caller.token) else {
            return false;
        };
        env.object_field(record.record as JObject, activity_field)
    };
    if activity.is_null() {
        eprintln!("apphost: file pick caller no longer exists");
        return false;
    };
    let intent_class = env.find_class("android/content/Intent");
    let activity_class = env.find_class("android/app/Activity");
    let (Some(intent_class), Some(activity_class)) = (intent_class, activity_class) else {
        return false;
    };
    let mut intent = std::ptr::null_mut();
    let mut result_code = 0; // Activity.RESULT_CANCELED
    if let Some(path) = path {
        let Some((_, result)) = new_instance(env, "android/content/Intent") else {
            return false;
        };
        intent = result;
        let build_uri = || {
            let file_class = env.find_class("java/io/File")?;
            let ctor = env.method_id(file_class, "<init>", "(Ljava/lang/String;)V")?;
            let file = env.new_object(
                file_class,
                ctor,
                &[JValue { l: env.new_string(path) }],
            )?;
            let uri_class = env.find_class("android/net/Uri")?;
            let from_file = env.static_method_id(
                uri_class, "fromFile", "(Ljava/io/File;)Landroid/net/Uri;",
            )?;
            env.call_static_object(uri_class, from_file, &[JValue { l: file }])
        };
        let Some(uri) = attachment_provider::uri(env, path).or_else(build_uri) else {
            env.describe_exception();
            return false;
        };
        let Some(set_data) = env.method_id(
            intent_class,
            "setData",
            "(Landroid/net/Uri;)Landroid/content/Intent;",
        ) else {
            return false;
        };
        if env.call_object(intent, set_data, &[JValue { l: uri }]).is_none() {
            env.describe_exception();
            return false;
        }
        result_code = -1; // Activity.RESULT_OK
    }
    let Some(on_result) = env.method_id(
        activity_class,
        "dispatchActivityResult",
        "(Ljava/lang/String;IILandroid/content/Intent;Ljava/lang/String;)V",
    ) else {
        return false;
    };
    let who = caller.who.as_deref().map_or(std::ptr::null_mut(), |s| env.new_string(s));
    let delivered = env.call_void(
        activity,
        on_result,
        &[
            JValue { l: who },
            JValue { i: caller.request_code },
            JValue { i: result_code },
            JValue { l: intent },
            JValue { l: env.new_string("pengudroidFilePicker") },
        ],
    );
    if delivered {
        println!(
            "apphost: file pick result delivered (request={}, result={result_code})",
            caller.request_code
        );
    } else {
        env.describe_exception();
        eprintln!("apphost: dispatchActivityResult threw");
    }
    delivered
}

/// Take a recorded file-selection request from the binder shim, if any.
/// The record includes the original destination and request code.
fn take_file_pick_request() -> Option<(ActivityResultCaller, String, String)> {
    let take = shim_symbol("__pengudroid_binder_take_file_pick_request")?;
    // SAFETY: the shim exports this exact signature.
    let take: unsafe extern "C" fn(*mut u8, usize, *mut usize) -> i32 =
        unsafe { std::mem::transmute(take) };
    let mut buffer = [0u8; 2048];
    let mut len = 0usize;
    // SAFETY: `buffer` is `buffer.len()` writable bytes and `len` is valid.
    if unsafe { take(buffer.as_mut_ptr(), buffer.len(), &mut len) } != 0
        || !(24..=buffer.len()).contains(&len)
    {
        return None;
    }
    let bytes = &buffer[..len];
    let token = u64::from_ne_bytes(bytes[0..8].try_into().ok()?);
    let request_code = i32::from_ne_bytes(bytes[8..12].try_into().ok()?);
    let action_len = u32::from_ne_bytes(bytes[12..16].try_into().ok()?) as usize;
    let mime_len = u32::from_ne_bytes(bytes[16..20].try_into().ok()?) as usize;
    let who_len = u32::from_ne_bytes(bytes[20..24].try_into().ok()?);
    let action_end = 24usize.checked_add(action_len)?;
    let mime_end = action_end.checked_add(mime_len)?;
    let who = if who_len == u32::MAX {
        None
    } else {
        let who_end = mime_end.checked_add(who_len as usize)?;
        Some(String::from_utf8_lossy(bytes.get(mime_end..who_end)?).into_owned())
    };
    Some((
        ActivityResultCaller { token, request_code, who },
        String::from_utf8_lossy(bytes.get(24..action_end)?).into_owned(),
        String::from_utf8_lossy(bytes.get(action_end..mime_end)?).into_owned(),
    ))
}

/// Files from the host picker are imports, not private app data. Keep a
/// package-local copy that remains available for an asynchronous upload.
fn file_pick_destination_dir() -> Option<std::path::PathBuf> {
    let data = GUEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    attachment_provider::picked_directory(&data)
}

/// The data directory of the bound guest, published once by `bind_application`.
static GUEST_DATA_DIR: std::sync::Mutex<Option<std::path::PathBuf>> =
    std::sync::Mutex::new(None);

/// Serve file selections recorded by the binder shim.
///
/// Runs on the main thread between `Looper.loopOnce` calls, like the activity
/// transitions. A request is forwarded to the Qt host through the daemon and
/// then polled for its answer, so the main Looper is never blocked.
fn drain_file_picks(env: &JniEnv, scratch: &mut [u8]) {
    let _ = scratch;
    probe_file_pick_once(env);
    // 1. A finished selection: copy the file into the guest's storage and
    //    deliver the result to the resumed activity. The wait is bounded so
    //    the main Looper keeps running between ticks.
    if let Some((caller, outcome)) = poll_file_pick_result() {
        let path = match (&outcome, file_pick_destination_dir()) {
            (Ok(source), Some(dir)) => match copy_picked_file(source, &dir) {
                Ok(destination) => Some(destination),
                Err(error) => {
                    eprintln!("apphost: file pick copy failed: {error}");
                    None
                }
            },
            (Ok(source), None) => {
                eprintln!("apphost: file pick: no guest storage for {source}");
                None
            }
            (Err(()), _) => None,
        };
        deliver_file_pick_result(env, &caller, path.as_deref());
        return;
    }

    // 2. A new request from the guest.
    if FILE_PICK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some()
    {
        return;
    }
    if max_camera::tick(env) {
        return;
    }
    let Some((caller, action, mime)) = take_file_pick_request() else {
        return;
    };
    if let Some(client) = request_host_file_pick(&action, &mime) {
        *FILE_PICK.lock().unwrap_or_else(|e| e.into_inner()) = Some(FilePickState { client, caller });
    }
}

fn request_host_file_pick(action: &str, mime: &str) -> Option<crate::client::Client> {
    let Some(surface_id) = ["PENGUDROID_LAST_SURFACE_ID", "PENGUDROID_SURFACE_ID"]
        .iter()
        .find_map(|key| std::env::var(key).ok().and_then(|v| v.parse::<u32>().ok()))
    else {
        eprintln!("apphost: file pick request has no surface to show the picker on");
        return None;
    };
    // The daemon routes the result to the connection that asked, so the
    // request and the result share one connection. Its request/reply phase is
    // over by the time the unsolicited result arrives, so nothing interleaves.
    let client = match crate::client::Client::connect()
        .and_then(|c| c.handshake(pengudroid_proto::Role::Cli).map(|_| c))
    {
        Ok(client) => client,
        Err(error) => {
            eprintln!("apphost: file pick request cannot reach the daemon: {error}");
            return None;
        }
    };
    println!("apphost: file pick request action={action} mime={mime} surface={surface_id}");
    match client.request(&pengudroid_proto::Message::FilePickRequest {
        surface_id,
        action: action.to_owned(),
        mime: mime.to_owned(),
    }) {
        Ok((pengudroid_proto::Message::Ack, _)) => return Some(client),
        Ok((other, _)) => eprintln!("apphost: file pick request rejected: {:?}", other.kind()),
        Err(error) => eprintln!("apphost: file pick request failed: {error}"),
    }
    None
}

/// `PENGUDROID_PROBE_FILE_PICK=1`: once the first activity is resumed, call
/// the real `Activity.startActivityForResult(ACTION_OPEN_DOCUMENT)` so the
/// whole picker chain is exercised without a purpose-built APK. The result
/// arrives through the ordinary `onActivityResult` path.
fn probe_file_pick_once(env: &JniEnv) {
    static ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    static STARTED_AT: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    if std::env::var_os("PENGUDROID_PROBE_FILE_PICK").is_none()
        || !ARMED.load(std::sync::atomic::Ordering::Acquire)
    {
        return;
    }
    let started = STARTED_AT.get_or_init(std::time::Instant::now);
    if started.elapsed() < std::time::Duration::from_secs(3) {
        return;
    }
    let _frame = env.local_frame(32);
    let record_class = env.find_class("android/app/ActivityThread$ActivityClientRecord");
    let Some(record_class) = record_class else { return };
    let Some(activity_field) = env.field_id(record_class, "activity", "Landroid/app/Activity;")
    else {
        return;
    };
    let activity = {
        let guard = HOSTED_ACTIVITY.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = guard.as_ref() else { return };
        let Some(record) = state.stack.last() else { return };
        env.object_field(record.record as JObject, activity_field)
    };
    if activity.is_null() {
        return;
    }
    let Some((intent_class, intent)) = new_instance(env, "android/content/Intent") else {
        return;
    };
    let Some(set_action) = env.method_id(
        intent_class,
        "setAction",
        "(Ljava/lang/String;)Landroid/content/Intent;",
    ) else {
        return;
    };
    let Some(set_type) = env.method_id(
        intent_class,
        "setType",
        "(Ljava/lang/String;)Landroid/content/Intent;",
    ) else {
        return;
    };
    let action = env.new_string("android.intent.action.OPEN_DOCUMENT");
    let mime = env.new_string("*/*");
    if env.call_object(intent, set_action, &[JValue { l: action }]).is_none()
        || env.call_object(intent, set_type, &[JValue { l: mime }]).is_none()
    {
        env.describe_exception();
        eprintln!("apphost: file pick probe cannot build the Intent");
        ARMED.store(false, std::sync::atomic::Ordering::Release);
        return;
    }
    let Some(activity_class) = env.find_class("android/app/Activity") else {
        return;
    };
    let Some(start) = env.method_id(
        activity_class,
        "startActivityForResult",
        "(Landroid/content/Intent;I)V",
    ) else {
        return;
    };
    ARMED.store(false, std::sync::atomic::Ordering::Release);
    println!("apphost: file pick probe calling startActivityForResult(OPEN_DOCUMENT, */*)");
    if !env.call_void(activity, start, &[JValue { l: intent }, JValue { i: 4242 }]) {
        env.describe_exception();
        eprintln!("apphost: file pick probe threw");
    }
}

/// Read the pending `FilePickResult` without blocking.
/// `Some(Ok(path))` on a selection, `Some(Err(()))` on cancellation, `None`
/// while the picker is still open.
fn poll_file_pick_result() -> Option<(ActivityResultCaller, Result<String, ()>)> {
    let mut guard = FILE_PICK.lock().unwrap_or_else(|e| e.into_inner());
    let result = poll_host_file_pick(&guard.as_ref()?.client)?;
    Some((guard.take()?.caller, result))
}

fn poll_host_file_pick(client: &crate::client::Client) -> Option<Result<String, ()>> {
    let message = match client.poll_message() {
        Ok(message) => message,
        Err(error) => {
            if error.contains("temporarily unavailable") || error.contains("WouldBlock") {
                return None;
            }
            eprintln!("apphost: file pick result connection failed: {error}");
            return Some(Err(()));
        }
    };
    Some(match message {
        pengudroid_proto::Message::FilePickResult { path, .. } if !path.is_empty() => Ok(path),
        pengudroid_proto::Message::FilePickResult { .. } => Err(()),
        other => {
            eprintln!("apphost: unexpected file pick reply: {:?}", other.kind());
            Err(())
        }
    })
}

/// Allocate a batch understood by the Java AttachmentProvider: <pid>-<tick>.
fn create_picked_batch(dir: &std::path::Path) -> Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let batch = dir.join(format!("{}-{}", std::process::id(), monotonic_ms()));
    std::fs::create_dir(&batch).map_err(|e| format!("cannot create {}: {e}", batch.display()))?;
    Ok(batch)
}

/// Retain the original filename without overwriting an earlier selection.
fn copy_picked_file(source: &str, dir: &std::path::Path) -> Result<String, String> {
    let source_path = std::path::Path::new(source);
    let name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{source} has no file name"))?;
    let batch = create_picked_batch(dir)?;
    let destination = batch.join(name);
    if let Err(e) = std::fs::copy(source_path, &destination) {
        let _ = std::fs::remove_file(&destination);
        let _ = std::fs::remove_dir(&batch);
        return Err(format!("{} -> {}: {e}", source, destination.display()));
    }
    Ok(destination.display().to_string())
}

/// Take the fault-handler slot right before the first frame is produced.
///
/// ART installs its own handler lazily; installing here, immediately before the
/// loop starts, is the last chance to own the slot before the crash site.
fn install_crash_handler() {
    if std::env::var_os("PENGUDROID_CRASH_BT").is_none() {
        return;
    }
    let Some(f) = shim_symbol("__pengudroid_install_crash_handler") else {
        return;
    };
    let install: unsafe extern "C" fn() = unsafe { std::mem::transmute(f) };
    unsafe { install() };
    println!("apphost: installed the fault handler before Looper.loop()");
    if std::env::var_os("PENGUDROID_CRASH_SELFTEST").is_some() {
        println!("apphost: crash self-test: dereferencing null");
        unsafe { std::ptr::write_volatile(std::ptr::null_mut::<u8>(), 1) };
        println!("apphost: crash self-test did NOT fault");
    }
}

/// How long the service thread sleeps between queue polls.
const SERVICE_POLL_MS: u64 = 100;
/// One broker record: a 20-byte header, two names, and the raw transaction.
const SERVICE_RECORD_CAP: usize = 8192;

/// One `startService`/`bindService` request popped from the binder broker.
struct ServiceRequest {
    package: String,
    class: String,
    /// Zero for a start, otherwise the single-use IServiceConnection route.
    route: i32,
    /// The transaction's data buffer, and where the `Intent` starts in it.
    ///
    /// The Intent is what carries the action (`Service.onBind` branches on it)
    /// and the extras (`onStartCommand` reads `should_start_foreground_extra`),
    /// so it is unmarshalled with the framework's own `Parcel.unmarshall`
    /// rather than rebuilt from the component name.
    parcel: Vec<u8>,
    intent_offset: usize,
}

/// `__pengudroid_binder_take_service_request_v2`'s signature.
type TakeServiceRequest = unsafe extern "C" fn(*mut u8, usize, *mut usize) -> i32;

/// The host's miniature `ActiveServices`.
///
/// On a device the sequence is: `ActivityManagerService.startService` registers
/// the service, "bring up" posts `ActivityThread$H.CREATE_SERVICE`, the app
/// calls `handleCreateService`, and `ActiveServices` later publishes the
/// `IServiceConnection` callback (`connected`) after the app's `publishService`.
/// There is no system server here, so the two `IActivityManager` transactions the
/// app makes are answered and recorded by the binder broker
/// (`binder::note_service_request`); this type does the rest in-process over JNI.
struct ServiceHost {
    env: JniEnv,
    thread: JObject,
    thread_class: JClass,
    app_info: JObject,
    compat: JObject,
    take: TakeServiceRequest,
    /// Services created here, keyed by class name, with the `IBinder` token
    /// `handleCreateService` filed them under. The references are local refs on
    /// the service thread, which stays attached to the VM for its whole life, so
    /// they remain valid.
    created: Vec<(String, JObject, JObject)>,
}

impl ServiceHost {
    fn new(env: JniEnv, thread: JObject, take: TakeServiceRequest) -> Option<Self> {
        let thread_class = env.find_class("android/app/ActivityThread")?;
        let data_field = env.field_id(
            thread_class,
            "mBoundApplication",
            "Landroid/app/ActivityThread$AppBindData;",
        )?;
        let data = env.object_field(thread, data_field);
        if data.is_null() {
            eprintln!("service: ActivityThread.mBoundApplication is null");
            return None;
        }
        let bind_class = env.find_class("android/app/ActivityThread$AppBindData")?;
        let loaded_apk = env.object_field(
            data,
            env.field_id(bind_class, "info", "Landroid/app/LoadedApk;")?,
        );
        let compat = env.object_field(
            data,
            env.field_id(
                bind_class,
                "compatInfo",
                "Landroid/content/res/CompatibilityInfo;",
            )?,
        );
        if loaded_apk.is_null() {
            eprintln!("service: AppBindData.info is null (no LoadedApk)");
            return None;
        }
        let apk_class = env.find_class("android/app/LoadedApk")?;
        let app_info = env.object_field(
            loaded_apk,
            env.field_id(
                apk_class,
                "mApplicationInfo",
                "Landroid/content/pm/ApplicationInfo;",
            )?,
        );
        if app_info.is_null() {
            eprintln!("service: LoadedApk.mApplicationInfo is null");
            return None;
        }
        Some(Self {
            env,
            thread,
            thread_class,
            app_info,
            compat,
            take,
            created: Vec::new(),
        })
    }

    /// Pop one request; `None` when the queue is empty.
    fn take_request(&self) -> Option<ServiceRequest> {
        let mut buf = vec![0u8; SERVICE_RECORD_CAP];
        let mut len = 0usize;
        let rc = unsafe { (self.take)(buf.as_mut_ptr(), buf.len(), &mut len) };
        if rc != 0 {
            return None;
        }
        let len = len.min(buf.len());
        let record = &buf[..len];
        if record.len() < 20 {
            return None;
        }
        let word = |i: usize| -> usize {
            u32::from_ne_bytes([
                record[i * 4],
                record[i * 4 + 1],
                record[i * 4 + 2],
                record[i * 4 + 3],
            ]) as usize
        };
        let route = word(0) as i32;
        let package_len = word(1);
        let class_len = word(2);
        let intent_offset = word(3);
        let parcel_len = word(4);
        let mut at = 20usize;
        if at + package_len + class_len + parcel_len > record.len() {
            return None;
        }
        let package = String::from_utf8_lossy(&record[at..at + package_len]).into_owned();
        at += package_len;
        let class = String::from_utf8_lossy(&record[at..at + class_len]).into_owned();
        at += class_len;
        let parcel = record[at..at + parcel_len].to_vec();
        if package.is_empty() || class.is_empty() {
            return None;
        }
        Some(ServiceRequest {
            package,
            class,
            route,
            parcel,
            intent_offset,
        })
    }

    fn dispatch(&mut self, request: ServiceRequest) {
        let binder = self.handle_request(&request);
        if request.route == 0 {
            return;
        }
        match service_connections::complete(
            &self.env,
            request.route,
            || self.component_name(&request),
            binder,
        ) {
            Some(true) => println!("service: connected one binding for {}", request.class),
            Some(false) => {} // cancelled or no binder
            None => eprintln!("service: failed to deliver connection for {}", request.class),
        }
    }

    fn handle_request(&mut self, request: &ServiceRequest) -> Option<JObject> {
        if request.package == "com.android.vending" {
            // Billing is hosted by the broker rather than an in-app Service.
            return self
                .service_manager_binder(BILLING_SERVICE_NAME)
                .filter(|b| !b.is_null());
        }
        let intent = self.request_intent(request)?;
        let (service, token) = self.ensure_service(request, intent)?;
        if request.route == 0 {
            // Service.onStartCommand must run on the main thread.
            if self.post_service_args(token, intent) {
                println!("service: posted SERVICE_ARGS for {}", request.class);
            } else {
                eprintln!("service: could not post SERVICE_ARGS for {}", request.class);
            }
            return None;
        }
        let service_class = self.env.find_class("android/app/Service")?;
        let on_bind = self.env.method_id(
            service_class,
            "onBind",
            "(Landroid/content/Intent;)Landroid/os/IBinder;",
        )?;
        let binder = self
            .env
            .call_object(service, on_bind, &[JValue { l: intent }])?;
        if binder.is_null() {
            println!("service: {}.onBind returned null", request.class);
            return None;
        }
        println!("service: {}.onBind returned a binder", request.class);
        Some(binder)
    }

    /// Bind one Telecom service without posting to unrelated ServiceDispatchers.
    fn bind_telecom(&mut self, class: String) {
        let name = class.clone();
        let binder = (|| {
            let request = ServiceRequest {
                package: APP_PACKAGE.get()?.to_string(),
                class,
                route: 0, // Telecom delivers through its own bind_complete.
                parcel: Vec::new(),
                intent_offset: 0,
            };
            let intent = self.component_intent(&request)?;
            let intent_class = self.env.find_class("android/content/Intent")?;
            let set_action = self.env.method_id(intent_class, "setAction", "(Ljava/lang/String;)Landroid/content/Intent;")?;
            let action = self.env.new_string("android.telecom.ConnectionService");
            self.env.call_object(intent, set_action, &[JValue { l: action }])?;
            let (service, _) = self.ensure_service(&request, intent)?;
            let service_class = self.env.find_class("android/app/Service")?;
            let bind = self.env.method_id(service_class, "onBind", "(Landroid/content/Intent;)Landroid/os/IBinder;")?;
            self.env.call_object(service, bind, &[JValue { l: intent }])
        })().unwrap_or(std::ptr::null_mut());
        telecom::bind_complete(&self.env, &name, binder);
    }

    /// The `Intent` the app sent with the request, unmarshalled from the
    /// transaction's own bytes.
    ///
    /// Rebuilding it from the component name loses the action (`onBind` returns
    /// null for an unknown action — which is exactly what NewPipe did) and the
    /// extras (`onStartCommand` would take its "useless intent" path).
    fn request_intent(&self, request: &ServiceRequest) -> Option<JObject> {
        if !request.parcel.is_empty()
            && request.intent_offset > 0
            && request.intent_offset < request.parcel.len()
        {
            // The broker reads the API-37 AIDL prefix and points directly at
            // the start of Intent.writeToParcel, after the presence word.
            if let Some(intent) = self.unmarshall_intent(request, request.intent_offset) {
                return Some(intent);
            }
            eprintln!(
                "service: cannot unmarshall the Intent of {}; using a bare one",
                request.class
            );
        }
        self.component_intent(request)
    }

    fn unmarshall_intent(&self, request: &ServiceRequest, intent_offset: usize) -> Option<JObject> {
        let parcel_class = self.env.find_class("android/os/Parcel")?;
        // `unmarshall` is an *instance* method in this framework (`obtain()`
        // first, then `unmarshall(bytes, offset, length)`); there is no static
        // `Parcel.unmarshall(...)` overload.
        let obtain = self
            .env
            .static_method_id(parcel_class, "obtain", "()Landroid/os/Parcel;")?;
        let parcel = self.env.call_static_object(parcel_class, obtain, &[])?;
        if parcel.is_null() {
            return None;
        }
        let unmarshall = self.env.method_id(parcel_class, "unmarshall", "([BII)V")?;
        let bytes = self.env.new_byte_array(request.parcel.len() as i32)?;
        self.env.set_byte_array_region(bytes, 0, &request.parcel);
        let offset = intent_offset as i32;
        let length = (request.parcel.len() - intent_offset) as i32;
        if !self.env.call_void(
            parcel,
            unmarshall,
            &[
                JValue { l: bytes },
                JValue { i: offset },
                JValue { i: length },
            ],
        ) {
            return None;
        }
        if let Some(reset) = self.env.method_id(parcel_class, "setDataPosition", "(I)V") {
            self.env.call_void(parcel, reset, &[JValue { i: 0 }]);
        }
        let intent_class = self.env.find_class("android/content/Intent")?;
        let creator_field =
            self.env
                .static_field_id(intent_class, "CREATOR", "Landroid/os/Parcelable$Creator;")?;
        let creator = self.env.static_object_field(intent_class, creator_field);
        if creator.is_null() {
            eprintln!("service: Intent.CREATOR is null");
            return None;
        }
        let creator_class = self.env.find_class("android/os/Parcelable$Creator")?;
        let create = self.env.method_id(
            creator_class,
            "createFromParcel",
            "(Landroid/os/Parcel;)Ljava/lang/Object;",
        )?;
        let intent = self
            .env
            .call_object(creator, create, &[JValue { l: parcel }])?;
        if intent.is_null() {
            return None;
        }
        if let Some(to_string) =
            self.env
                .method_id(intent_class, "toString", "()Ljava/lang/String;")
        {
            if let Some(text) = self
                .env
                .call_object(intent, to_string, &[])
                .and_then(|s| self.env.get_string(s))
            {
                let shown: String = text.chars().take(400).collect();
                println!(
                    "service: {} intent = {}",
                    request.class,
                    shown.replace('\n', " ")
                );
            }
        }
        Some(intent)
    }

    /// Create the service once and return its instance and token.
    fn ensure_service(
        &mut self,
        request: &ServiceRequest,
        intent: JObject,
    ) -> Option<(JObject, JObject)> {
        if let Some((_, service, token)) = self
            .created
            .iter()
            .find(|(name, _, _)| name == &request.class)
        {
            return Some((*service, *token));
        }
        let info = self.service_info(request)?;
        // A token only has to be a stable `IBinder`; `handleCreateService` uses it
        // as the key in `ActivityThread.mServices`.
        let token = new_instance(&self.env, "android/os/Binder").map(|(_, b)| b)?;
        let (data_class, data) =
            new_instance(&self.env, "android/app/ActivityThread$CreateServiceData")?;
        self.set_field(
            data_class,
            data,
            "info",
            "Landroid/content/pm/ServiceInfo;",
            info,
        );
        self.set_field(
            data_class,
            data,
            "compatInfo",
            "Landroid/content/res/CompatibilityInfo;",
            self.compat,
        );
        self.set_field(data_class, data, "token", "Landroid/os/IBinder;", token);
        self.set_field(
            data_class,
            data,
            "intent",
            "Landroid/content/Intent;",
            intent,
        );

        println!("service: creating {}", request.class);
        let _ = std::io::Write::flush(&mut std::io::stdout());
        if !self.post_create_service(data) {
            return None;
        }
        // `handleCreateService` runs on the main thread now, so wait for it to
        // publish the instance in `mServices`. It is quick (no I/O), but the
        // main thread may be busy with a traversal, so allow a few seconds.
        for _ in 0..250 {
            if let Some(service) = self.service_for_token(token) {
                if !service.is_null() {
                    println!("service: created {}", request.class);
                    self.created.push((request.class.clone(), service, token));
                    return Some((service, token));
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        eprintln!(
            "service: {} never appeared in ActivityThread.mServices",
            request.class
        );
        None
    }

    /// Send `ActivityThread$H.CREATE_SERVICE` so the framework creates the
    /// service on the main thread.
    ///
    /// This is not optional: `handleCreateService` instantiates the service (and
    /// runs `onCreate`), and a `Service` that touches `new Handler()` there needs
    /// a `Looper`. NewPipe's `PlayerService` does exactly that through
    /// `MediaBrowserServiceCompat`, so calling `handleCreateService` from this
    /// thread fails with "Can't create handler inside thread that has not called
    /// Looper.prepare()". `H` is the message the app's own binder thread posts.
    fn post_create_service(&self, data: JObject) -> bool {
        self.post_to_h("CREATE_SERVICE", data)
    }

    /// `ActivityThread$H.SERVICE_ARGS`: run `Service.onStartCommand` on the main
    /// thread with the intent the app asked for.
    fn post_service_args(&self, token: JObject, intent: JObject) -> bool {
        let Some((data_class, data)) =
            new_instance(&self.env, "android/app/ActivityThread$ServiceArgsData")
        else {
            eprintln!("service: ActivityThread$ServiceArgsData not found");
            return false;
        };
        self.set_field(data_class, data, "token", "Landroid/os/IBinder;", token);
        self.set_field(data_class, data, "args", "Landroid/content/Intent;", intent);
        // Nothing here calls `stopSelfResult`, the only caller of these two.
        if let Some(id) = self.env.field_id(data_class, "startId", "I") {
            self.env.set_int_field(data, id, 1);
        }
        if let Some(id) = self.env.field_id(data_class, "flags", "I") {
            self.env.set_int_field(data, id, 0);
        }
        self.post_to_h("SERVICE_ARGS", data)
    }

    /// Post a `Message` to `ActivityThread.mH`, the app's main-thread handler.
    fn post_to_h(&self, what_field: &str, data: JObject) -> bool {
        match crate::main_dispatch::post_to_h(&self.env, self.thread, what_field, data) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("service: cannot post {what_field}: {error}");
                false
            }
        }
    }

    fn set_field(&self, class: JClass, obj: JObject, field: &str, sig: &str, value: JObject) {
        match self.env.field_id(class, field, sig) {
            Some(id) => self.env.set_object_field(obj, id, value),
            None => eprintln!("service: field {field} not found"),
        }
    }

    /// Build the `ServiceInfo` `handleCreateService` needs.
    ///
    /// There is no package manager to ask (`IPackageManager.getServiceInfo` is
    /// not answered by the broker), so only the fields the lifecycle actually
    /// reads are filled in: the class name, the package, and the same
    /// `ApplicationInfo` the bound `LoadedApk` holds — which is what makes
    /// `getPackageInfoNoCheck` reuse the app's existing `LoadedApk` instead of
    /// building a second one with no class loader.
    fn service_info(&self, request: &ServiceRequest) -> Option<JObject> {
        let (class, info) = new_instance(&self.env, "android/content/pm/ServiceInfo")?;
        self.set_field(
            class,
            info,
            "name",
            "Ljava/lang/String;",
            self.env.new_string(&request.class),
        );
        self.set_field(
            class,
            info,
            "packageName",
            "Ljava/lang/String;",
            self.env.new_string(&request.package),
        );
        self.set_field(
            class,
            info,
            "applicationInfo",
            "Landroid/content/pm/ApplicationInfo;",
            self.app_info,
        );
        if let Some(id) = self.env.field_id(class, "exported", "Z") {
            self.env.set_boolean_field(info, id, true);
        }
        if let Some(id) = self.env.field_id(class, "enabled", "Z") {
            self.env.set_boolean_field(info, id, true);
        }
        Some(info)
    }

    fn component_intent(&self, request: &ServiceRequest) -> Option<JObject> {
        let (class, intent) = new_instance(&self.env, "android/content/Intent")?;
        let set = self.env.method_id(
            class,
            "setClassName",
            "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
        )?;
        let package = self.env.new_string(&request.package);
        let name = self.env.new_string(&request.class);
        let out =
            self.env
                .call_object(intent, set, &[JValue { l: package }, JValue { l: name }])?;
        if out.is_null() {
            return None;
        }
        Some(intent)
    }

    /// Resolve a broker-hosted service through the framework's
    /// `ServiceManager.getService`, which lands on the shim's handle-0
    /// `IServiceManager.getService` and comes back as a `BinderProxy` for the
    /// hosted handle.
    fn service_manager_binder(&self, name: &str) -> Option<JObject> {
        let sm = self.env.find_class("android/os/ServiceManager")?;
        let get = self.env.static_method_id(
            sm,
            "getService",
            "(Ljava/lang/String;)Landroid/os/IBinder;",
        )?;
        self.env.call_static_object(
            sm,
            get,
            &[JValue {
                l: self.env.new_string(name),
            }],
        )
    }

    fn component_name(&self, request: &ServiceRequest) -> Option<JObject> {
        let class = self.env.find_class("android/content/ComponentName")?;
        let ctor =
            self.env
                .method_id(class, "<init>", "(Ljava/lang/String;Ljava/lang/String;)V")?;
        let package = self.env.new_string(&request.package);
        let name = self.env.new_string(&request.class);
        self.env
            .new_object(class, ctor, &[JValue { l: package }, JValue { l: name }])
    }

    fn service_for_token(&self, token: JObject) -> Option<JObject> {
        let field = self
            .env
            .field_id(self.thread_class, "mServices", "Landroid/util/ArrayMap;")?;
        let map = self.env.object_field(self.thread, field);
        if map.is_null() {
            return None;
        }
        let map_class = self.env.find_class("android/util/ArrayMap")?;
        let get = self
            .env
            .method_id(map_class, "get", "(Ljava/lang/Object;)Ljava/lang/Object;")?;
        self.env.call_object(map, get, &[JValue { l: token }])
    }

}

/// Act on the `startService`/`bindService` requests the binder broker records.
///
/// The app makes those calls while the main thread is inside `Looper.loop()`, so
/// they cannot be handled inline; this thread owns the service lifecycle the way
/// `system_server` would, and the framework posts the `ServiceConnection`
/// callbacks back to the main thread itself.
fn spawn_service_host(env: &JniEnv) {
    let Some(vm) = env.get_java_vm() else {
        return;
    };
    let Some(sym) = shim_symbol("__pengudroid_binder_take_service_request_v2") else {
        eprintln!("service: the binder broker has no service request queue");
        return;
    };
    // SAFETY: the shim exports the function with exactly this signature.
    let take: TakeServiceRequest = unsafe { std::mem::transmute(sym) };
    let vm_addr = vm as usize;
    std::thread::spawn(move || {
        let vm = vm_addr as *mut c_void;
        let Some(env) = attach_current_thread(vm) else {
            return;
        };
        // `loop_forever` runs right after the bind, but `ActivityThread` publishes
        // itself before then; poll briefly so a race cannot lose every request.
        let mut thread = std::ptr::null_mut();
        for _ in 0..100 {
            if let Some(current) = current_activity_thread(&env) {
                if !current.is_null() {
                    thread = current;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if thread.is_null() {
            eprintln!("service: ActivityThread.currentActivityThread() is null");
            return;
        }
        let Some(mut host) = ServiceHost::new(env, thread, take) else {
            return;
        };
        println!("service: watching the binder broker for startService/bindService");
        loop {
            while let Some(class) = telecom::take_bind() {
                host.bind_telecom(class);
            }
            while let Some(request) = host.take_request() {
                host.dispatch(request);
            }
            std::thread::sleep(std::time::Duration::from_millis(SERVICE_POLL_MS));
        }
    });
}

/// Forward compositor input into the app's window.
///
/// The gleshim subscribes to the daemon's seat and queues events; this thread
/// drains that queue and turns each one into a `MotionEvent` delivered through
/// `ViewRootImpl.dispatchInputEvent`, which is the same entry point the input
/// channel uses on a device.
/// Detect display/window size changes after launch. A rotation can resize an
/// existing ViewRoot without creating a new BLASTBufferQueue, so revisit the
/// SurfaceView constraints only when the root geometry actually changes.
fn refresh_surface_views_after_resize(env: &JniEnv, previous: &mut Option<Vec<(i32, i32)>>) {
    let Some(wmg_class) = env.find_class("android/view/WindowManagerGlobal") else {
        return;
    };
    let (Some(get_instance), Some(roots_field)) = (
        env.static_method_id(
            wmg_class,
            "getInstance",
            "()Landroid/view/WindowManagerGlobal;",
        ),
        env.field_id(wmg_class, "mRoots", "Ljava/util/ArrayList;"),
    ) else {
        return;
    };
    let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
        return;
    };
    let roots = env.object_field(wmg, roots_field);
    if roots.is_null() {
        return;
    }
    let Some(list_class) = env.find_class("java/util/ArrayList") else {
        return;
    };
    let (Some(size_method), Some(get_method)) = (
        env.method_id(list_class, "size", "()I"),
        env.method_id(list_class, "get", "(I)Ljava/lang/Object;"),
    ) else {
        return;
    };
    let Some(root_class) = env.find_class("android/view/ViewRootImpl") else {
        return;
    };
    let (Some(width_field), Some(height_field)) = (
        env.field_id(root_class, "mWidth", "I"),
        env.field_id(root_class, "mHeight", "I"),
    ) else {
        return;
    };
    let count = env.call_int(roots, size_method, &[]).unwrap_or(0).max(0);
    let mut sizes = Vec::with_capacity(count as usize);
    for index in 0..count {
        let Some(root) = env.call_object(roots, get_method, &[JValue { i: index }]) else {
            continue;
        };
        if root.is_null() {
            continue;
        }
        sizes.push((
            env.int_field(root, width_field),
            env.int_field(root, height_field),
        ));
    }
    let changed = previous.as_ref().is_some_and(|old| old != &sizes);
    *previous = Some(sizes);
    if changed {
        println!("apphost: root geometry changed; refreshing SurfaceView constraints");
        report_surface_views(env, false);
    }
}

type SurfaceInputHook = unsafe extern "C" fn(u32);

struct HostedInputSubscription {
    surface_id: u32,
    release: SurfaceInputHook,
}

impl HostedInputSubscription {
    fn acquire() -> Option<Self> {
        // Qt sends input to the daemon's early root surface. Its lifetime is
        // that of this input pump, not of any particular Android EGLSurface.
        std::env::var_os("PENGUDROID_QT_HOST")?;
        let surface_id = std::env::var("PENGUDROID_SURFACE_ID").ok()?.parse().ok()?;
        if surface_id == 0 {
            return None;
        }
        let acquire = shim_symbol("pengudroid_input_acquire_surface")?;
        let release = shim_symbol("pengudroid_input_release_surface")?;
        unsafe {
            let acquire: SurfaceInputHook = std::mem::transmute(acquire);
            let release: SurfaceInputHook = std::mem::transmute(release);
            acquire(surface_id);
            Some(Self { surface_id, release })
        }
    }
}

impl Drop for HostedInputSubscription {
    fn drop(&mut self) {
        unsafe { (self.release)(self.surface_id) };
    }
}

fn spawn_input_pump(env: &JniEnv) {
    let Some(vm) = env.get_java_vm() else {
        return;
    };
    let vm_addr = vm as usize;
    std::thread::spawn(move || {
        let vm = vm_addr as *mut c_void;
        // The gleshim is in `LD_PRELOAD`, so its poller is in the global scope.
        let Some(sym) = shim_symbol("pengudroid_input_poll_v2")
            .or_else(|| shim_symbol("pengudroid_input_poll"))
        else {
            return;
        };
        type Poll = unsafe extern "C" fn(*mut u8) -> i32;
        let poll: Poll = unsafe { std::mem::transmute(sym) };
        let _hosted_input = HostedInputSubscription::acquire();
        let wait_sym = unsafe {
            libc::dlsym(
                libc::RTLD_DEFAULT,
                b"pengudroid_input_wait\0".as_ptr() as *const libc::c_char,
            )
        };
        type Wait = unsafe extern "C" fn(u32);
        let wait: Option<Wait> =
            (!wait_sym.is_null()).then(|| unsafe { std::mem::transmute(wait_sym) });
        let Some(env) = attach_current_thread(vm) else {
            eprintln!("apphost: input pump: cannot attach the thread");
            return;
        };
        let Some(wmg_class) = env.find_class("android/view/WindowManagerGlobal") else {
            eprintln!("apphost: input pump: WindowManagerGlobal not found");
            return;
        };
        let Some(root_class) = env.find_class("android/view/ViewRootImpl") else {
            eprintln!("apphost: input pump: ViewRootImpl not found");
            return;
        };
        let Some(motion_class) = env.find_class("android/view/MotionEvent") else {
            return;
        };
        let Some(clock_class) = env.find_class("android/os/SystemClock") else {
            return;
        };
        let (Some(get_instance), Some(roots_field)) = (
            env.static_method_id(
                wmg_class,
                "getInstance",
                "()Landroid/view/WindowManagerGlobal;",
            ),
            env.field_id(wmg_class, "mRoots", "Ljava/util/ArrayList;"),
        ) else {
            return;
        };
        let Some(list_class) = env.find_class("java/util/ArrayList") else {
            return;
        };
        let (Some(size_m), Some(get_m)) = (
            env.method_id(list_class, "size", "()I"),
            env.method_id(list_class, "get", "(I)Ljava/lang/Object;"),
        ) else {
            return;
        };
        let Some(obtain) =
            env.static_method_id(motion_class, "obtain", "(JJIFFI)Landroid/view/MotionEvent;")
        else {
            eprintln!("apphost: input pump: MotionEvent.obtain not found");
            return;
        };
        let Some(uptime) = env.static_method_id(clock_class, "uptimeMillis", "()J") else {
            return;
        };
        let Some(dispatch) = env.method_id(
            root_class,
            "dispatchInputEvent",
            "(Landroid/view/InputEvent;)V",
        ) else {
            eprintln!("apphost: input pump: dispatchInputEvent not found");
            return;
        };
        let offset_motion = env.method_id(motion_class, "offsetLocation", "(FF)V");
        let localize_motion = |event, origin_x: f32, origin_y: f32| {
            if let Some(method) = offset_motion {
                // Shift local X/Y without changing getRawX/Y. Selection handles
                // drag relative to their parent using the raw display coordinates.
                if origin_x != 0.0 || origin_y != 0.0 {
                    env.call_void(event, method, &[JValue { f: -origin_x }, JValue { f: -origin_y }]);
                }
            }
        };
        let multi_touch = MultiTouchJni::resolve(&env, motion_class);
        let gamepad_jni = GamepadJni::resolve(&env);
        let Some(key_class) = env.find_class("android/view/KeyEvent") else {
            return;
        };
        // Include physical-keyboard source, scan code and meta state so EditText
        // and shortcut handlers receive Shift/Ctrl chords correctly.
        let Some(key_ctor) = env.method_id(key_class, "<init>", "(JJIIIIIIII)V") else {
            return;
        };
        let Some(view_class) = env.find_class("android/view/View") else {
            return;
        };
        let (m_view, find_focus, text_editor) = (
            env.field_id(root_class, "mView", "Landroid/view/View;"),
            env.method_id(view_class, "findFocus", "()Landroid/view/View;"),
            env.method_id(view_class, "onCheckIsTextEditor", "()Z"),
        );
        let ime_symbol = unsafe {
            libc::dlsym(
                libc::RTLD_DEFAULT,
                b"pengudroid_set_ime_state\0".as_ptr() as *const libc::c_char,
            )
        };
        type SetIme = unsafe extern "C" fn(i32) -> i32;
        let set_ime: Option<SetIme> = if ime_symbol.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute(ime_symbol) })
        };
        let read_text_symbol = unsafe {
            libc::dlsym(
                libc::RTLD_DEFAULT,
                b"pengudroid_input_read_text\0".as_ptr() as *const libc::c_char,
            )
        };
        type ReadText = unsafe extern "C" fn(*mut u8, u32) -> i32;
        let read_text: Option<ReadText> = if read_text_symbol.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute(read_text_symbol) })
        };
        let ime_visible = std::cell::Cell::new(false);
        let mut inset_root = 0usize;
        let identity_system = env.find_class("java/lang/System");
        let identity_hash = identity_system.and_then(|class| {
            env.static_method_id(class, "identityHashCode", "(Ljava/lang/Object;)I")
        });
        // Returning from a popup selects the same application ViewRoot again.
        // Do not dispatch an unchanged status-bar inset a second time: that
        // restarts HWUI/root layout and visibly moves the UI by one status bar.
        // Keep a bounded history so short-lived popup roots cannot grow it.
        let mut applied_inset_roots = std::collections::VecDeque::<(u32, i32)>::new();
        let mut clipboard_smoke_root = 0usize;
        let mut network_smoke_root = 0usize;
        let mut update_ime_focus = || {
            if FRAMEWORK_IME_ACTIVE.load(std::sync::atomic::Ordering::Acquire) {
                return;
            }
            let Some(set_ime) = set_ime else { return };
            let (Some(m_view), Some(find_focus), Some(text_editor)) =
                (m_view, find_focus, text_editor)
            else {
                return;
            };
            let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
                return;
            };
            let roots = env.object_field(wmg, roots_field);
            if roots.is_null() {
                return;
            }
            let Some(root) = keyboard_root(&env, roots, root_class, size_m, get_m) else {
                return;
            };
            let view = env.object_field(root, m_view);
            if view.is_null() {
                return;
            }
            if std::env::var_os("PENGUDROID_TEST_CLIPBOARD").is_some()
                && clipboard_smoke_root != root as usize
            {
                clipboard_smoke_root = root as usize;
                CLIPBOARD_SMOKE_PENDING.store(true, std::sync::atomic::Ordering::Release);
            }
            if std::env::var_os("PENGUDROID_TEST_NETWORK").is_some()
                && network_smoke_root != root as usize
            {
                network_smoke_root = root as usize;
                NETWORK_SMOKE_PENDING.store(true, std::sync::atomic::Ordering::Release);
            }
            let same_inset_root =
                inset_root != 0 && env.is_same_object(inset_root as JObject, root);
            if !same_inset_root {
                if inset_root != 0 {
                    env.delete_global_ref(inset_root as JObject);
                }
                let Some(global) = env.new_global_ref(root) else {
                    return;
                };
                inset_root = global as usize;
                let root_id = identity_system
                    .zip(identity_hash)
                    .and_then(|(class, method)| {
                        env.call_static_int(class, method, &[JValue { l: root }])
                    })
                    .unwrap_or(0) as u32;
                let height = hosted_top_insets().height();
                if applied_inset_roots
                    .iter()
                    .find(|(id, _)| *id == root_id)
                    .is_none_or(|(_, applied)| *applied != height)
                {
                    STATUSBAR_INSET_PENDING.store(true, std::sync::atomic::Ordering::Release);
                    if let Some(entry) = applied_inset_roots
                        .iter_mut()
                        .find(|(id, _)| *id == root_id)
                    {
                        entry.1 = height;
                    } else {
                        applied_inset_roots.push_back((root_id, height));
                        if applied_inset_roots.len() > 16 {
                            applied_inset_roots.pop_front();
                        }
                    }
                } else {
                    println!(
                        "apphost: safe-area root={root_id} top={height}px unchanged; skipping duplicate dispatch"
                    );
                }
            }
            // The IME belongs to the application window's editor. A popup
            // (country list, dialog, spinner) is its own ViewRootImpl with a
            // WindowManager type above TYPE_APPLICATION (1); it is not a text
            // editor context even though `findFocus()` inside the underlying
            // window still names the field that opened it. So: an application
            // window shows the keyboard for its focused editor; anything else
            // on top hides it. Do not use `hasWindowFocus()` for this:
            // `keyboard_root` drives that flag itself for key routing.
            let is_application_window = (|| {
                let params_class = env.find_class("android/view/WindowManager$LayoutParams")?;
                let type_field = env.field_id(params_class, "type", "I")?;
                let params_field = env.field_id(
                    root_class,
                    "mWindowAttributes",
                    "Landroid/view/WindowManager$LayoutParams;",
                )?;
                let params = env.object_field(root, params_field);
                (!params.is_null()).then(|| env.int_field(params, type_field))
            })()
            .unwrap_or(1)
                == 1;
            let focused = env.call_object(view, find_focus, &[]);
            let focused_is_editor = focused.is_some_and(|focused| {
                !focused.is_null()
                    && env.call_boolean(focused, text_editor, &[]).unwrap_or(false)
                    && soft_input_allowed(&env, view_class, focused).unwrap_or(false)
            });
            // Diagnostic: what holds the focus while the keyboard state is
            // being decided. Compose overlays (MAX's country list) are not a
            // separate window, so this is the only way to see what changed.
            if std::env::var_os("PENGUDROID_TRACE_IME").is_some() {
                let describe = |v: JObject| -> String {
                    if v.is_null() {
                        return "null".into();
                    }
                    let class_class = env.find_class("java/lang/Class");
                    let get_class = class_class.and_then(|c| {
                        env.method_id(c, "getClass", "()Ljava/lang/Class;")
                    });
                    let name = get_class
                        .and_then(|m| env.call_object(v, m, &[]))
                        .and_then(|c| {
                            let cc = env.find_class("java/lang/Class")?;
                            let n = env.method_id(cc, "getName", "()Ljava/lang/String;")?;
                            env.call_object(c, n, &[])
                        })
                        .and_then(|n| env.get_string(n))
                        .unwrap_or_default();
                    let editable = env
                        .method_id(view_class, "onCheckIsTextEditor", "()Z")
                        .and_then(|m| env.call_boolean(v, m, &[]))
                        .unwrap_or(false);
                    format!("{name}(editor={editable})")
                };
                let wf = env
                    .method_id(view_class, "hasWindowFocus", "()Z")
                    .and_then(|m| env.call_boolean(view, m, &[]))
                    .unwrap_or(false);
                println!(
                    "apphost: ime poll app_window={is_application_window} window_focus={wf} focused={} accepts_candidate={focused_is_editor} visible={}",
                    describe(focused.unwrap_or(std::ptr::null_mut())),
                    ime_visible.get()
                );
            }
            let accepts = is_application_window && focused_is_editor;
            if accepts == ime_visible.get() {
                return;
            }
            if unsafe { set_ime(i32::from(accepts)) } == 1 {
                ime_visible.set(accepts);
                note_ime_request(accepts);
                println!("apphost: text input focus={accepts}");
            }
        };

        const ACTION_DOWN: i32 = 0;
        const ACTION_UP: i32 = 1;
        const ACTION_MOVE: i32 = 2;
        const ACTION_CANCEL: i32 = 3;
        const ACTION_HOVER_MOVE: i32 = 7;
        const ACTION_SCROLL: i32 = 8;
        const SOURCE_KEYBOARD: i32 = 0x101;
        const SOURCE_GAMEPAD: i32 = 0x401 | 0x101;
        const SOURCE_JOYSTICK: i32 = 0x0100_0010;
        const GAMEPAD_DEVICE_ID: i32 = 2;

        let mut keyboard = crate::keyboard::Keyboard::default();
        // Bound keys pressed while a text field had focus: their releases
        // must reach the field too, not the keymap.
        let mut typed_past_keymap: std::collections::HashSet<u32> =
            std::collections::HashSet::new();
        let down_time = 0i64;
        let mut pressed = false;
        let mut last = (0.0f32, 0.0f32);
        let mut buf = [0u8; 24];
        // A tap is one gesture even when Android replaces the popup's native
        // Surface between DOWN and UP. Keep the same ViewRootImpl for the whole
        // gesture; selecting the current root independently for each event
        // splits clicks during exactly that replacement.
        let gesture_root = std::cell::Cell::new(0usize);
        let gesture_starts_on_popup = std::cell::Cell::<JObject>::new(std::ptr::null_mut());
        let popup_at = |x, y| {
            let wmg = env.call_static_object(wmg_class, get_instance, &[])?;
            let roots = env.object_field(wmg, roots_field);
            let (rank, popup) = touchable_popup_at(&env, roots, root_class, size_m, get_m, [x, y])?;
            // Do not route through a focusable popup layered above this one.
            let (_, focused_rank) = keyboard_root_for_input(&env, roots, root_class, size_m, get_m)?;
            (rank > focused_rank).then_some(popup)
        };

        // Deliver a single-pointer event (`TOOL_TYPE_FINGER` for touch, `ACTION_HOVER_MOVE` via 6-arg).
        use motion_batch::{MotionBatch, Sample};
        let batch_ms = std::env::var("PENGUDROID_QT_MOVE_BATCH_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|ms| (1..=50).contains(ms) && std::env::var_os("PENGUDROID_QT_HOST").is_some());
        let add_batch = batch_ms.and_then(|_| env.method_id(motion_class, "addBatch", "(JFFFFI)V"));
        let inject_samples = |action: i32, id: i32, x: f32, y: f32, down_time: i64, samples: &[Sample]| {
            let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
                return;
            };
            let roots = env.object_field(wmg, roots_field);
            if roots.is_null() {
                return;
            }
            let count = env.call_int(roots, size_m, &[]).unwrap_or(0);
            if std::env::var_os("PENGUDROID_TRACE_INPUT").is_some() {
                println!("input: synthetic action={action} at {x:.0},{y:.0} -> {count} root(s)");
            }
            let pending_popup = gesture_starts_on_popup.replace(std::ptr::null_mut());
            let root = if matches!(action, ACTION_MOVE | ACTION_UP | ACTION_CANCEL) && gesture_root.get() != 0 {
                gesture_root.get() as JObject
            } else if action == ACTION_DOWN && !pending_popup.is_null() {
                pending_popup
            } else {
                let Some(root) = keyboard_root(&env, roots, root_class, size_m, get_m) else {
                    return;
                };
                root
            };
            if action == ACTION_DOWN {
                if gesture_root.get() != 0 {
                    env.delete_global_ref(gesture_root.get() as JObject);
                }
                gesture_root.set(
                    env.new_global_ref(root)
                        .map(|global| global as usize)
                        .unwrap_or(0),
                );
            }
            let (origin_x, origin_y) = window_origin(&env, root_class, root);
            let (local_x, local_y) = (x - origin_x, y - origin_y);
            if std::env::var_os("PENGUDROID_TRACE_INPUT").is_some()
                || matches!(action, ACTION_DOWN | ACTION_UP)
            {
                println!(
                    "input: window origin {origin_x:.0},{origin_y:.0}; local {local_x:.0},{local_y:.0}"
                );
            }
            let obtain_event = |x: f32, y: f32, now: i64| {
                if matches!(action, ACTION_DOWN | ACTION_UP | ACTION_MOVE | ACTION_CANCEL) {
                    multi_touch.as_ref().and_then(|multi| {
                        let frame = crate::keymap_gesture::Frame {
                            action,
                            starts_gesture: action == ACTION_DOWN,
                            pointers: vec![crate::keymap_gesture::Pointer { id, x, y }],
                        };
                        multi.obtain(&env, motion_class, &frame, down_time, now)
                    })
                } else {
                    None
                }
                .or_else(|| {
                    env.call_static_object(
                        motion_class,
                        obtain,
                        &[
                            JValue { j: down_time },
                            JValue { j: now },
                            JValue { i: action },
                            JValue { f: x },
                            JValue { f: y },
                            JValue { i: 0 },
                        ],
                    )
                })
            };
            // Build history in raw display coordinates. offsetLocation below
            // localizes the whole batch once, preserving raw coordinates.
            let event = if let (Some((first, rest)), Some(add)) = (samples.split_first(), add_batch) {
                let initial = obtain_event(first.x, first.y, first.time);
                initial.filter(|&event| !event.is_null() && rest.iter().all(|s| {
                    env.call_void(event, add, &[
                        JValue { j: s.time }, JValue { f: s.x }, JValue { f: s.y },
                        JValue { f: 1.0 }, JValue { f: 1.0 }, JValue { i: 0 },
                    ])
                })).or_else(|| obtain_event(x, y, samples.last().unwrap().time))
            } else {
                obtain_event(x, y, env.call_static_long(clock_class, uptime, &[]).unwrap_or(0))
            };
            if let Some(event) = event {
                if !event.is_null() {
                    localize_motion(event, origin_x, origin_y);
                    // `dispatchInputEvent` runs the input stage pipeline
                    // synchronously here on the main thread: the call's length
                    // is what the event cost the application.
                    let started = std::time::Instant::now();
                    let dispatched = env.call_void(root, dispatch, &[JValue { l: event }]);
                    let took_ms = started.elapsed().as_secs_f64() * 1000.0;
                    println!(
                        "input: dispatch action={action} root={root:p} local={local_x:.0},{local_y:.0} ok={dispatched} took={took_ms:.1}ms"
                    );
                }
            }
            if matches!(action, ACTION_UP | ACTION_CANCEL) && gesture_root.get() != 0 {
                env.delete_global_ref(gesture_root.get() as JObject);
                gesture_root.set(0);
            }
        };

        let inject = |action, x, y, down_time| inject_samples(action, 0, x, y, down_time, &[]);

        // Wheel events are generic mouse motion, not finger gestures. Use the
        // same foreground root / accessory ordering as DOWN, but never capture
        // the gesture or broadcast to every window behind a dialog.
        let inject_scroll = |x: f32, y: f32, horizontal: f32, vertical: f32| {
            let Some(multi) = multi_touch.as_ref() else { return };
            let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
                return;
            };
            let roots = env.object_field(wmg, roots_field);
            if roots.is_null() || (horizontal == 0.0 && vertical == 0.0) {
                return;
            }
            let Some((focused, rank)) =
                keyboard_root_for_input(&env, roots, root_class, size_m, get_m)
            else { return };
            let root = touchable_popup_at(&env, roots, root_class, size_m, get_m, [x, y])
                .filter(|(popup_rank, _)| *popup_rank > rank)
                .map_or(focused, |(_, popup)| popup);
            let now = env.call_static_long(clock_class, uptime, &[]).unwrap_or(0);
            let Some(event) = multi.obtain_single_axis(
                &env, motion_class, ACTION_SCROLL, x, y, 0,
                0x2002, // SOURCE_MOUSE
                3,      // TOOL_TYPE_MOUSE
                &[(9, vertical), (10, horizontal)], // AXIS_VSCROLL, AXIS_HSCROLL
                now, now,
            ) else { return };
            let (origin_x, origin_y) = window_origin(&env, root_class, root);
            localize_motion(event, origin_x, origin_y);
            env.call_void(root, dispatch, &[JValue { l: event }]);
        };

        // `PENGUDROID_SYNTH_CLICK="x,y[@delayMs][;x,y[@delayMs]]…"` injects a
        // sequence of taps. There is no way to click a window from a sandboxed
        // session, so this is how the input path is exercised end to end; a
        // sequence is needed because a real flow starts with a one-off dialog
        // (NewPipe's "Keep Android Open") that has to be dismissed before the
        // screen we actually want to inspect even exists.
        //
        // `@delayMs` is the wait *before* that tap (default 8000 ms), so
        // `"665,682;145,300@12000"` means "tap OK after 8 s, then open the first
        // feed item 12 s later".
        eprintln!("apphost: input pump: reached the click/probe stage");
        // `PENGUDROID_SYNTH_KEYS="delayMs:code,+ms,code,..."` (test only) queues Linux
        // key presses once the delay passes, through the same queue and key path
        // as compositor keys. With no window there is no other way to type.
        if let Ok(spec) = std::env::var("PENGUDROID_SYNTH_KEYS") {
            let inject = unsafe {
                libc::dlsym(
                    libc::RTLD_DEFAULT,
                    b"pengudroid_input_inject_key\0".as_ptr() as *const libc::c_char,
                )
            };
            if !inject.is_null() {
                let inject: extern "C" fn(u32, i32) = unsafe { std::mem::transmute(inject) };
                let (delay, codes) = spec.split_once(':').unwrap_or(("8000", spec.as_str()));
                let delay = delay.trim().parse::<u64>().unwrap_or(8000);
                // `+ms` items pause, e.g. `"9000:1,+1500,23,40"`: Escape (Back)
                // closes a dialog before the text is typed.
                let codes: Vec<String> = codes.split(',').map(|c| c.trim().to_string()).collect();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                    for item in codes {
                        if let Some(ms) = item.strip_prefix('+').and_then(|m| m.parse::<u64>().ok())
                        {
                            std::thread::sleep(std::time::Duration::from_millis(ms));
                            continue;
                        }
                        let Ok(code) = item.parse::<u32>() else {
                            continue;
                        };
                        inject(code, 1);
                        std::thread::sleep(std::time::Duration::from_millis(40));
                        inject(code, 0);
                        std::thread::sleep(std::time::Duration::from_millis(120));
                    }
                    println!("apphost: synthetic keys injected");
                });
            }
        }
        let mut probe = input_probe::Probe::from_env();

        // Per-app keymap: Keyboard/Mouse <-> Xbox 360 Controller controls only.
        // Touch is never synthesized from keys anymore; touch is routed natively
        // through the Linux kernel input subsystem for all applications.
        let keymap = APP_PACKAGE.get().and_then(|package| {
            if std::env::var_os("PENGUDROID_KEYMAPPER").as_deref()
                == Some(std::ffi::OsStr::new("0"))
            {
                println!("input: Xbox 360 keymapper disabled for {package}");
                return None;
            }
            let path = std::env::var_os("PENGUDROID_KEYMAP_PATH")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| pengudroid_input::keymap::keymap_path(package));
            if let Ok(text) = std::fs::read_to_string(&path) {
                match pengudroid_input::keymap::Keymap::parse(&text) {
                    Ok(map) if !map.bindings.is_empty() => {
                        println!(
                            "input: keymap {} ({} Xbox/PC binding(s))",
                            path.display(),
                            map.bindings.len()
                        );
                        return Some(map);
                    }
                    Ok(_) => return None,
                    Err(e) => {
                        eprintln!("input: keymap {} ignored: {e}", path.display());
                        return None;
                    }
                }
            }
            let (w, h) = (surface_w(), surface_h());
            if let Some(map) = pengudroid_input::presets::for_package(package, w as f32, h as f32) {
                println!(
                    "input: built-in Xbox 360 keymap for {package} ({} binding(s))",
                    map.bindings.len()
                );
                return Some(map);
            }
            if std::env::var_os("PENGUDROID_KEYMAPPER").as_deref()
                == Some(std::ffi::OsStr::new("1"))
            {
                let map = pengudroid_input::presets::default_xbox_pc_preset();
                println!(
                    "input: default PC Xbox 360 keymap active for {package} ({} binding(s))",
                    map.bindings.len()
                );
                return Some(map);
            }
            None
        });

        let trace_input = std::env::var_os("PENGUDROID_TRACE_INPUT").is_some();
        let touch_state = std::cell::RefCell::new(crate::keymap_gesture::TouchState::default());
        let gesture_down = std::cell::Cell::new(0i64);
        let outside_focus_armed = std::cell::Cell::new(false);
        let webview_stub_touch_active = std::cell::Cell::new(false);
        let deliver_samples = |event: crate::keymap_gesture::TouchEvent, samples: &[Sample]| {
            use crate::keymap_gesture::TouchEvent;
            if webview_stub_touch_active.get() {
                if matches!(event, TouchEvent::Up { .. } | TouchEvent::Cancel) {
                    webview_stub_touch_active.set(false);
                }
                return;
            }
            if let TouchEvent::Down { x, y, .. } = event {
                let (width, height) = (surface_w() as f32, surface_h() as f32);
                let digital_id_hit = touch_state.borrow().is_idle() && webview_stub_enabled()
                    && !ime_visible.get()
                    && ime_inset_height() == 0
                    && x < width / 4.0
                    && y > height - 220.0;
                if digital_id_hit {
                    webview_stub_touch_active.set(true);
                    WEBVIEW_STUB_TOAST_PENDING.store(true, std::sync::atomic::Ordering::Release);
                    println!("webview: Digital ID tap handled by the safe WebView stub");
                    return;
                }
            }
            match event {
                TouchEvent::Down { x, y, .. } if touch_state.borrow().is_idle() => {
                    let popup = popup_at(x, y);
                    gesture_starts_on_popup.set(popup.unwrap_or(std::ptr::null_mut()));
                    // An accessory should not clear editor focus, dismiss its
                    // own selection, or reopen the keyboard on ACTION_DOWN.
                    let hit = if popup.is_none() { text_focus_hit(&env, x, y) } else { None };
                    if std::env::var_os("PENGUDROID_TRACE_INPUT").is_some() {
                        println!("input: focused editor hit={hit:?}");
                    }
                    // Arm on DOWN using the focused editor's original bounds,
                    // but only clear focus after UP so the click stays intact.
                    // MAX disables this compatibility hide in the launcher.
                    outside_focus_armed.set(hit == Some(true) && outside_focus_enabled());
                    if popup.is_none() && hit != Some(true) {
                        match text_editor_at_point(&env, x, y) {
                            Some(EditorTouchHit::Focused(show)) => {
                                // Retapping an editor does not change framework
                                // focus. Respect showSoftInputOnFocus (e.g. PSB's
                                // PIN editor has its own numeric keypad).
                                if let Some(set_ime) = set_ime {
                                    if unsafe { set_ime(i32::from(show)) } == 1 {
                                        ime_visible.set(show);
                                        note_ime_request(show);
                                        println!("apphost: focused editor tap soft-input show={show}");
                                    }
                                }
                            }
                            Some(EditorTouchHit::Unfocused(editor)) => {
                                if std::env::var_os("PENGUDROID_TRACE_INPUT").is_some() {
                                    println!("input: queued editor requestFocus after hit-test");
                                }
                                let mut pending = EDITOR_FOCUS_REQUEST
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                if let Some(old) = pending.replace(editor as usize) {
                                    env.delete_global_ref(old as JObject);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                TouchEvent::Cancel | TouchEvent::Down { .. } => outside_focus_armed.set(false),
                TouchEvent::Up { .. } if outside_focus_armed.replace(false) => {
                    OUTSIDE_FOCUS_PENDING.store(true, std::sync::atomic::Ordering::Release);
                }
                _ => {}
            }
            if std::env::var_os("PENGUDROID_TRACE_INPUT_TIMING").is_some() {
                println!(
                    "input: ts={} touch {event:?} dispatch begin",
                    monotonic_ms()
                );
            }
            let Some(multi) = &multi_touch else {
                match event {
                    TouchEvent::Down { x, y, .. } => {
                        gesture_down
                            .set(env.call_static_long(clock_class, uptime, &[]).unwrap_or(0));
                        inject(ACTION_DOWN, x, y, gesture_down.get());
                    }
                    TouchEvent::Move { x, y, .. } => inject_samples(ACTION_MOVE, 0, x, y, gesture_down.get(), samples),
                    TouchEvent::Up { x, y, .. } => inject(ACTION_UP, x, y, gesture_down.get()),
                    TouchEvent::Cancel => inject(ACTION_CANCEL, 0., 0., gesture_down.get()),
                }
                return;
            };
            let Some(frame) = touch_state.borrow_mut().apply(event) else {
                return;
            };
            let now = env.call_static_long(clock_class, uptime, &[]).unwrap_or(0);
            if frame.starts_gesture {
                gesture_down.set(now);
            }
            // Keep the remaining finger's ID even when it becomes the only
            // pointer. A single contact still uses the normal popup/IME route.
            if frame.pointers.len() == 1 {
                let p = frame.pointers[0];
                inject_samples(frame.action, p.id, p.x, p.y, gesture_down.get(), samples);
                return;
            }
            let Some(_frame_refs) = env.local_frame(64 + 2 * frame.pointers.len() as i32) else {
                return;
            };
            let root = gesture_root.get() as JObject;
            if root.is_null() {
                return;
            }
            let (origin_x, origin_y) = window_origin(&env, root_class, root);
            if std::env::var_os("PENGUDROID_TRACE_INPUT").is_some() {
                println!(
                    "input: kernel touch action={:#x} pointers={:?}",
                    frame.action, frame.pointers
                );
            }
            if let Some(event) = multi.obtain(&env, motion_class, &frame, gesture_down.get(), now) {
                localize_motion(event, origin_x, origin_y);
                let dispatched = env.call_void(root, dispatch, &[JValue { l: event }]);
                if frame.action != ACTION_MOVE || !dispatched || trace_input {
                    println!(
                        "input: multi dispatch action={:#x} count={} ok={dispatched}",
                        frame.action, frame.pointers.len()
                    );
                }
            }
            if frame.action == ACTION_CANCEL {
                env.delete_global_ref(root);
                gesture_root.set(0);
            }
            if std::env::var_os("PENGUDROID_TRACE_INPUT_TIMING").is_some() {
                println!(
                    "input: ts={} touch action={} dispatch end",
                    monotonic_ms(),
                    frame.action
                );
            }
        };

        let deliver_touch_event = |event| deliver_samples(event, &[]);

        // Universal native kernel touch setup:
        // 1. Open all hardware kernel touchscreens via `/dev/input/event*`.
        // 2. Try creating our own `/dev/uinput` `VirtualTouch` + opening its
        //    kernel node via `KernelTouchReader` so even pointer touches round-trip
        //    through the Linux kernel input subsystem across every Android app.
        let mut virtual_touch = pengudroid_input::VirtualTouch::create(
            "PenguDroid Kernel Touch",
            surface_w().max(1) as u32,
            surface_h().max(1) as u32,
        )
        .ok();
        let mut kernel_touch_readers: Vec<(pengudroid_input::KernelTouchReader, bool)> = Vec::new();
        let mut exclude_touch_nodes = Vec::new();
        let mut vtouch_kernel_loopback = false;
        if let Some(node) = virtual_touch
            .as_ref()
            .and_then(|vt| vt.node().map(|p| p.to_path_buf()))
        {
            exclude_touch_nodes.push(node.clone());
            if let Ok(reader) = pengudroid_input::KernelTouchReader::open(&node) {
                kernel_touch_readers.push((reader, true));
                vtouch_kernel_loopback = true;
                println!(
                    "input: native kernel uinput touch active ({})",
                    node.display()
                );
            }
        }
        if std::env::var_os("PENGUDROID_DISABLE_KERNEL_TOUCH").is_none() {
            for path in pengudroid_input::uinput::touchscreens(&exclude_touch_nodes) {
                if let Ok(reader) = pengudroid_input::KernelTouchReader::open(&path) {
                    println!(
                        "input: hardware kernel touchscreen active ({})",
                        path.display()
                    );
                    kernel_touch_readers.push((reader, false));
                }
            }
        }

        // Lipstick forwards the same physical contact through wl_touch while
        // the kernel also exposes it through evdev. Feeding both into Android
        // creates two pointers with different coordinates and makes gestures
        // stutter. Prefer the lossless multitouch kernel stream whenever a real
        // hardware reader exists; elsewhere Wayland remains the fallback.
        let kernel_touch_primary = kernel_touch_readers
            .iter()
            .any(|(_, is_virtual)| !*is_virtual);
        if kernel_touch_primary {
            println!("input: hardware kernel touch is primary; compositor touch deduplicated");
        }

        // Hardware and virtual evdev contacts already have a separate
        // coalescing path; only batch the direct Qt single-pointer bridge.
        let mut moves = batch_ms
            .filter(|_| add_batch.is_some() && !kernel_touch_primary && virtual_touch.is_none())
            .map(MotionBatch::new);
        let trace_moves = std::env::var_os("PENGUDROID_TRACE_INPUT_TIMING").is_some();
        let mut contacts = crate::keymap_gesture::CompositorContacts::default();
        let mut kernel_pointer_ids = crate::keymap_gesture::KernelPointerIds::default();
        let poll_touch = !kernel_touch_readers.is_empty();
        let mut drain_kernel_touches = || {
            let (sw, sh) = (surface_w().max(1) as f32, surface_h().max(1) as f32);
            for (reader_index, (reader, _is_virtual)) in kernel_touch_readers.iter_mut().enumerate()
            {
                let Ok(events) = reader.drain_coalesced() else {
                    continue;
                };
                for kev in events {
                    let id = match kev.phase {
                        pengudroid_input::KernelTouchPhase::Down => {
                            kernel_pointer_ids.activate(reader_index, kev.slot)
                        }
                        _ => kernel_pointer_ids.get(reader_index, kev.slot),
                    };
                    let Some(id) = id else { continue };
                    let x = kev.norm_x * sw;
                    let y = kev.norm_y * sh;
                    // Maliit is a separate host surface, but the physical evdev
                    // stream still contains contacts targeted at its panel.
                    // Suppress only gestures which START there; application
                    // gestures beginning above the keyboard keep their move/up
                    // sequence, and an outside tap above the panel can hide IME.
                    let panel_height = ime_inset_height();
                    if panel_height > 0
                        && std::env::var_os("PENGUDROID_IME_TOUCH_FILTER").as_deref()
                            != Some(std::ffi::OsStr::new("0"))
                        && matches!(kev.phase, pengudroid_input::KernelTouchPhase::Down)
                        && y >= (surface_h() - panel_height) as f32
                    {
                        kernel_pointer_ids.release(reader_index, kev.slot);
                        if std::env::var_os("PENGUDROID_TRACE_INPUT").is_some() {
                            println!("input: suppressed contact in visible Maliit panel");
                        }
                        continue;
                    }
                    let te = match kev.phase {
                        pengudroid_input::KernelTouchPhase::Down => {
                            crate::keymap_gesture::TouchEvent::Down { id, x, y }
                        }
                        pengudroid_input::KernelTouchPhase::Move => {
                            crate::keymap_gesture::TouchEvent::Move { id, x, y }
                        }
                        pengudroid_input::KernelTouchPhase::Up => {
                            crate::keymap_gesture::TouchEvent::Up { id, x, y }
                        }
                    };
                    deliver_touch_event(te);
                    if matches!(kev.phase, pengudroid_input::KernelTouchPhase::Up) {
                        kernel_pointer_ids.release(reader_index, kev.slot);
                    }
                }
            }
        };

        let mut virtual_gamepad =
            pengudroid_input::VirtualGamepad::create("Microsoft X-Box 360 pad").ok();
        let mut exclude_pad_nodes = Vec::new();
        if let Some(node) = virtual_gamepad
            .as_ref()
            .and_then(|vp| vp.node().map(|p| p.to_path_buf()))
        {
            println!(
                "input: native kernel uinput Xbox 360 gamepad ({})",
                node.display()
            );
            exclude_pad_nodes.push(node);
        }
        let mut physical_gamepads: Vec<pengudroid_input::GamepadEventReader> =
            pengudroid_input::uinput::gamepads(&exclude_pad_nodes)
                .into_iter()
                .filter_map(|p| {
                    let r = pengudroid_input::GamepadEventReader::open(&p).ok()?;
                    println!("input: physical gamepad connected ({})", p.display());
                    Some(r)
                })
                .collect();

        // Mouse-look needs the compositor to lock the pointer; the gleshim
        // owns the daemon connection, so the request goes through it.
        let pointer_lock: Option<unsafe extern "C" fn(i32) -> i32> = {
            let sym = unsafe {
                libc::dlsym(
                    libc::RTLD_DEFAULT,
                    b"pengudroid_pointer_lock\0".as_ptr() as *const libc::c_char,
                )
            };
            (!sym.is_null()).then(|| unsafe { std::mem::transmute(sym) })
        };
        let mut pointer_locked = false;
        let mut last_look_motion = std::time::Instant::now();
        const LOOK_IDLE: std::time::Duration = std::time::Duration::from_millis(60);
        let mut gamepad_state = crate::keymap_gesture::GamepadState::default();
        let mut pad_down_times: std::collections::HashMap<i32, i64> =
            std::collections::HashMap::new();
        let mut sdl_joystick_registered = false;

        #[cfg(any(target_arch = "aarch64", test))]
        let inspect_back = std::env::var_os("PENGUDROID_QT_HOST").is_some()
            && std::env::var_os("PENGUDROID_INTENT_DATA").is_none()
            && yandex_taxi_test::needs_back_dispatch();
        #[cfg(not(any(target_arch = "aarch64", test)))]
        let inspect_back = false;
        let dispatch_android_key =
            |kb: &mut crate::keyboard::Keyboard, linux_code: u16, is_down: bool| {
                let now = env.call_static_long(clock_class, uptime, &[]).unwrap_or(0);
                let Some(key) = kb.event(linux_code as u32, is_down, now) else {
                    return;
                };
                let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
                    return;
                };
                let roots = env.object_field(wmg, roots_field);
                if roots.is_null() {
                    return;
                }
                // Printable key codes may disclose credentials even without text events.
                if key.code == 4 && trace_input {
                    println!("input: Back pressed={is_down}");
                }
                let Some(root) = keyboard_root(&env, roots, root_class, size_m, get_m) else {
                    return;
                };
                if let Some(event) = env.new_object(
                    key_class,
                    key_ctor,
                    &[
                        JValue { j: key.down_time },
                        JValue { j: now },
                        JValue { i: key.action },
                        JValue { i: key.code },
                        JValue { i: key.repeat },
                        JValue { i: key.meta },
                        JValue { i: -1 },
                        JValue {
                            i: linux_code as i32,
                        },
                        JValue { i: 0 },
                        JValue { i: SOURCE_KEYBOARD },
                    ],
                ) {
                    if !event.is_null() {
                        if inspect_back && key.code == 4 {
                            queue_back_key(&env, root, event);
                        } else {
                            env.call_void(root, dispatch, &[JValue { l: event }]);
                        }
                    }
                }
                if std::env::var_os("PENGUDROID_TRACE_INPUT").is_some() {
                    trace_key_target(&env, root, root_class);
                }
            };

        let mut emit_gamepad_output =
            |out: crate::keymap_gesture::GamepadOutput,
             kb: &mut crate::keyboard::Keyboard,
             virtual_gamepad: &mut Option<pengudroid_input::VirtualGamepad>,
             pad_down_times: &mut std::collections::HashMap<i32, i64>,
             sdl_joystick_registered: &mut bool| {
                let has_work =
                    !out.pad_buttons.is_empty() || out.axes_changed || !out.key_events.is_empty();
                if !has_work {
                    return;
                }
                if !*sdl_joystick_registered {
                    *sdl_joystick_registered = true;
                    gamepad_jni.ensure_sdl_joystick(&env);
                }
                if let Some(vpad) = virtual_gamepad.as_mut() {
                    let btns: Vec<(u16, bool)> = out
                        .pad_buttons
                        .iter()
                        .map(|&(b, d)| (b.linux_code(), d))
                        .collect();
                    let _ = vpad.emit_state(
                        &btns,
                        out.axes.lx,
                        out.axes.ly,
                        out.axes.rx,
                        out.axes.ry,
                        out.axes.lt,
                        out.axes.rt,
                        out.axes.hat_x,
                        out.axes.hat_y,
                    );
                }
                for (target_code, is_down) in out.key_events {
                    dispatch_android_key(kb, target_code, is_down);
                }
                let now = env.call_static_long(clock_class, uptime, &[]).unwrap_or(0);
                if let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) {
                    let roots = env.object_field(wmg, roots_field);
                    if !roots.is_null() {
                        if let Some(root) = keyboard_root(&env, roots, root_class, size_m, get_m) {
                            for &(btn, is_down) in &out.pad_buttons {
                                let acode = btn.android_keycode();
                                let down_t = if is_down {
                                    *pad_down_times.entry(acode).or_insert(now)
                                } else {
                                    pad_down_times.remove(&acode).unwrap_or(now)
                                };
                                let action = if is_down { ACTION_DOWN } else { ACTION_UP };
                                if let Some(event) = env.new_object(
                                    key_class,
                                    key_ctor,
                                    &[
                                        JValue { j: down_t },
                                        JValue { j: now },
                                        JValue { i: action },
                                        JValue { i: acode },
                                        JValue { i: 0 },
                                        JValue { i: 0 },
                                        JValue {
                                            i: GAMEPAD_DEVICE_ID,
                                        },
                                        JValue {
                                            i: btn.linux_code() as i32,
                                        },
                                        JValue { i: 0 },
                                        JValue { i: SOURCE_GAMEPAD },
                                    ],
                                ) {
                                    if !event.is_null() {
                                        env.call_void(root, dispatch, &[JValue { l: event }]);
                                    }
                                }
                                gamepad_jni.notify_sdl_button(
                                    &env,
                                    GAMEPAD_DEVICE_ID,
                                    acode,
                                    is_down,
                                );
                            }
                            if out.axes_changed {
                                if let Some(multi) = &multi_touch {
                                    if let Some(motion) = gamepad_jni.obtain_axes_event(
                                        &env,
                                        motion_class,
                                        multi,
                                        &out.axes,
                                        GAMEPAD_DEVICE_ID,
                                        SOURCE_JOYSTICK,
                                        now,
                                    ) {
                                        env.call_void(root, dispatch, &[JValue { l: motion }]);
                                    }
                                }
                                gamepad_jni.notify_sdl_axes(&env, GAMEPAD_DEVICE_ID, &out.axes);
                            }
                        }
                    }
                }
            };

        let mut last_trace = std::time::Instant::now();
        // `PENGUDROID_TRACE_ROOTS=<ms>`: a timeline of the window roots. The
        // single probe pass only says where the state ended up; this says *when*
        // it changed, which is what separates "the reply never landed" from
        // "the frame was reset afterwards".
        let root_trace_ms = std::env::var("PENGUDROID_TRACE_ROOTS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|v| *v > 0);
        let mut last_roots = std::time::Instant::now();
        let mut input_heartbeat = std::time::Instant::now();
        let mut last_geometry = std::time::Instant::now();
        let qt_host = std::env::var_os("PENGUDROID_QT_HOST").is_some();
        let mut last_battery = std::time::Instant::now();
        let mut root_sizes = None;
        loop {
            if qt_host && last_battery.elapsed() >= std::time::Duration::from_secs(2) {
                last_battery = std::time::Instant::now();
                crate::battery::refresh(&env);
            }
            if last_geometry.elapsed() >= std::time::Duration::from_millis(500) {
                last_geometry = std::time::Instant::now();
                if !host_visibility::hidden() {
                    if let Some(_frame) = env.local_frame(64) {
                        refresh_surface_views_after_resize(&env, &mut root_sizes);
                        // The window manager gives the top window focus as soon as
                        // it is shown, not on the first input event. Engines wait
                        // for it: Unity's UnityMain stays idle in its Looper until
                        // onWindowFocusChanged(true), so Genshin Impact never
                        // started rendering when nobody touched the window.
                        // `keyboard_root` only notifies roots whose focus changes.
                        if let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) {
                            let roots = env.object_field(wmg, roots_field);
                            if !roots.is_null() {
                                let _ = keyboard_root(&env, roots, root_class, size_m, get_m);
                            }
                        }
                        update_ime_focus();
                    }
                    apply_framework_ime_state();
                }
            }
            if trace_input && input_heartbeat.elapsed() >= std::time::Duration::from_secs(2) {
                input_heartbeat = std::time::Instant::now();
                println!("input: pump alive");
            }
            if let Some(ms) = root_trace_ms {
                if last_roots.elapsed().as_millis() >= ms as u128 {
                    last_roots = std::time::Instant::now();
                    trace_roots(&env);
                }
            }
            if std::env::var_os("PENGUDROID_TRACE_SURFACE").is_some()
                && last_trace.elapsed() >= std::time::Duration::from_secs(2)
            {
                last_trace = std::time::Instant::now();
                trace_surface_views(&env);
            }
            drain_kernel_touches();
            for reader in physical_gamepads.iter_mut() {
                if let Ok(events) = reader.drain() {
                    if !events.is_empty() {
                        if let Some(_frame) = env.local_frame(64) {
                            for ev in events {
                                let out = gamepad_state.apply_physical_event(keymap.as_ref(), ev);
                                emit_gamepad_output(
                                    out,
                                    &mut keyboard,
                                    &mut virtual_gamepad,
                                    &mut pad_down_times,
                                    &mut sdl_joystick_registered,
                                );
                            }
                        }
                    }
                }
            }
            let received = unsafe { poll(buf.as_mut_ptr()) } != 0;
            if let Some(probe) = &mut probe {
                use input_probe::Step;
                let tag = u32::from_le_bytes(buf[4..8].try_into().unwrap());
                if received && matches!(tag, 4 | 17) {
                    if let Some(down) = probe.interrupt() {
                        let Some(_refs) = env.local_frame(64) else { return };
                        inject(ACTION_CANCEL, 0., 0., down);
                    }
                } else if let Some(step) = probe.poll(std::time::Instant::now()) {
                    let Some(_refs) = env.local_frame(128) else { return };
                    let mut press = |x, y| {
                        let down = env.call_static_long(clock_class, uptime, &[]).unwrap_or(0);
                        inject(ACTION_DOWN, x, y, down);
                        probe.pressed(x, y, down);
                    };
                    match step {
                        Step::Tap(index, x, y) => {
                            press(x, y);
                            println!("apphost: synthetic click {index} at {x},{y} injected at +{} ms", monotonic_ms());
                        }
                        Step::Text(needle) => {
                            if click_text(&env, &needle, press) {
                                println!("apphost: click-text {needle:?} injected at +{} ms", monotonic_ms());
                            } else {
                                println!("apphost: click-text {needle:?} found no match");
                            }
                        }
                        Step::Release(x, y, down) => inject(ACTION_UP, x, y, down),
                        Step::Surface(pass) => {
                            if probe.verbose && pass > 1 {
                                println!("views: --- pass {pass} ---");
                            }
                            report_surface_views(&env, probe.verbose);
                        }
                    }
                }
            }
            if let Some(batch) = &mut moves {
                let event = received.then(|| {
                    let surface = u32::from_le_bytes(buf[0..4].try_into().unwrap());
                    let tag = u32::from_le_bytes(buf[4..8].try_into().unwrap());
                    // Batch only a lone primary finger. Flush before any change
                    // in the contact set, including the second DOWN.
                    let single_move = tag == 17 && contacts.single_primary()
                        && buf[20] == pengudroid_proto::TouchPhase::Motion as u8;
                    (surface, if single_move { 3 } else { tag })
                });
                let samples = batch.poll(monotonic_ms() as u64, event);
                if let Some(&Sample { time, x, y }) = samples.last() {
                    let Some(_refs) = env.local_frame(64) else { return };
                    if trace_moves {
                        let now = env.call_static_long(clock_class, uptime, &[]).unwrap_or(time);
                        eprintln!("input: MOVE batch n={} latest_age_ms={}", samples.len(), now - time);
                    }
                    deliver_samples(crate::keymap_gesture::TouchEvent::Move {
                        id: crate::keymap_gesture::MOUSE_POINTER, x, y,
                    }, samples);
                    batch.clear();
                }
            }
            if !received {
                if gamepad_state.look_nonzero() && last_look_motion.elapsed() >= LOOK_IDLE {
                    if let Some(_frame) = env.local_frame(64) {
                        let out = gamepad_state.decay_look();
                        emit_gamepad_output(
                            out,
                            &mut keyboard,
                            &mut virtual_gamepad,
                            &mut pad_down_times,
                            &mut sdl_joystick_registered,
                        );
                    }
                }
                if let Some(wait) = wait {
                    // Qt input and visibility share the shim's condition variable.
                    // evdev, outstanding MOVE batches and synthetic input do not.
                    let polling = poll_touch || !physical_gamepads.is_empty()
                        || gamepad_state.look_nonzero() || probe.is_some()
                        || moves.as_ref().is_some_and(MotionBatch::pending);
                    let timeout = host_visibility::input_wait_ms(host_visibility::hidden(), polling);
                    unsafe { wait(timeout) };
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                continue;
            }
            let Some(_local_frame) = env.local_frame(64) else {
                eprintln!("apphost: input pump: cannot allocate JNI local frame");
                return;
            };
            let tag = u32::from_le_bytes(buf[4..8].try_into().unwrap());
            let a = f32::from_le_bytes(buf[8..12].try_into().unwrap());
            let b = f32::from_le_bytes(buf[12..16].try_into().unwrap());
            if trace_input {
                let surface = u32::from_le_bytes(buf[0..4].try_into().unwrap());
                println!("input: received surface={surface} tag={tag} a={a} b={b}");
            }
            if tag == 12 {
                if qt_host {
                    host_visibility::request(a != 0.0, b != 0.0);
                }
                crate::nfc::set_host_active(a != 0.0);
                location::set_host_active(a != 0.0);
                if a == 0.0 {
                    set_panel_height(0);
                }
                continue;
            }
            if tag == 15 {
                set_panel_height(scaled_ime_height(a as i32, b as i32, surface_h()));
                continue;
            }
            if tag == 14 {
                text_menu::enqueue(
                    u32::from_le_bytes(buf[0..4].try_into().unwrap()),
                    a.to_bits(),
                    b as u8,
                    last,
                );
                continue;
            }
            if tag == 8 || tag == 10 || tag == 11 {
                if tag == 10 {
                    // imInitiatedHide/activationLost/window leave closes the
                    // panel, but does not clear Android's editor focus. Keep
                    // those states separate so the next app tap is not treated
                    // as a Maliit key and the keyboard is not auto-resurrected.
                    note_ime_request(false);
                }
                let mut text = String::new();
                if tag == 8 {
                    let length = a.max(0.0) as usize;
                    let mut bytes = vec![0u8; length];
                    let Some(read_text) = read_text else { continue };
                    let read = unsafe { read_text(bytes.as_mut_ptr(), length as u32) };
                    if read < 0 || read as usize != length {
                        continue;
                    }
                    text = String::from_utf8_lossy(&bytes).into_owned();
                }
                let mode = if tag == 10 {
                    2
                } else if tag == 11 {
                    3 + a as i32
                } else if b != 0.0 {
                    1
                } else {
                    0
                };
                IME_TEXT_EVENTS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_back((text, mode));
                continue;
            }
            if tag == 17 {
                // Slots are already touch contacts, not mouse button edges.
                // Don't feed them through the single virtual mouse slot.
                if kernel_touch_primary { continue; }
                let surface = u32::from_le_bytes(buf[0..4].try_into().unwrap());
                let slot = u32::from_le_bytes(buf[16..20].try_into().unwrap());
                let Ok(phase) = pengudroid_proto::TouchPhase::try_from(buf[20]) else { continue };
                let Some(event) = contacts.translate(surface, slot, phase, a, b) else { continue };
                if contacts.single_primary() {
                    last = (a, b);
                    if phase == pengudroid_proto::TouchPhase::Motion {
                        if let Some(batch) = &mut moves {
                            let time = env.call_static_long(clock_class, uptime, &[]).unwrap_or(0);
                            batch.push(surface, Sample { time, x: a, y: b });
                            continue;
                        }
                    }
                }
                deliver_touch_event(event);
                continue;
            }
            if tag == 16 {
                let horizontal = f32::from_le_bytes(buf[16..20].try_into().unwrap());
                let vertical = f32::from_le_bytes(buf[20..24].try_into().unwrap());
                inject_scroll(a, b, horizontal, vertical);
                continue;
            }
            // Direct Wayland axes use the last pointer position and positive down.
            if tag == 5 {
                match a as u8 {
                    0 => inject_scroll(last.0, last.1, 0.0, -b),
                    1 => inject_scroll(last.0, last.1, b, 0.0),
                    _ => {}
                }
                continue;
            }
            // Keyboard: `a` is the Linux keycode, `b` is 1 for press.
            if tag == 6 {
                let typing = keymap
                    .as_ref()
                    .is_some_and(|m| m.action_for(a as u16).is_some())
                    && {
                        if b != 0.0 {
                            let roots = env
                                .call_static_object(wmg_class, get_instance, &[])
                                .map(|wmg| env.object_field(wmg, roots_field))
                                .filter(|r| !r.is_null());
                            let editing = roots
                                .and_then(|roots| {
                                    keyboard_root(&env, roots, root_class, size_m, get_m)
                                })
                                .is_some_and(|root| focused_text_editor(&env, root, root_class));
                            if editing {
                                typed_past_keymap.insert(a as u32);
                            }
                            editing
                        } else {
                            typed_past_keymap.remove(&(a as u32))
                        }
                    };
                if let Some(map) = keymap.as_ref().filter(|_| !typing) {
                    if let Some(action) = map.action_for(a as u16) {
                        let out = gamepad_state.handle_key(action, a as u16, b != 0.0);
                        if let Some(want) = out.look_active_changed {
                            let ok = pointer_lock
                                .is_some_and(|lock| unsafe { lock(i32::from(want)) } != 0);
                            if want && !ok {
                                let cancel_out = gamepad_state.cancel_look();
                                emit_gamepad_output(
                                    cancel_out,
                                    &mut keyboard,
                                    &mut virtual_gamepad,
                                    &mut pad_down_times,
                                    &mut sdl_joystick_registered,
                                );
                                eprintln!(
                                    "input: mouse-look is unavailable (the compositor did not lock the pointer)"
                                );
                            } else {
                                pointer_locked = want;
                                println!("input: mouse-look {}", if want { "on" } else { "off" });
                                if want && pressed {
                                    pressed = false;
                                    if let Some(vt) = virtual_touch.as_mut() {
                                        let _ = vt.touch_up(0);
                                    }
                                    if !vtouch_kernel_loopback {
                                        deliver_touch_event(
                                            crate::keymap_gesture::TouchEvent::Up {
                                                id: crate::keymap_gesture::MOUSE_POINTER,
                                                x: last.0,
                                                y: last.1,
                                            },
                                        );
                                    }
                                }
                            }
                        }
                        emit_gamepad_output(
                            out,
                            &mut keyboard,
                            &mut virtual_gamepad,
                            &mut pad_down_times,
                            &mut sdl_joystick_registered,
                        );
                        continue;
                    }
                }
                dispatch_android_key(&mut keyboard, a as u16, b != 0.0);
                continue;
            }
            // Relative motion only arrives while mouse-look has the pointer locked.
            if tag == 7 {
                last_look_motion = std::time::Instant::now();
                let out = gamepad_state.handle_look_motion(a, b);
                emit_gamepad_output(
                    out,
                    &mut keyboard,
                    &mut virtual_gamepad,
                    &mut pad_down_times,
                    &mut sdl_joystick_registered,
                );
                continue;
            }
            // Mapped mouse buttons -> Xbox 360 gamepad button / key.
            if tag == 4 && (a as u32 != 0x110 || pointer_locked || gamepad_state.is_down(0x110)) {
                if let Some(action) = keymap.as_ref().and_then(|m| m.action_for(a as u16)) {
                    let out = gamepad_state.handle_key(action, a as u16, b != 0.0);
                    emit_gamepad_output(
                        out,
                        &mut keyboard,
                        &mut virtual_gamepad,
                        &mut pad_down_times,
                        &mut sdl_joystick_registered,
                    );
                }
                continue;
            }
            // Universal touch routing via native Linux kernel input (`/dev/uinput`
            // VirtualTouch -> KernelTouchReader -> Android SOURCE_TOUCHSCREEN),
            // falling back cleanly to direct `deliver_touch_event` when `/dev/uinput`
            // or `/dev/input/eventN` is inaccessible.
            match tag {
                1 | 3 if kernel_touch_primary => {
                    // The matching hardware contact is delivered by
                    // drain_kernel_touches; do not dispatch it a second time.
                    last = (a, b);
                }
                4 if kernel_touch_primary && a as u32 == 0x110 => {
                    pressed = b != 0.0;
                }
                1 | 3 => {
                    last = (a, b);
                    if pressed {
                        if let (3, Some(batch)) = (tag, &mut moves) {
                            let surface = u32::from_le_bytes(buf[0..4].try_into().unwrap());
                            let time = env.call_static_long(clock_class, uptime, &[]).unwrap_or(0);
                            batch.push(surface, Sample { time, x: a, y: b });
                            continue;
                        }
                        if let Some(vt) = virtual_touch.as_mut() {
                            let _ = vt.touch_move(0, a, b);
                        }
                        if vtouch_kernel_loopback {
                            drain_kernel_touches();
                        } else {
                            deliver_touch_event(crate::keymap_gesture::TouchEvent::Move {
                                id: crate::keymap_gesture::MOUSE_POINTER,
                                x: a,
                                y: b,
                            });
                        }
                    } else if touch_state.borrow().is_idle() {
                        inject(ACTION_HOVER_MOVE, a, b, down_time);
                    }
                }
                4 if a as u32 == 0x110 => {
                    pressed = b != 0.0;
                    let (x, y) = last;
                    if let Some(vt) = virtual_touch.as_mut() {
                        if pressed {
                            let _ = vt.touch_down(0, x, y);
                        } else {
                            let _ = vt.touch_up(0);
                        }
                    }
                    if vtouch_kernel_loopback {
                        drain_kernel_touches();
                    } else {
                        deliver_touch_event(if pressed {
                            crate::keymap_gesture::TouchEvent::Down {
                                id: crate::keymap_gesture::MOUSE_POINTER,
                                x,
                                y,
                            }
                        } else {
                            crate::keymap_gesture::TouchEvent::Up {
                                id: crate::keymap_gesture::MOUSE_POINTER,
                                x,
                                y,
                            }
                        });
                    }
                }
                _ => {
                    if tag != 2 {
                        println!("input: unhandled tag={tag} a={a} b={b}");
                    }
                }
            }
        }
    });
}

/// JNI handles for building a multi-pointer `MotionEvent`.
///
/// `MotionEvent.obtain(long, long, int, float, float, int)` can only describe
/// one finger. The public 14-argument overload takes `PointerProperties[]` and
/// `PointerCoords[]`, which is what `ACTION_POINTER_DOWN`/`_UP` need.
struct MultiTouchJni {
    obtain: JMethodId,
    props_class: JClass,
    props_ctor: JMethodId,
    props_id: JFieldId,
    props_tool: JFieldId,
    coords_class: JClass,
    coords_ctor: JMethodId,
    coords_x: JFieldId,
    coords_y: JFieldId,
    coords_pressure: JFieldId,
    coords_size: JFieldId,
    coords_set_axis: Option<JMethodId>,
}

impl MultiTouchJni {
    fn resolve(env: &JniEnv, motion_class: JClass) -> Option<MultiTouchJni> {
        let props_class = env.find_class("android/view/MotionEvent$PointerProperties")?;
        let coords_class = env.find_class("android/view/MotionEvent$PointerCoords")?;
        let coords_set_axis = env.method_id(coords_class, "setAxisValue", "(IF)V");
        if coords_set_axis.is_none() {
            env.exception_check();
        }
        Some(MultiTouchJni {
            obtain: env.static_method_id(
                motion_class,
                "obtain",
                "(JJII[Landroid/view/MotionEvent$PointerProperties;\
                 [Landroid/view/MotionEvent$PointerCoords;IIFFIIII)Landroid/view/MotionEvent;",
            )?,
            props_class,
            props_ctor: env.method_id(props_class, "<init>", "()V")?,
            props_id: env.field_id(props_class, "id", "I")?,
            props_tool: env.field_id(props_class, "toolType", "I")?,
            coords_class,
            coords_ctor: env.method_id(coords_class, "<init>", "()V")?,
            coords_x: env.field_id(coords_class, "x", "F")?,
            coords_y: env.field_id(coords_class, "y", "F")?,
            coords_pressure: env.field_id(coords_class, "pressure", "F")?,
            coords_size: env.field_id(coords_class, "size", "F")?,
            coords_set_axis,
        })
    }

    /// Build the event for `frame`. The caller owns the local references.
    fn obtain(
        &self,
        env: &JniEnv,
        motion_class: JClass,
        frame: &crate::keymap_gesture::Frame,
        down_time: i64,
        event_time: i64,
    ) -> Option<JObject> {
        const TOOL_TYPE_FINGER: i32 = 1;
        const SOURCE_TOUCHSCREEN: i32 = 0x1002;
        let count = frame.pointers.len() as i32;
        let props = env.new_object_array(count, self.props_class, std::ptr::null_mut())?;
        let coords = env.new_object_array(count, self.coords_class, std::ptr::null_mut())?;
        if props.is_null() || coords.is_null() {
            return None;
        }
        for (index, pointer) in frame.pointers.iter().enumerate() {
            let prop = env.new_object(self.props_class, self.props_ctor, &[])?;
            let coord = env.new_object(self.coords_class, self.coords_ctor, &[])?;
            if prop.is_null() || coord.is_null() {
                return None;
            }
            env.set_int_field(prop, self.props_id, pointer.id);
            env.set_int_field(prop, self.props_tool, TOOL_TYPE_FINGER);
            env.set_float_field(coord, self.coords_x, pointer.x);
            env.set_float_field(coord, self.coords_y, pointer.y);
            env.set_float_field(coord, self.coords_pressure, 1.0);
            env.set_float_field(coord, self.coords_size, 1.0);
            env.set_object_array_element(props, index as i32, prop);
            env.set_object_array_element(coords, index as i32, coord);
        }
        let event = env.call_static_object(
            motion_class,
            self.obtain,
            &[
                JValue { j: down_time },
                JValue { j: event_time },
                JValue { i: frame.action },
                JValue { i: count },
                JValue { l: props },
                JValue { l: coords },
                JValue { i: 0 },   // metaState
                JValue { i: 0 },   // buttonState
                JValue { f: 1.0 }, // xPrecision
                JValue { f: 1.0 }, // yPrecision
                JValue { i: 0 },   // deviceId
                JValue { i: 0 },   // edgeFlags
                JValue {
                    i: SOURCE_TOUCHSCREEN,
                },
                JValue { i: 0 }, // flags
            ],
        )?;
        if !event.is_null()
            && frame.action <= 1
            && std::env::var_os("PENGUDROID_TRACE_INPUT").is_some()
        {
            let description = (|| -> Option<String> {
                let object_class = env.find_class("java/lang/Object")?;
                let to_string = env.method_id(object_class, "toString", "()Ljava/lang/String;")?;
                let text = env.call_object(event, to_string, &[])?;
                env.get_string(text)
            })();
            println!(
                "input: MotionEvent {}",
                description.unwrap_or_else(|| "<unavailable>".into())
            );
        }
        (!event.is_null()).then_some(event)
    }

    #[allow(clippy::too_many_arguments)]
    fn obtain_single_axis(
        &self,
        env: &JniEnv,
        motion_class: JClass,
        action: i32,
        x: f32,
        y: f32,
        device_id: i32,
        source: i32,
        tool_type: i32,
        axes: &[(i32, f32)],
        down_time: i64,
        event_time: i64,
    ) -> Option<JObject> {
        let props = env.new_object_array(1, self.props_class, std::ptr::null_mut())?;
        let coords = env.new_object_array(1, self.coords_class, std::ptr::null_mut())?;
        let prop = env.new_object(self.props_class, self.props_ctor, &[])?;
        let coord = env.new_object(self.coords_class, self.coords_ctor, &[])?;
        if props.is_null() || coords.is_null() || prop.is_null() || coord.is_null() {
            return None;
        }
        env.set_int_field(prop, self.props_id, 0);
        env.set_int_field(prop, self.props_tool, tool_type);
        env.set_float_field(coord, self.coords_x, x);
        env.set_float_field(coord, self.coords_y, y);
        env.set_float_field(coord, self.coords_pressure, 1.0);
        env.set_float_field(coord, self.coords_size, 1.0);
        if let Some(set_axis) = self.coords_set_axis {
            for &(axis, val) in axes {
                env.call_void(coord, set_axis, &[JValue { i: axis }, JValue { f: val }]);
            }
        }
        env.set_object_array_element(props, 0, prop);
        env.set_object_array_element(coords, 0, coord);
        let event = env.call_static_object(
            motion_class,
            self.obtain,
            &[
                JValue { j: down_time },
                JValue { j: event_time },
                JValue { i: action },
                JValue { i: 1 },
                JValue { l: props },
                JValue { l: coords },
                JValue { i: 0 },
                JValue { i: 0 },
                JValue { f: 1.0 },
                JValue { f: 1.0 },
                JValue { i: device_id },
                JValue { i: 0 },
                JValue { i: source },
                JValue { i: 0 },
            ],
        )?;
        (!event.is_null()).then_some(event)
    }
}

/// Optional SDL2/SDL3 Android controller bridge alongside `ViewRootImpl` dispatch.
struct GamepadJni {
    sdl_mgr: Option<JClass>,
    sdl_poll: Option<JMethodId>,
    sdl_add_v2: Option<JMethodId>,
    sdl_add_v3: Option<JMethodId>,
    sdl_pad_down: Option<JMethodId>,
    sdl_pad_up: Option<JMethodId>,
    pad_returns_bool: bool,
    sdl_joy: Option<JMethodId>,
    sdl_hat: Option<JMethodId>,
}

impl GamepadJni {
    fn resolve(env: &JniEnv) -> GamepadJni {
        let Some(sdl_mgr) = env.find_class_quiet("org/libsdl/app/SDLControllerManager") else {
            return GamepadJni {
                sdl_mgr: None,
                sdl_poll: None,
                sdl_add_v2: None,
                sdl_add_v3: None,
                sdl_pad_down: None,
                sdl_pad_up: None,
                pad_returns_bool: false,
                sdl_joy: None,
                sdl_hat: None,
            };
        };
        let sdl_poll = env.static_method_id_quiet(sdl_mgr, "pollInputDevices", "()V");
        let sdl_add_v2 = env.static_method_id_quiet(
            sdl_mgr,
            "nativeAddJoystick",
            "(ILjava/lang/String;Ljava/lang/String;IIIIII)I",
        );
        let sdl_add_v3 = env.static_method_id_quiet(
            sdl_mgr,
            "nativeAddJoystick",
            "(ILjava/lang/String;Ljava/lang/String;IIIIIIZZZZ)V",
        );
        let mut pad_returns_bool = false;
        let sdl_pad_down = env
            .static_method_id_quiet(sdl_mgr, "onNativePadDown", "(II)I")
            .or_else(|| {
                let m = env.static_method_id_quiet(sdl_mgr, "onNativePadDown", "(II)Z");
                if m.is_some() {
                    pad_returns_bool = true;
                }
                m
            });
        let sdl_pad_up = if pad_returns_bool {
            env.static_method_id_quiet(sdl_mgr, "onNativePadUp", "(II)Z")
        } else {
            env.static_method_id_quiet(sdl_mgr, "onNativePadUp", "(II)I")
                .or_else(|| env.static_method_id_quiet(sdl_mgr, "onNativePadUp", "(II)Z"))
        };
        let sdl_joy = env.static_method_id_quiet(sdl_mgr, "onNativeJoy", "(IIF)V");
        let sdl_hat = env.static_method_id_quiet(sdl_mgr, "onNativeHat", "(IIII)V");
        GamepadJni {
            sdl_mgr: Some(sdl_mgr),
            sdl_poll,
            sdl_add_v2,
            sdl_add_v3,
            sdl_pad_down,
            sdl_pad_up,
            pad_returns_bool,
            sdl_joy,
            sdl_hat,
        }
    }

    fn ensure_sdl_joystick(&self, env: &JniEnv) {
        let Some(cls) = self.sdl_mgr else {
            return;
        };
        if let Some(poll) = self.sdl_poll {
            if env.call_static_void(cls, poll, &[]) {
                return;
            }
            env.exception_clear();
        }
        let name = env.new_string("Xbox 360 Controller");
        let desc = env.new_string("pengudroid:xbox360-gamepad");
        if let Some(add_v3) = self.sdl_add_v3 {
            let _ = env.call_static_void(
                cls,
                add_v3,
                &[
                    JValue { i: 2 },
                    JValue { l: name },
                    JValue { l: desc },
                    JValue { i: 0x045e },
                    JValue { i: 0x028e },
                    JValue { i: 0xffff },
                    JValue { i: 6 },
                    JValue { i: 0x3f },
                    JValue { i: 1 },
                    JValue { z: 0 },
                    JValue { z: 0 },
                    JValue { z: 0 },
                    JValue { z: 0 },
                ],
            );
            env.exception_clear();
        } else if let Some(add_v2) = self.sdl_add_v2 {
            let _ = env.call_static_int(
                cls,
                add_v2,
                &[
                    JValue { i: 2 },
                    JValue { l: name },
                    JValue { l: desc },
                    JValue { i: 0x045e },
                    JValue { i: 0x028e },
                    JValue { i: 0xffff },
                    JValue { i: 6 },
                    JValue { i: 0x3f },
                    JValue { i: 1 },
                ],
            );
            env.exception_clear();
        }
    }

    fn obtain_axes_event(
        &self,
        env: &JniEnv,
        motion_class: JClass,
        multi: &MultiTouchJni,
        axes: &crate::keymap_gesture::GamepadAxes,
        device_id: i32,
        source: i32,
        now: i64,
    ) -> Option<JObject> {
        let pairs = [
            (0, axes.lx),  // AXIS_X
            (1, axes.ly),  // AXIS_Y
            (11, axes.rx), // AXIS_Z (Xbox right stick X)
            (14, axes.ry), // AXIS_RZ (Xbox right stick Y)
            (15, axes.hat_x),
            (16, axes.hat_y),
            (17, axes.lt), // AXIS_LTRIGGER
            (18, axes.rt), // AXIS_RTRIGGER
            (22, axes.rt), // AXIS_GAS
            (23, axes.lt), // AXIS_BRAKE
        ];
        multi.obtain_single_axis(
            env,
            motion_class,
            2, // ACTION_MOVE
            axes.lx,
            axes.ly,
            device_id,
            source,
            0, // TOOL_TYPE_UNKNOWN
            &pairs,
            now,
            now,
        )
    }

    fn notify_sdl_button(&self, env: &JniEnv, device_id: i32, android_code: i32, down: bool) {
        let Some(cls) = self.sdl_mgr else { return };
        let method = if down {
            self.sdl_pad_down
        } else {
            self.sdl_pad_up
        };
        if let Some(m) = method {
            if self.pad_returns_bool {
                let _ = env.call_static_boolean(
                    cls,
                    m,
                    &[JValue { i: device_id }, JValue { i: android_code }],
                );
            } else {
                let _ = env.call_static_int(
                    cls,
                    m,
                    &[JValue { i: device_id }, JValue { i: android_code }],
                );
            }
            env.exception_clear();
        }
    }

    fn notify_sdl_axes(
        &self,
        env: &JniEnv,
        device_id: i32,
        axes: &crate::keymap_gesture::GamepadAxes,
    ) {
        let Some(cls) = self.sdl_mgr else { return };
        if let Some(joy) = self.sdl_joy {
            for (axis_idx, val) in [
                (0, axes.lx),
                (1, axes.ly),
                (2, axes.rx),
                (3, axes.ry),
                (4, axes.lt * 2.0 - 1.0),
                (5, axes.rt * 2.0 - 1.0),
            ] {
                let _ = env.call_static_void(
                    cls,
                    joy,
                    &[
                        JValue { i: device_id },
                        JValue { i: axis_idx },
                        JValue { f: val },
                    ],
                );
            }
            env.exception_clear();
        }
        if let Some(hat) = self.sdl_hat {
            let _ = env.call_static_void(
                cls,
                hat,
                &[
                    JValue { i: device_id },
                    JValue { i: 0 },
                    JValue {
                        i: axes.hat_x.round() as i32,
                    },
                    JValue {
                        i: axes.hat_y.round() as i32,
                    },
                ],
            );
            env.exception_clear();
        }
    }
}

/// Whether a focused View permits the system soft keyboard. EditText is a
/// text editor even when an app deliberately uses its own keypad; Android's
/// showSoftInputOnFocus contract distinguishes those cases. Non-TextView
/// editors such as WebView retain the previous allow-by-default behaviour.
fn soft_input_allowed(env: &JniEnv, view_class: JClass, view: JObject) -> Option<bool> {
    if view.is_null() {
        return Some(false);
    }
    let is_editor = env.method_id(view_class, "onCheckIsTextEditor", "()Z")?;
    if env.call_boolean(view, is_editor, &[]) != Some(true) {
        return Some(false);
    }
    let text_view = env.find_class("android/widget/TextView")?;
    let class_class = env.find_class("java/lang/Class")?;
    let is_instance = env.method_id(class_class, "isInstance", "(Ljava/lang/Object;)Z")?;
    if env.call_boolean(text_view, is_instance, &[JValue { l: view }]) != Some(true) {
        return Some(true);
    }
    let Some(show) = env.method_id(text_view, "getShowSoftInputOnFocus", "()Z") else {
        // Preserve compatibility with a framework that lacks the getter.
        env.exception_clear();
        return Some(true);
    };
    match env.call_boolean(view, show, &[]) {
        Some(show) => Some(show),
        None => {
            env.exception_clear();
            Some(true)
        }
    }
}

/// Select the top focusable app window and deliver the window-manager focus
/// callback. LayoutParams types preserve app/dialog ordering even when a dialog
/// was added during onCreate, before its activity's base window was attached.
/// Whether the root's focused view edits text (`View.onCheckIsTextEditor`):
/// an EditText, or a WebView whose focused node is editable.
fn focused_text_editor(env: &JniEnv, root: JObject, root_class: JClass) -> bool {
    (|| -> Option<bool> {
        let _frame = env.local_frame(8)?;
        let view_field = env.field_id(root_class, "mView", "Landroid/view/View;")?;
        let view = env.object_field(root, view_field);
        if view.is_null() {
            return Some(false);
        }
        let view_class = env.find_class("android/view/View")?;
        let find_focus = env.method_id(view_class, "findFocus", "()Landroid/view/View;")?;
        let focus = env.call_object(view, find_focus, &[])?;
        if focus.is_null() {
            return Some(false);
        }
        let is_editor = env.method_id(view_class, "onCheckIsTextEditor", "()Z")?;
        env.call_boolean(focus, is_editor, &[])
    })()
    .unwrap_or(false)
}

/// `PENGUDROID_TRACE_INPUT`: which window and view a key went to, and the
/// focused view's text afterwards.
fn trace_key_target(env: &JniEnv, root: JObject, root_class: JClass) {
    let _ = (|| -> Option<()> {
        let _frame = env.local_frame(16)?;
        let object = env.find_class("java/lang/Object")?;
        let to_string = env.method_id(object, "toString", "()Ljava/lang/String;")?;
        let view_field = env.field_id(root_class, "mView", "Landroid/view/View;")?;
        let view = env.object_field(root, view_field);
        let view_class = env.find_class("android/view/View")?;
        let find_focus = env.method_id(view_class, "findFocus", "()Landroid/view/View;")?;
        let focus = env.call_object(view, find_focus, &[])?;
        let title = env
            .call_object(root, to_string, &[])
            .and_then(|o| env.get_string(o))
            .unwrap_or_default();
        let focused = if focus.is_null() {
            "<none>".to_string()
        } else {
            env.call_object(focus, to_string, &[])
                .and_then(|o| env.get_string(o))
                .unwrap_or_default()
        };
        let mut text = String::new();
        if !focus.is_null() {
            if let Some(tv) = env.find_class("android/widget/TextView") {
                let class = env.find_class("java/lang/Class")?;
                let is_instance = env.method_id(class, "isInstance", "(Ljava/lang/Object;)Z")?;
                if env.call_boolean(tv, is_instance, &[JValue { l: focus }]) == Some(true) {
                    let get_text = env.method_id(tv, "getText", "()Ljava/lang/CharSequence;")?;
                    if let Some(t) = env.call_object(focus, get_text, &[]) {
                        text = env
                            .call_object(t, to_string, &[])
                            .and_then(|o| env.get_string(o))
                            .unwrap_or_default();
                    }
                }
            }
        }
        println!(
            "input: key -> root {title} focus {focused} text {:?}",
            text.chars().count()
        );
        Some(())
    })();
}

fn ime_inset_height() -> i32 {
    IME_PANEL_HEIGHT.load(std::sync::atomic::Ordering::Acquire)
}

fn scaled_ime_height(covered: i32, viewport: i32, display: i32) -> i32 {
    if viewport <= 0 || covered <= 0 || covered > viewport || display <= 0 {
        return 0;
    }
    ((i64::from(covered) * i64::from(display) + i64::from(viewport) / 2)
        / i64::from(viewport)) as i32
}

fn set_panel_height(height: i32) {
    IME_PANEL_HEIGHT.store(height, std::sync::atomic::Ordering::Release);
    IME_INSET_PENDING.store(true, std::sync::atomic::Ordering::Release);
}

fn note_ime_request(show: bool) {
    // An accepted show command is not evidence that an input panel opened.
    // Qt reports its actual geometry, including zero for a physical keyboard.
    if !show {
        set_panel_height(0);
    } else if std::env::var_os("PENGUDROID_QT_HOST").is_none() {
        // The direct Wayland Maliit backend has no panel geometry feedback.
        let display = surface_h();
        let top = std::env::var("PENGUDROID_IME_PANEL_TOP_PX")
            .ok()
            .and_then(|value| value.trim().parse::<i32>().ok())
            .unwrap_or(display * 5 / 8);
        set_panel_height(display - top.clamp(0, display));
    }
}

struct HostedTopInsets {
    status: i32,
    // InsetsState retains the source frame even when its visibility is false.
    max_status: i32,
    cutout: i32,
}

impl HostedTopInsets {
    fn height(&self) -> i32 {
        self.status.max(self.cutout)
    }

    fn for_visibility(merged: i32, cutout: i32, hidden: bool) -> Self {
        if hidden {
            Self { status: 0, max_status: merged, cutout }
        } else {
            // Preserve the existing contract for ordinary windows: Aurora's
            // top reserve is already max(status bar, cutout).
            Self { status: merged, max_status: merged, cutout: 0 }
        }
    }
}

fn hosted_top_insets() -> HostedTopInsets {
    use std::sync::atomic::Ordering;
    let value = |setting: &std::sync::atomic::AtomicI32, name| {
        let dynamic = setting.load(Ordering::Acquire);
        if dynamic >= 0 {
            dynamic
        } else {
            std::env::var(name).ok().and_then(|s| s.trim().parse::<i32>().ok()).unwrap_or(0).clamp(0, 4096)
        }
    };
    let hidden = GUEST_STATUSBAR_HIDDEN.load(Ordering::Acquire);
    HostedTopInsets::for_visibility(
        value(&DCONF_STATUSBAR_HEIGHT, "PENGUDROID_STATUSBAR_HEIGHT"),
        if hidden { value(&DCONF_CUTOUT_HEIGHT, "PENGUDROID_CUTOUT_HEIGHT") } else { 0 },
        hidden,
    )
}

/// Receive derived settings from the launcher's dconf listener. No host
/// GLib/DConf calls run in ART, and JNI callbacks run only on its main Looper.
fn spawn_dconf_settings_listener() {
    use crate::aurora_settings::{Setting, WATCH_FD_ENV};
    static ONCE: std::sync::Once = std::sync::Once::new();
    let Some(fd) = std::env::var(WATCH_FD_ENV)
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
        .filter(|fd| *fd >= 0)
    else {
        return;
    };
    ONCE.call_once(move || {
        std::thread::spawn(move || {
            use std::io::Read;
            use std::os::fd::FromRawFd;
            let mut pipe = unsafe { std::fs::File::from_raw_fd(fd) };
            loop {
                let mut bytes = [0u8; 4];
                match pipe.read_exact(&mut bytes) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                    Err(_) => break,
                }
                match Setting::decode(bytes) {
                    Some(Setting::NightMode(mode)) => theme::request(mode),
                    Some(Setting::CutoutInset(height)) => {
                        let old = DCONF_CUTOUT_HEIGHT.swap(height, std::sync::atomic::Ordering::AcqRel);
                        if old != height && GUEST_STATUSBAR_HIDDEN.load(std::sync::atomic::Ordering::Acquire) {
                            STATUSBAR_INSET_PENDING.store(true, std::sync::atomic::Ordering::Release);
                        }
                    }
                    Some(Setting::TopInset(height)) => {
                        let old = DCONF_STATUSBAR_HEIGHT.swap(height, std::sync::atomic::Ordering::AcqRel);
                        if old != height {
                            STATUSBAR_INSET_PENDING.store(true, std::sync::atomic::Ordering::Release);
                            println!("apphost: dconf status-bar inset changed {old}px -> {height}px");
                        }
                    }
                    None => {}
                }
            }
        });
    });
}

/// Apply host safe-area insets to the real Android window. Lipstick draws the
/// status bar and Maliit overlays the fullscreen gralloc surface, so Android
/// needs both the status-bar and IME contracts. A zero IME inset removes the
/// keyboard reservation when Maliit hides. Every dispatch carries the current
/// status-bar inset too: constructing an IME-only WindowInsets with top=0
/// briefly moves edge-to-edge apps under Lipstick before the fallback restores
/// their margin, which is the visible status-bar jump.
fn apply_safe_area_insets(env: &JniEnv, root: JObject, _include_status: bool) -> Option<()> {
    let top = hosted_top_insets();
    let height = top.height();
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let m_view = env.field_id(root_class, "mView", "Landroid/view/View;")?;
    let view = env.object_field(root, m_view);
    if view.is_null() {
        return None;
    }
    let view_class = env.find_class("android/view/View")?;
    let dispatch = env.method_id(
        view_class,
        "dispatchApplyWindowInsets",
        "(Landroid/view/WindowInsets;)Landroid/view/WindowInsets;",
    )?;
    let ime_height = ime_inset_height();
    let (window_insets, ime) = build_safe_area_insets(env, &top, ime_height)?;
    // Update the live root as well as future relayout replies. Dispatching a
    // WindowInsets object directly to the View does not update the root's
    // cached WindowInsets or AttachInfo.mVisibleInsets. Attachment sheets
    // asking for the visible display frame can otherwise still reserve the
    // old keyboard height after the host has already dispatched ime=0.
    if let Some(state) = update_window_relayout_result(env, false) {
        let _ = sync_live_window_insets(env, root, state);
    }
    let remaining = env.call_object(view, dispatch, &[JValue { l: window_insets }])?;
    // An edge-to-edge Compose screen pads the keyboard area itself and reports
    // the IME inset as consumed. The layout fallback must then leave the
    // content frame alone: shrinking it as well lifts the input field one
    // keyboard height above Maliit (MAX's Favorites chat, release 413).
    let ime_consumed = ime_height > 0 && ime_inset_consumed(env, remaining, ime)?;
    IME_INSET_CONSUMED_BY_APP.store(ime_consumed, std::sync::atomic::Ordering::Release);
    trace_insets_hierarchy(env, root, "dispatched");

    println!(
        "apphost: applied safe-area insets top={height}px ime={ime_height}px ime-consumed-by-app={ime_consumed}"
    );
    Some(())
}

/// Build the same typed WindowInsets for initial layout and later IME changes.
fn build_safe_area_insets(
    env: &JniEnv,
    top: &HostedTopInsets,
    ime_height: i32,
) -> Option<(JObject, i32)> {
    let insets_class = env.find_class("android/graphics/Insets")?;
    let of = env.static_method_id(insets_class, "of", "(IIII)Landroid/graphics/Insets;")?;
    let types = env.find_class("android/view/WindowInsets$Type")?;
    let kind = |name| env.call_static_int(types, env.static_method_id(types, name, "()I")?, &[]);
    let status = kind("statusBars")?;
    let cutout = kind("displayCutout")?;
    let ime = kind("ime")?;
    let (builder_class, builder) = new_instance(env, "android/view/WindowInsets$Builder")?;
    let signature = "(ILandroid/graphics/Insets;)Landroid/view/WindowInsets$Builder;";
    let set = env.method_id(builder_class, "setInsets", signature)?;
    let set_max = env.method_id(builder_class, "setInsetsIgnoringVisibility", signature)?;
    let set_visible = env.method_id(
        builder_class,
        "setVisible",
        "(IZ)Landroid/view/WindowInsets$Builder;",
    )?;
    let make_insets = |top, bottom| {
        env.call_static_object(insets_class, of, &[
            JValue { i: 0 }, JValue { i: top }, JValue { i: 0 }, JValue { i: bottom },
        ])
    };
    // WindowInsets keeps independent visible and ignoring-visibility maps.
    // Populate both on every dispatch, including IME-only updates. Android
    // explicitly forbids setting a maximum inset for the IME itself.
    for (kind, current, bottom, maximum) in [
        (status, top.status, 0, Some(top.max_status)),
        (cutout, top.cutout, 0, Some(top.cutout)),
        (ime, 0, ime_height, None),
    ] {
        let insets = make_insets(current, bottom)?;
        env.call_object(builder, set, &[JValue { i: kind }, JValue { l: insets }])?;
        if let Some(maximum) = maximum {
            let stable = if maximum == current { insets } else { make_insets(maximum, 0)? };
            env.call_object(builder, set_max, &[JValue { i: kind }, JValue { l: stable }])?;
        }
        env.call_object(builder, set_visible, &[
            JValue { i: kind }, JValue { z: u8::from(current > 0 || bottom > 0) },
        ])?;
    }
    let build = env.method_id(builder_class, "build", "()Landroid/view/WindowInsets;")?;
    let window_insets = env.call_object(builder, build, &[])?;
    Some((window_insets, ime))
}

/// Deliver the simulated WM state to the active ViewRootImpl. Force a cache
/// refresh before invoking any app insets listener; it can call back into
/// getRootWindowInsets() or getWindowVisibleDisplayFrame() immediately.
fn sync_live_window_insets(env: &JniEnv, root: JObject, state: JObject) -> Option<()> {
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let controller_class = env.find_class("android/view/InsetsController")?;
    let get_controller = env.method_id(
        root_class,
        "getInsetsController",
        "()Landroid/view/InsetsController;",
    )?;
    let controller = env.call_object(root, get_controller, &[])?;
    if controller.is_null() {
        return None;
    }
    let state_changed = env.method_id(controller_class, "onStateChanged", "(Landroid/view/InsetsState;)Z")?;
    env.call_boolean(controller, state_changed, &[JValue { l: state }])?;
    let get_insets = env.method_id(root_class, "getWindowInsets", "(Z)Landroid/view/WindowInsets;")?;
    env.call_object(root, get_insets, &[JValue { z: 1 }])?;
    Some(())
}

/// Resolved entry points of the `PENGUDROID_TRACE_INSETS` view-tree dump.
struct InsetsTrace {
    get_class: JMethodId,
    visible_rect: JMethodId,
    height: JMethodId,
    pad_top: JMethodId,
    pad_bottom: JMethodId,
    fits: JMethodId,
    count: JMethodId,
    child_at: JMethodId,
    group_class: JClass,
    group_is_instance: Option<JMethodId>,
    id: JMethodId,
    layout_params: JMethodId,
    get_name: JMethodId,
    rect_ctor: JMethodId,
    rect_class: JClass,
    margin_top: Option<JFieldId>,
    margin_bottom: Option<JFieldId>,
    lp_height: Option<JFieldId>,
    margin_class: Option<JClass>,
    class_is_instance: Option<JMethodId>,
}

impl InsetsTrace {
    fn resolve(env: &JniEnv) -> Option<Self> {
        let view_class = env.find_class("android/view/View")?;
        let method = |name: &str, sig: &str| env.method_id(view_class, name, sig);
        let class_class = env.find_class("java/lang/Class")?;
        let group_class = env.find_class("android/view/ViewGroup")?;
        let margin_class = env.find_class("android/view/ViewGroup$MarginLayoutParams");
        let lp_class = env.find_class("android/view/ViewGroup$LayoutParams");
        Some(Self {
            get_class: method("getClass", "()Ljava/lang/Class;")?,
            visible_rect: method("getGlobalVisibleRect", "(Landroid/graphics/Rect;)Z")?,
            height: method("getHeight", "()I")?,
            pad_top: method("getPaddingTop", "()I")?,
            pad_bottom: method("getPaddingBottom", "()I")?,
            fits: method("getFitsSystemWindows", "()Z")?,
            // Declared in ViewGroup, and GetMethodID does not look at subclasses.
            count: env.method_id(group_class, "getChildCount", "()I")?,
            child_at: env.method_id(group_class, "getChildAt", "(I)Landroid/view/View;")?,
            group_class,
            group_is_instance: env.method_id(class_class, "isInstance", "(Ljava/lang/Object;)Z"),
            id: method("getId", "()I")?,
            layout_params: method("getLayoutParams", "()Landroid/view/ViewGroup$LayoutParams;")?,
            get_name: env.method_id(class_class, "getName", "()Ljava/lang/String;")?,
            rect_ctor: env.method_id(env.find_class("android/graphics/Rect")?, "<init>", "()V")?,
            rect_class: env.find_class("android/graphics/Rect")?,
            margin_top: margin_class.and_then(|c| env.field_id(c, "topMargin", "I")),
            margin_bottom: margin_class.and_then(|c| env.field_id(c, "bottomMargin", "I")),
            lp_height: lp_class.and_then(|c| env.field_id(c, "height", "I")),
            class_is_instance: env.method_id(class_class, "isInstance", "(Ljava/lang/Object;)Z"),
            margin_class,
        })
    }

    fn describe(&self, env: &JniEnv, view: JObject, depth: usize, index: usize, out: &mut String) {
        if view.is_null() || depth > 9 || out.len() > 14_000 {
            return;
        }
        // One frame per level: the references of a whole subtree would not fit.
        let Some(_frame) = env.local_frame(32) else {
            return;
        };
        let mut name = String::from("?");
        if let Some(class) = env.call_object(view, self.get_class, &[]) {
            if let Some(full) = env.call_object(class, self.get_name, &[]).and_then(|s| env.get_string(s)) {
                name = full.rsplit('.').next().unwrap_or(&full).to_string();
            }
        }
        let (mut top, mut bottom) = (-1, -1);
        if let Some(rect) = env.new_object(self.rect_class, self.rect_ctor, &[]) {
            if env.call_boolean(view, self.visible_rect, &[JValue { l: rect }]) == Some(true) {
                let top_field = env.field_id(self.rect_class, "top", "I");
                let bottom_field = env.field_id(self.rect_class, "bottom", "I");
                if let (Some(t), Some(b)) = (top_field, bottom_field) {
                    top = env.int_field(rect, t);
                    bottom = env.int_field(rect, b);
                }
            }
        }
        let height = env.call_int(view, self.height, &[]).unwrap_or(-1);
        let pad_top = env.call_int(view, self.pad_top, &[]).unwrap_or(-1);
        let pad_bottom = env.call_int(view, self.pad_bottom, &[]).unwrap_or(-1);
        let fits = env.call_boolean(view, self.fits, &[]).unwrap_or(false);
        let id = env.call_int(view, self.id, &[]).unwrap_or(0);
        let mut layout = String::new();
        if let Some(params) = env.call_object(view, self.layout_params, &[]) {
            let is_margin = match (self.margin_class, self.class_is_instance) {
                (Some(class), Some(is_instance)) => {
                    env.call_boolean(class, is_instance, &[JValue { l: params }]).unwrap_or(false)
                }
                _ => false,
            };
            if is_margin {
                let top = self.margin_top.map(|f| env.int_field(params, f)).unwrap_or(0);
                let bottom = self.margin_bottom.map(|f| env.int_field(params, f)).unwrap_or(0);
                layout.push_str(&format!(" margins={top}/{bottom}"));
            }
            if let Some(h) = self.lp_height.map(|f| env.int_field(params, f)) {
                layout.push_str(&format!(" lpH={h}"));
            }
        }
        out.push_str(&format!(
            "{}{index}:{name}@{id:#x} y={top}..{bottom} h={height} pad={pad_top}/{pad_bottom} fits={fits}{layout}\n",
            "  ".repeat(depth),
        ));
        let is_group = match (self.group_class, self.group_is_instance) {
            (class, Some(is_instance)) => {
                env.call_boolean(class, is_instance, &[JValue { l: view }]).unwrap_or(false)
            }
            _ => false,
        };
        let count = if is_group { env.call_int(view, self.count, &[]).unwrap_or(0).min(8) } else { 0 };
        for i in 0..count {
            if let Some(child) = env.call_object(view, self.child_at, &[JValue { i }]) {
                self.describe(env, child, depth + 1, i as usize, out);
            }
        }
    }
}

/// `PENGUDROID_TRACE_INSETS=1`: dump the vertical geometry of the window's
/// view tree (class, frame, padding, fits-system-windows, margins) to find
/// who applied which inset. Diagnostics only; no View is mutated.
fn trace_insets_hierarchy(env: &JniEnv, root: JObject, label: &str) {
    if std::env::var_os("PENGUDROID_TRACE_INSETS").is_none() {
        return;
    }
    let Some(_frame) = env.local_frame(64) else {
        return;
    };
    let Some(trace) = InsetsTrace::resolve(env) else {
        return;
    };
    let Some(root_class) = env.find_class("android/view/ViewRootImpl") else {
        return;
    };
    let Some(m_view) = env.field_id(root_class, "mView", "Landroid/view/View;") else {
        return;
    };
    let view = env.object_field(root, m_view);
    if view.is_null() {
        return;
    }
    let mut out = String::new();
    trace.describe(env, view, 0, 0, &mut out);
    out.push_str(&window_fit_summary(env, root, view));
    println!("apphost: view tree ({label})\n{out}");
}

/// `decorFitsSystemWindows` and the soft-input mode of the window behind
/// `decor`: Android itself reserves space for system bars and the keyboard
/// only while the decor fits system windows; an edge-to-edge window handles
/// every inset itself.
fn window_fit_summary(env: &JniEnv, root: JObject, decor: JObject) -> String {
    let mut out = String::new();
    let fits = window_decor_fits_system_windows(env, decor);
    out.push_str(&format!(" decorFitsSystemWindows={fits:?}"));
    if let (Some(decor_class), Some(window_class)) = (
        env.find_class("com/android/internal/policy/DecorView"),
        env.find_class("android/view/Window"),
    ) {
        if let Some(m_window) = env.field_id(decor_class, "mWindow", "Lcom/android/internal/policy/PhoneWindow;") {
            let window = env.object_field(decor, m_window);
            if !window.is_null() {
                let soft_input = env
                    .method_id(window_class, "getAttributes", "()Landroid/view/WindowManager$LayoutParams;")
                    .and_then(|f| env.call_object(window, f, &[]))
                    .and_then(|attrs| {
                        env.field_id(env.find_class("android/view/WindowManager$LayoutParams")?, "softInputMode", "I")
                            .map(|field| env.int_field(attrs, field))
                    });
                out.push_str(&format!(" softInputMode={soft_input:#x?}"));
            }
        }
    }
    let _ = root;
    out
}

/// Whether the view hierarchy consumed the IME inset while dispatching it:
/// either it returned `WindowInsets.CONSUMED` or the IME inset that comes back
/// is empty although a visible keyboard was dispatched.
fn ime_inset_consumed(env: &JniEnv, remaining: JObject, ime_type: i32) -> Option<bool> {
    if remaining.is_null() {
        return Some(false);
    }
    let class = env.find_class("android/view/WindowInsets")?;
    let is_consumed = env.method_id(class, "isConsumed", "()Z")?;
    if env.call_boolean(remaining, is_consumed, &[])? {
        return Some(true);
    }
    let get_insets = env.method_id(class, "getInsets", "(I)Landroid/graphics/Insets;")?;
    let insets = env.call_object(remaining, get_insets, &[JValue { i: ime_type }])?;
    if insets.is_null() {
        return Some(false);
    }
    let insets_class = env.find_class("android/graphics/Insets")?;
    let bottom = env.int_field(insets, env.field_id(insets_class, "bottom", "I")?);
    Some(bottom == 0)
}

/// Who is responsible for keeping content out of the status bar and the
/// keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SafeAreaPolicy {
    /// `Window.getDecorFitsSystemWindows()` is true (or unknown, or forced
    /// through `PENGUDROID_SAFE_AREA_FALLBACK=1`): as on Android, the window
    /// expects the framework to fit its content, so the host reserves the
    /// status bar and Maliit's panel itself.
    HostFits,
    /// An edge-to-edge window: the app consumes the dispatched
    /// `WindowInsets` itself (Compose padding, its own listeners). Host
    /// margins would double them, as they did on MAX's chat screen, where
    /// the input field ended up a keyboard height above Maliit.
    AppHandlesInsets,
}

fn safe_area_policy(decor_fits_system_windows: Option<bool>, forced: bool) -> SafeAreaPolicy {
    if forced || decor_fits_system_windows != Some(false) {
        SafeAreaPolicy::HostFits
    } else {
        SafeAreaPolicy::AppHandlesInsets
    }
}

/// A top-only override leaves the app's IME contract intact.
fn safe_area_policies(decor_fits: Option<bool>, fallback: &str) -> (SafeAreaPolicy, SafeAreaPolicy) {
    let forced = matches!(fallback, "1" | "true" | "yes");
    (
        safe_area_policy(decor_fits, forced || fallback == "top"),
        safe_area_policy(decor_fits, forced),
    )
}

/// `Window.getDecorFitsSystemWindows()` of the window behind a DecorView.
fn window_decor_fits_system_windows(env: &JniEnv, decor: JObject) -> Option<bool> {
    let decor_class = env.find_class("com/android/internal/policy/DecorView")?;
    let class_class = env.find_class("java/lang/Class")?;
    let is_instance = env.method_id(class_class, "isInstance", "(Ljava/lang/Object;)Z")?;
    // Dialog and Activity roots are DecorViews; a PopupWindow root is not, and
    // reading a DecorView field from it would be undefined.
    if !env.call_boolean(decor_class, is_instance, &[JValue { l: decor }])? {
        return None;
    }
    let m_window = env.field_id(decor_class, "mWindow", "Lcom/android/internal/policy/PhoneWindow;")?;
    let window = env.object_field(decor, m_window);
    if window.is_null() {
        return None;
    }
    // There is no getter: `setDecorFitsSystemWindows` stores the flag in this
    // PhoneWindow field (API 30+).
    let window_class = env.find_class("com/android/internal/policy/PhoneWindow")?;
    let m_fits = env.field_id(window_class, "mDecorFitsSystemWindows", "Z")?;
    Some(env.boolean_field(window, m_fits))
}

/// Keyboard space the host must reserve below `android.R.id.content`.
///
/// `base_bottom` is the frame's bottom without our previous addition. An app
/// that left the frame extending into the keyboard and did not consume the IME
/// `WindowInsets` relies on the legacy resize: the full panel height is
/// reserved. An app that consumed the inset (Compose `imePadding`, a view with
/// its own `OnApplyWindowInsetsListener`) already keeps its content above the
/// keyboard inside a full-height frame; reserving anything would double the gap.
fn missing_bottom_safe_area(
    base_bottom: i32,
    desired_bottom: i32,
    ime_height: i32,
    consumed_by_app: bool,
) -> i32 {
    if consumed_by_app || ime_height <= 0 || base_bottom <= desired_bottom {
        0
    } else {
        ime_height
    }
}

/// Return the top of the first visible app view below full-content wrappers.
/// DecorView and the application can both honor the same status-bar inset. In
/// that case android.R.id.content still has the host fallback margin while its
/// first real child starts one more inset lower, producing a doubled top gap.
fn nested_content_top(
    env: &JniEnv,
    view: JObject,
    content_rect: [i32; 4],
    depth: usize,
) -> Option<i32> {
    if view.is_null() || depth > 32 {
        return None;
    }
    let view_class = env.find_class("android/view/View")?;
    let visibility = env.method_id(view_class, "getVisibility", "()I")?;
    if env.call_int(view, visibility, &[])? != 0 {
        return None;
    }
    let (_, rect) = new_instance(env, "android/graphics/Rect")?;
    let visible_rect = env.method_id(
        view_class,
        "getGlobalVisibleRect",
        "(Landroid/graphics/Rect;)Z",
    )?;
    if !env.call_boolean(view, visible_rect, &[JValue { l: rect }])? {
        return None;
    }
    let rect_class = env.find_class("android/graphics/Rect")?;
    let bounds = [
        env.int_field(rect, env.field_id(rect_class, "left", "I")?),
        env.int_field(rect, env.field_id(rect_class, "top", "I")?),
        env.int_field(rect, env.field_id(rect_class, "right", "I")?),
        env.int_field(rect, env.field_id(rect_class, "bottom", "I")?),
    ];
    // ViewStubs and children that were never laid out have no area.
    if bounds[2] <= bounds[0] || bounds[3] <= bounds[1] {
        return None;
    }
    if bounds != content_rect {
        return Some(bounds[1]);
    }

    let group_class = env.find_class("android/view/ViewGroup")?;
    let class_class = env.find_class("java/lang/Class")?;
    let is_instance = env.method_id(class_class, "isInstance", "(Ljava/lang/Object;)Z")?;
    if !env.call_boolean(group_class, is_instance, &[JValue { l: view }])? {
        // A plain view filling the frame is the app's first real child.
        return Some(bounds[1]);
    }
    let count = env.method_id(group_class, "getChildCount", "()I")?;
    let child_at = env.method_id(group_class, "getChildAt", "(I)Landroid/view/View;")?;
    let mut topmost = None;
    for index in 0..env.call_int(view, count, &[])? {
        let child = env.call_object(view, child_at, &[JValue { i: index }])?;
        if let Some(top) = nested_content_top(env, child, content_rect, depth + 1) {
            topmost = Some(topmost.map_or(top, |old: i32| old.min(top)));
        }
    }
    topmost
}

fn missing_top_safe_area(
    height: i32,
    content_top: i32,
    old_added: i32,
    nested_top: Option<i32>,
) -> i32 {
    if nested_top.is_some_and(|top| top >= content_top + height) {
        0
    } else {
        let base_top = content_top - old_added;
        (height - base_top.max(0)).max(0)
    }
}

/// In top-only compatibility mode the new margin exposes the window background,
/// which can be white even for a dark app. Lipstick's white icons need contrast.
/// Use a drawable in the decor overlay, not a child that participates in layout
/// or input. Keep it clipped to the reserved strip and collapse it on hide.
fn update_status_bar_backdrop(
    env: &JniEnv,
    decor: JObject,
    existing: Option<usize>,
    height: i32,
) -> Option<usize> {
    let _frame = env.local_frame(8)?;
    let view = env.find_class("android/view/View")?;
    let width = env.call_int(decor, env.method_id(view, "getWidth", "()I")?, &[])?;
    let drawable = env.find_class("android/graphics/drawable/ColorDrawable")?;
    let background = match existing {
        Some(reference) => reference as JObject,
        None => {
            let ctor = env.method_id(drawable, "<init>", "(I)V")?;
            env.new_object(drawable, ctor, &[JValue { i: 0xff171c22u32 as i32 }])?
        }
    };
    let bounds = env.method_id(drawable, "setBounds", "(IIII)V")?;
    let rect = [0, 0, width, height].map(|i| JValue { i });
    if !env.call_void(background, bounds, &rect) {
        return None;
    }
    if existing.is_some() {
        let invalidate = env.method_id(view, "invalidate", "()V")?;
        env.call_void(decor, invalidate, &[]);
        return existing;
    }
    let overlay = env.method_id(view, "getOverlay", "()Landroid/view/ViewOverlay;")?;
    let overlay = env.call_object(decor, overlay, &[])?;
    let class = env.find_class("android/view/ViewOverlay")?;
    let add = env.method_id(class, "add", "(Landroid/graphics/drawable/Drawable;)V")?;
    if !env.call_void(overlay, add, &[JValue { l: background }]) {
        return None;
    }
    Some(env.new_global_ref(background)? as usize)
}

/// After the app-driven layout has completed, reserve only safe-area space the
/// app did not consume itself. In particular, do not add a second IME inset to
/// an app that already honored WindowInsets. The tracked bottom addition is
/// removed when Maliit hides; unrelated app padding is left untouched.
fn ensure_safe_area_layout_insets(env: &JniEnv, root: JObject) -> Option<()> {
    let height = hosted_top_insets().height();
    let ime_height = ime_inset_height();
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let m_view = env.field_id(root_class, "mView", "Landroid/view/View;")?;
    let view = env.object_field(root, m_view);
    if view.is_null() {
        return None;
    }
    let view_class = env.find_class("android/view/View")?;
    let layout_requested = env.method_id(view_class, "isLayoutRequested", "()Z")?;
    let layout_pending = env.call_boolean(view, layout_requested, &[])?;
    let find_by_id = env.method_id(view_class, "findViewById", "(I)Landroid/view/View;")?;
    let content = env.call_object(view, find_by_id, &[JValue { i: 0x0102_0002 }])?;
    if content.is_null() {
        return Some(());
    }
    let (_, rect) = new_instance(env, "android/graphics/Rect")?;
    let visible_rect = env.method_id(
        view_class,
        "getGlobalVisibleRect",
        "(Landroid/graphics/Rect;)Z",
    )?;
    if !env.call_boolean(content, visible_rect, &[JValue { l: rect }])? {
        return None;
    }
    let rect_class = env.find_class("android/graphics/Rect")?;
    let content_left = env.int_field(rect, env.field_id(rect_class, "left", "I")?);
    let content_top = env.int_field(rect, env.field_id(rect_class, "top", "I")?);
    let content_right = env.int_field(rect, env.field_id(rect_class, "right", "I")?);
    let content_bottom = env.int_field(rect, env.field_id(rect_class, "bottom", "I")?);
    let get_height = env.method_id(view_class, "getHeight", "()I")?;
    let root_height = env.call_int(view, get_height, &[])?;

    let old_bottom_added = {
        let mut states = SAFE_AREA_BOTTOM_ADDITIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(index) = states
            .iter()
            .position(|state| env.is_same_object(state.content as JObject, content))
        {
            states[index].added
        } else {
            let global = env.new_global_ref(content)? as usize;
            states.push(SafeAreaBottomAddition {
                content: global,
                added: 0,
            });
            0
        }
    };
    let (old_top_added, backdrop) = {
        let mut states = SAFE_AREA_TOP_ADDITIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(index) = states
            .iter()
            .position(|state| env.is_same_object(state.content as JObject, content))
        {
            (states[index].added, states[index].backdrop)
        } else {
            let global = env.new_global_ref(content)? as usize;
            states.push(SafeAreaTopAddition {
                content: global,
                added: 0,
                backdrop: None,
            });
            (0, None)
        }
    };
    // Give the application a traversal to consume WindowInsets itself, but do
    // not wait forever: PSB's authorized ContentFrameLayout can keep
    // isLayoutRequested=true after every traversal. In that case the old code
    // never applied any fallback and its toolbar stayed under Lipstick.
    let layout_wait_expired = SAFE_AREA_LAYOUT_PENDING_SINCE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|since| since.elapsed() >= std::time::Duration::from_millis(250));
    // Hiding Maliit must not leave our old bottom padding behind when an app
    // keeps a layout request pending without performing another traversal.
    if layout_pending && !layout_wait_expired && !(ime_height == 0 && old_bottom_added > 0) {
        return None;
    }
    if layout_pending && layout_wait_expired {
        println!("apphost: safe-area layout still pending after 250ms; applying fallback");
    }
    // content_top already includes our previous fallback addition. Normally
    // subtract it to recover the app's own position, then allow both increases
    // and removal when dconf changes the inset at runtime. A nested app view
    // that already starts below the safe area means the app consumed the same
    // WindowInsets itself: remove our fallback instead of doubling the gap.
    let nested_top = nested_content_top(
        env,
        content,
        [content_left, content_top, content_right, content_bottom],
        0,
    );
    let fallback = std::env::var("PENGUDROID_SAFE_AREA_FALLBACK").unwrap_or_default();
    let (top_policy, ime_policy) =
        safe_area_policies(window_decor_fits_system_windows(env, view), fallback.trim());
    let new_top_added = if top_policy == SafeAreaPolicy::AppHandlesInsets {
        0
    } else {
        missing_top_safe_area(height, content_top, old_top_added, nested_top)
    };
    if fallback.trim() == "top" && (new_top_added > 0 || backdrop.is_some()) {
        let strip = if new_top_added > 0 { height } else { 0 };
        if let Some(reference) = update_status_bar_backdrop(env, view, backdrop, strip) {
            if backdrop.is_none() {
                let mut states = SAFE_AREA_TOP_ADDITIONS.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(state) = states.iter_mut().find(|state| {
                    env.is_same_object(state.content as JObject, content)
                }) {
                    state.backdrop = Some(reference);
                }
            }
        }
    }
    let top_delta = new_top_added - old_top_added;
    // Remove our previous bottom margin before deciding whether the app
    // consumed the IME inset itself. If the content still extends into the
    // keyboard, reserve the full host panel height through LayoutParams. The
    // same calculation reverses cleanly on hide: base_bottom returns to the
    // app's own pre-keyboard position and new_bottom_added becomes zero.
    let desired_bottom = root_height - ime_height;
    let base_bottom = content_bottom + old_bottom_added;
    let consumed_by_app = ime_height > 0
        && (ime_policy == SafeAreaPolicy::AppHandlesInsets
            || IME_INSET_CONSUMED_BY_APP.load(std::sync::atomic::Ordering::Acquire));
    let new_bottom_added = missing_bottom_safe_area(base_bottom, desired_bottom, ime_height, consumed_by_app);
    let bottom_delta = new_bottom_added - old_bottom_added;
    if top_policy == SafeAreaPolicy::AppHandlesInsets && (top_delta < 0 || bottom_delta < 0) {
        println!(
            "apphost: edge-to-edge window handles its insets; removing host safe-area space top {old_top_added}px bottom {old_bottom_added}px"
        );
    }
    if top_delta == 0 && bottom_delta == 0 {
        trace_insets_hierarchy(env, root, "settled");
        return Some(());
    }

    // Some edge-to-edge containers ignore content padding altogether: PSB's
    // authorized toolbar then remains at y=0 underneath Lipstick's status bar.
    // Move the real content frame with its LayoutParams instead. MATCH_PARENT
    // shrinks around the new margin in the next traversal; a fixed-height frame
    // additionally needs its height reduced by the combined vertical delta.
    // IME uses the very same margin path; independent top padding plus bottom
    // margin leaves the two host insets fighting over different geometry.
    let mut insets_in_layout = false;
    if top_delta != 0 || bottom_delta != 0 {
        let get_layout_params = env.method_id(
            view_class,
            "getLayoutParams",
            "()Landroid/view/ViewGroup$LayoutParams;",
        )?;
        let params = env.call_object(content, get_layout_params, &[])?;
        if !params.is_null() {
            let margin_class = env.find_class("android/view/ViewGroup$MarginLayoutParams")?;
            let class_class = env.find_class("java/lang/Class")?;
            let is_instance = env.method_id(class_class, "isInstance", "(Ljava/lang/Object;)Z")?;
            if env.call_boolean(margin_class, is_instance, &[JValue { l: params }]) == Some(true) {
                let top_margin =
                    env.int_field(params, env.field_id(margin_class, "topMargin", "I")?);
                env.set_int_field(
                    params,
                    env.field_id(margin_class, "topMargin", "I")?,
                    (top_margin + top_delta).max(0),
                );
                let bottom_margin =
                    env.int_field(params, env.field_id(margin_class, "bottomMargin", "I")?);
                env.set_int_field(
                    params,
                    env.field_id(margin_class, "bottomMargin", "I")?,
                    (bottom_margin + bottom_delta).max(0),
                );
                let params_class = env.find_class("android/view/ViewGroup$LayoutParams")?;
                let height_field = env.field_id(params_class, "height", "I")?;
                let requested_height = env.int_field(params, height_field);
                if requested_height > 0 {
                    env.set_int_field(
                        params,
                        height_field,
                        (requested_height - top_delta - bottom_delta).max(0),
                    );
                }
                let set_layout_params = env.method_id(
                    view_class,
                    "setLayoutParams",
                    "(Landroid/view/ViewGroup$LayoutParams;)V",
                )?;
                if env.call_void(content, set_layout_params, &[JValue { l: params }]) {
                    insets_in_layout = true;
                }
            }
        }
    }

    let padding_top = env.method_id(view_class, "getPaddingTop", "()I")?;
    let left = env.method_id(view_class, "getPaddingLeft", "()I")?;
    let right = env.method_id(view_class, "getPaddingRight", "()I")?;
    let bottom = env.method_id(view_class, "getPaddingBottom", "()I")?;
    let set_padding = env.method_id(view_class, "setPadding", "(IIII)V")?;
    let request_layout = env.method_id(view_class, "requestLayout", "()V")?;
    let padding_top_delta = if insets_in_layout { 0 } else { top_delta };
    let padding_bottom_delta = if insets_in_layout { 0 } else { bottom_delta };
    let values = [
        env.call_int(view, left, &[])?,
        (env.call_int(view, padding_top, &[])? + padding_top_delta).max(0),
        env.call_int(view, right, &[])?,
        (env.call_int(view, bottom, &[])? + padding_bottom_delta).max(0),
    ];
    env.call_void(
        view,
        set_padding,
        &[
            JValue { i: values[0] },
            JValue { i: values[1] },
            JValue { i: values[2] },
            JValue { i: values[3] },
        ],
    );
    env.call_void(view, request_layout, &[]);
    let mut states = SAFE_AREA_BOTTOM_ADDITIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(state) = states
        .iter_mut()
        .find(|state| env.is_same_object(state.content as JObject, content))
    {
        state.added = new_bottom_added;
    }
    let mut states = SAFE_AREA_TOP_ADDITIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(state) = states
        .iter_mut()
        .find(|state| env.is_same_object(state.content as JObject, content))
    {
        state.added = new_top_added;
    }
    trace_insets_hierarchy(env, root, "laid-out");
    println!(
        "apphost: reserved missing safe-area space after layout: top {content_top}px -> {}px ({}), nested={nested_top:?}, bottom {content_bottom}px -> {}px",
        content_top + top_delta,
        if insets_in_layout { "layout margin" } else { "padding" },
        content_bottom - bottom_delta,
    );
    Some(())
}

fn trace_activity_geometry(env: &JniEnv, activity: JObject) -> Option<()> {
    let context = env.find_class("android/content/Context")?;
    let get_resources =
        env.method_id(context, "getResources", "()Landroid/content/res/Resources;")?;
    let resources = env.call_object(activity, get_resources, &[])?;
    let resources_class = env.find_class("android/content/res/Resources")?;
    let get_config = env.method_id(
        resources_class,
        "getConfiguration",
        "()Landroid/content/res/Configuration;",
    )?;
    let get_metrics = env.method_id(
        resources_class,
        "getDisplayMetrics",
        "()Landroid/util/DisplayMetrics;",
    )?;
    let config = env.call_object(resources, get_config, &[])?;
    let metrics = env.call_object(resources, get_metrics, &[])?;
    let config_class = env.find_class("android/content/res/Configuration")?;
    let mut values = Vec::new();
    for field in [
        "densityDpi",
        "screenWidthDp",
        "screenHeightDp",
        "smallestScreenWidthDp",
    ] {
        values.push(env.int_field(config, env.field_id(config_class, field, "I")?));
    }
    let metrics_class = env.find_class("android/util/DisplayMetrics")?;
    let width = env.int_field(metrics, env.field_id(metrics_class, "widthPixels", "I")?);
    let height = env.int_field(metrics, env.field_id(metrics_class, "heightPixels", "I")?);
    println!(
        "apphost: Activity resources {}x{} px, {}x{} dp, smallest={} dp, densityDpi={}",
        width, height, values[1], values[2], values[3], values[0]
    );
    let object_class = env.find_class("java/lang/Object")?;
    let to_string = env.method_id(object_class, "toString", "()Ljava/lang/String;")?;
    let trace_resources = |label: &str, resources: JObject| -> Option<()> {
        let metrics = env.call_object(resources, get_metrics, &[])?;
        let config = env.call_object(resources, get_config, &[])?;
        let metrics = env
            .call_object(metrics, to_string, &[])
            .and_then(|s| env.get_string(s))?;
        let config = env
            .call_object(config, to_string, &[])
            .and_then(|s| env.get_string(s))?;
        println!("apphost: {label} metrics {metrics}");
        println!("apphost: {label} config {config}");
        Some(())
    };
    if let Some(system) = env.call_static_object(
        resources_class,
        env.static_method_id(
            resources_class,
            "getSystem",
            "()Landroid/content/res/Resources;",
        )?,
        &[],
    ) {
        let _ = trace_resources("Resources.getSystem", system);
    }
    if let Some(eng) = env.find_class_quiet("eng") {
        if let Some(get) = env.static_method_id(eng, "a", "()Landroid/content/res/Resources;") {
            if let Some(app_resources) = env.call_static_object(eng, get, &[]) {
                let _ = trace_resources("MAX eng.a", app_resources);
            }
        }
        env.exception_clear();
    }
    Some(())
}

/// The `InputConnection` the framework is currently serving for `root`:
/// `ViewRootImpl.mAttachInfo.mInputConnection`. `None` when no editor is
/// active (or the field layout differs), in which case callers fall back to
/// `onCreateInputConnection`.
fn live_input_connection(env: &JniEnv, root_class: JClass, root: JObject) -> Option<JObject> {
    let attach_field = env.field_id(root_class, "mAttachInfo", "Landroid/view/View$AttachInfo;")?;
    let attach = env.object_field(root, attach_field);
    if attach.is_null() {
        return None;
    }
    let attach_class = env.find_class("android/view/View$AttachInfo")?;
    let Some(connection_field) = env.field_id(
        attach_class,
        "mInputConnection",
        "Landroid/view/inputmethod/InputConnection;",
    ) else {
        env.exception_clear();
        return None;
    };
    let connection = env.object_field(attach, connection_field);
    (!connection.is_null()).then_some(connection)
}

/// Deliver Maliit text through the focused View's real InputConnection.
/// mode: 0=commitText, 1=setComposingText, 2=finishComposingText.
fn deliver_input_connection_text(env: &JniEnv, root: JObject, text: &str, mode: i32) -> Option<()> {
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let m_view = env.field_id(root_class, "mView", "Landroid/view/View;")?;
    let view = env.object_field(root, m_view);
    if view.is_null() {
        return None;
    }
    let view_class = env.find_class("android/view/View")?;
    let find_focus = env.method_id(view_class, "findFocus", "()Landroid/view/View;")?;
    let focused = env.call_object(view, find_focus, &[])?;
    if focused.is_null() {
        return None;
    }
    // Prefer the framework's live InputConnection: the Editor keeps it in
    // sync with the cursor and selection, which is what `commitText` needs to
    // insert at the caret. Re-creating it with `onCreateInputConnection`
    // produces a fresh connection that starts from a default position, so
    // text landed in the middle of the field once a popup had replaced the
    // surface and the connection was rebuilt.
    let mut connection = live_input_connection(env, root_class, root);
    if connection.is_none() {
        let editor_class = env.find_class("android/view/inputmethod/EditorInfo")?;
        let (_, editor) = new_instance(env, "android/view/inputmethod/EditorInfo")?;
        let create = env.method_id(
            view_class,
            "onCreateInputConnection",
            "(Landroid/view/inputmethod/EditorInfo;)Landroid/view/inputmethod/InputConnection;",
        )?;
        connection = env
            .call_object(focused, create, &[JValue { l: editor }])
            .filter(|c| !c.is_null());
    }
    let connection = connection?;
    if connection.is_null() {
        return None;
    }
    let connection_class = env.find_class("android/view/inputmethod/InputConnection")?;
    if mode == 2 {
        let finish = env.method_id(connection_class, "finishComposingText", "()Z")?;
        env.call_boolean(connection, finish, &[])?;
        return Some(());
    }
    let (method, signature) = if mode == 1 {
        ("setComposingText", "(Ljava/lang/CharSequence;I)Z")
    } else {
        ("commitText", "(Ljava/lang/CharSequence;I)Z")
    };
    let method = env.method_id(connection_class, method, signature)?;
    let text = env.new_string_utf16(text)?;
    env.call_boolean(connection, method, &[JValue { l: text }, JValue { i: 1 }])?
        .then_some(())
}

/// Opt-in network diagnostic using the app's real Android context and runtime.
/// Only fixed public endpoint metadata is logged, never application traffic.
fn run_android_network_smoke(env: &JniEnv, root: JObject) -> Option<()> {
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let m_view = env.field_id(root_class, "mView", "Landroid/view/View;")?;
    let view = env.object_field(root, m_view);
    let view_class = env.find_class("android/view/View")?;
    let get_context = env.method_id(view_class, "getContext", "()Landroid/content/Context;")?;
    let context = env.call_object(view, get_context, &[])?;
    let context = env.new_global_ref(context)? as usize;
    let vm = env.get_java_vm()? as usize;
    std::thread::spawn(move || {
        let Some(env) = attach_current_thread(vm as *mut c_void) else {
            eprintln!("network-smoke: cannot attach diagnostic thread");
            return;
        };
        let context = context as JObject;
        let _frame = env.local_frame(96);

        let connected = (|| -> Option<(bool, bool)> {
            let context_class = env.find_class("android/content/Context")?;
            let get_service = env.method_id(
                context_class,
                "getSystemService",
                "(Ljava/lang/String;)Ljava/lang/Object;",
            )?;
            let manager = env.call_object(
                context,
                get_service,
                &[JValue {
                    l: env.new_string("connectivity"),
                }],
            )?;
            let manager_class = env.find_class("android/net/ConnectivityManager")?;
            let active =
                env.method_id(manager_class, "getActiveNetwork", "()Landroid/net/Network;")?;
            let network = env.call_object(manager, active, &[])?;
            if network.is_null() {
                return None;
            }
            let get_caps = env.method_id(
                manager_class,
                "getNetworkCapabilities",
                "(Landroid/net/Network;)Landroid/net/NetworkCapabilities;",
            )?;
            let caps = env.call_object(manager, get_caps, &[JValue { l: network }])?;
            if caps.is_null() {
                return None;
            }
            let caps_class = env.find_class("android/net/NetworkCapabilities")?;
            let has = env.method_id(caps_class, "hasCapability", "(I)Z")?;
            let internet = env.call_boolean(caps, has, &[JValue { i: 12 }])?;
            let validated = env.call_boolean(caps, has, &[JValue { i: 16 }])?;
            Some((internet, validated))
        })();
        match connected {
            Some((internet, validated)) => println!(
                "network-smoke: active network, INTERNET={internet}, VALIDATED={validated}"
            ),
            None => eprintln!("network-smoke: no usable active network/capabilities"),
        }

        let dns = (|| -> Option<()> {
            let inet = env.find_class("java/net/InetAddress")?;
            let resolve = env.static_method_id(
                inet,
                "getByName",
                "(Ljava/lang/String;)Ljava/net/InetAddress;",
            )?;
            let address = env.call_static_object(
                inet,
                resolve,
                &[JValue {
                    l: env.new_string("example.com"),
                }],
            )?;
            (!address.is_null()).then_some(())
        })();
        if dns.is_some() {
            println!("network-smoke: DNS resolution passed");
        } else {
            eprintln!("network-smoke: DNS resolution failed");
        }

        let https = (|| -> Option<i32> {
            let url_class = env.find_class("java/net/URL")?;
            let url_ctor = env.method_id(url_class, "<init>", "(Ljava/lang/String;)V")?;
            let url = env.new_object(
                url_class,
                url_ctor,
                &[JValue {
                    l: env.new_string("https://www.google.com/generate_204"),
                }],
            )?;
            let open = env.method_id(url_class, "openConnection", "()Ljava/net/URLConnection;")?;
            let connection = env.call_object(url, open, &[])?;
            let http = env.find_class("java/net/HttpURLConnection")?;
            let set_connect = env.method_id(http, "setConnectTimeout", "(I)V")?;
            let set_read = env.method_id(http, "setReadTimeout", "(I)V")?;
            if !env.call_void(connection, set_connect, &[JValue { i: 10_000 }])
                || !env.call_void(connection, set_read, &[JValue { i: 10_000 }])
            {
                return None;
            }
            let response = env.method_id(http, "getResponseCode", "()I")?;
            let status = env.call_int(connection, response, &[]);
            let disconnect = env.method_id(http, "disconnect", "()V")?;
            env.call_void(connection, disconnect, &[]);
            status
        })();
        match https {
            Some(status) if (200..400).contains(&status) => {
                println!("network-smoke: HTTPS request passed (status {status})")
            }
            Some(status) => eprintln!("network-smoke: HTTPS returned status {status}"),
            None => eprintln!("network-smoke: HTTPS request failed"),
        }
        env.delete_global_ref(context);
    });
    Some(())
}

/// Opt-in device smoke test through the real Android ClipboardManager API.
/// It exercises IClipboard set/get and the Wayland source/offer path without
/// changing ordinary app behavior or logging clipboard contents.
fn run_android_clipboard_smoke(env: &JniEnv, root: JObject) -> Option<()> {
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let m_view = env.field_id(root_class, "mView", "Landroid/view/View;")?;
    let view = env.object_field(root, m_view);
    let view_class = env.find_class("android/view/View")?;
    let get_context = env.method_id(view_class, "getContext", "()Landroid/content/Context;")?;
    let context = env.call_object(view, get_context, &[])?;
    let context_class = env.find_class("android/content/Context")?;
    let get_service = env.method_id(
        context_class,
        "getSystemService",
        "(Ljava/lang/String;)Ljava/lang/Object;",
    )?;
    let name = env.new_string("clipboard");
    let manager = env.call_object(context, get_service, &[JValue { l: name }])?;
    if manager.is_null() {
        return None;
    }
    let clip_class = env.find_class("android/content/ClipData")?;
    let new_plain = env.static_method_id(
        clip_class,
        "newPlainText",
        "(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;",
    )?;
    let label = env.new_string("test");
    let text = env.new_string("123");
    let clip = env.call_static_object(
        clip_class,
        new_plain,
        &[JValue { l: label }, JValue { l: text }],
    )?;
    let manager_class = env.find_class("android/content/ClipboardManager")?;
    let set = env.method_id(
        manager_class,
        "setPrimaryClip",
        "(Landroid/content/ClipData;)V",
    )?;
    if !env.call_void(manager, set, &[JValue { l: clip }]) {
        return None;
    }
    let get = env.method_id(
        manager_class,
        "getPrimaryClip",
        "()Landroid/content/ClipData;",
    )?;
    let returned = env.call_object(manager, get, &[])?;
    if returned.is_null() {
        return None;
    }
    let get_item = env.method_id(
        clip_class,
        "getItemAt",
        "(I)Landroid/content/ClipData$Item;",
    )?;
    let item = env.call_object(returned, get_item, &[JValue { i: 0 }])?;
    let item_class = env.find_class("android/content/ClipData$Item")?;
    let get_text = env.method_id(item_class, "getText", "()Ljava/lang/CharSequence;")?;
    let value = env.call_object(item, get_text, &[])?;
    let char_sequence = env.find_class("java/lang/CharSequence")?;
    let to_string = env.method_id(char_sequence, "toString", "()Ljava/lang/String;")?;
    let value = env.call_object(value, to_string, &[])?;
    if env.get_string(value).as_deref() != Some("123") {
        return None;
    }
    println!("apphost: Android ClipboardManager roundtrip passed");
    Some(())
}

/// Execute Maliit Copy/Cut/Paste on the focused Android editor on main thread.
/// Only lengths and technical errors are logged, never clipboard contents.
fn handle_clipboard_action(env: &JniEnv, root: JObject, action: u8) -> Option<()> {
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let m_view = env.field_id(root_class, "mView", "Landroid/view/View;")?;
    let view = env.object_field(root, m_view);
    if view.is_null() {
        return None;
    }
    let view_class = env.find_class("android/view/View")?;
    let find_focus = env.method_id(view_class, "findFocus", "()Landroid/view/View;")?;
    let focused = env.call_object(view, find_focus, &[])?;
    if focused.is_null() {
        return None;
    }
    if action == 2 {
        let get = shim_symbol("pengudroid_clipboard_get_text")?;
        let get: unsafe extern "C" fn(*mut u8, usize) -> i32 = unsafe { std::mem::transmute(get) };
        let length = unsafe { get(std::ptr::null_mut(), 0) };
        if length < 0 {
            return None;
        }
        let mut bytes = vec![0u8; length as usize];
        let read = unsafe { get(bytes.as_mut_ptr(), bytes.len()) };
        if read != length {
            return None;
        }
        let text = String::from_utf8(bytes).ok()?;
        deliver_input_connection_text(env, root, &text, 0)?;
        println!("apphost: clipboard paste ({} bytes)", text.len());
        return Some(());
    }
    if action > 1 {
        return None;
    }
    let text_view = env.find_class("android/widget/TextView")?;
    let (get_start, get_end, get_text) = (
        env.method_id(text_view, "getSelectionStart", "()I"),
        env.method_id(text_view, "getSelectionEnd", "()I"),
        env.method_id(text_view, "getText", "()Ljava/lang/CharSequence;"),
    );
    let (Some(get_start), Some(get_end), Some(get_text)) = (get_start, get_end, get_text) else {
        return None;
    };
    let start = env.call_int(focused, get_start, &[])?;
    let end = env.call_int(focused, get_end, &[])?;
    if start < 0 || end < 0 || start == end {
        return None;
    }
    let text = env.call_object(focused, get_text, &[])?;
    if text.is_null() {
        return None;
    }
    let char_sequence = env.find_class("java/lang/CharSequence")?;
    let sub = env.method_id(char_sequence, "subSequence", "(II)Ljava/lang/CharSequence;")?;
    let selected = env.call_object(
        text,
        sub,
        &[JValue { i: start.min(end) }, JValue { i: start.max(end) }],
    )?;
    let to_string = env.method_id(char_sequence, "toString", "()Ljava/lang/String;")?;
    let selected = env.call_object(selected, to_string, &[])?;
    let selected = env.get_string_utf16(selected)?;
    let set = shim_symbol("pengudroid_clipboard_set_text")?;
    let set: unsafe extern "C" fn(*const u8, usize) -> i32 = unsafe { std::mem::transmute(set) };
    if unsafe { set(selected.as_ptr(), selected.len()) } != 1 {
        return None;
    }
    println!(
        "apphost: clipboard {} ({} bytes)",
        if action == 0 { "copy" } else { "cut" },
        selected.len()
    );
    if action == 1 {
        deliver_input_connection_text(env, root, "", 0)?;
    }
    Some(())
}

// JNI global references, transferred from the input pump to the main Looper.
// A compatibility check of the tracked key target must run on the window
// thread, after ACTION_DOWN and before ACTION_UP.
static BACK_KEYS: std::sync::Mutex<std::collections::VecDeque<(usize, usize)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

fn queue_back_key(env: &JniEnv, root: JObject, event: JObject) {
    let mut keys = BACK_KEYS.lock().unwrap_or_else(|e| e.into_inner());
    if keys.len() >= 32 {
        return;
    }
    let Some(root) = env.new_global_ref(root) else { return };
    let Some(event) = env.new_global_ref(event) else {
        env.delete_global_ref(root);
        return;
    };
    keys.push_back((root as usize, event as usize));
}

fn drain_back_key(env: &JniEnv) {
    let Some((root, event)) = BACK_KEYS.lock().unwrap_or_else(|e| e.into_inner()).pop_front() else {
        return;
    };
    let root = root as JObject;
    let event = event as JObject;
    let _frame = env.local_frame(96);
    if current_keyboard_root(env).is_some_and(|current| env.is_same_object(root, current)) {
        if let Some(class) = env.find_class("android/view/ViewRootImpl") {
            // Keep the normal input stages (including the IME and WebView).
            // processImmediately is only legal on the ViewRoot's thread.
            let enqueue = env.method_id_quiet(
                class,
                "enqueueInputEvent",
                "(Landroid/view/InputEvent;Landroid/view/InputEventReceiver;IZ)Landroid/view/ViewRootImpl$QueuedInputEvent;",
            );
            if let Some(enqueue) = enqueue {
                #[cfg(any(target_arch = "aarch64", test))]
                yandex_taxi_test::before_back_dispatch(env, root, event);
                env.call_object(root, enqueue, &[
                    JValue { l: event },
                    JValue { l: std::ptr::null_mut() },
                    JValue { i: 0 },
                    JValue { z: 1 },
                ]);
            } else if let Some(dispatch) =
                env.method_id(class, "dispatchInputEvent", "(Landroid/view/InputEvent;)V")
            {
                env.call_void(root, dispatch, &[JValue { l: event }]);
            }
        }
    }
    env.delete_global_ref(root);
    env.delete_global_ref(event);
}

/// Text events are written by the input pump but applied only by the main
/// Looper thread. Calling InputConnection from the pump races DynamicLayout.
static IME_TEXT_EVENTS: std::sync::Mutex<std::collections::VecDeque<(String, i32)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
// Actual Maliit panel visibility is independent from Android editor focus.
static IME_PANEL_HEIGHT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static IME_INSET_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Set from the result of the last `dispatchApplyWindowInsets`: the app
/// handles the keyboard area itself, so the layout fallback leaves it alone.
static IME_INSET_CONSUMED_BY_APP: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
struct SafeAreaBottomAddition {
    content: usize,
    added: i32,
}
static SAFE_AREA_BOTTOM_ADDITIONS: std::sync::Mutex<Vec<SafeAreaBottomAddition>> =
    std::sync::Mutex::new(Vec::new());
struct SafeAreaTopAddition {
    content: usize,
    added: i32,
    backdrop: Option<usize>,
}
static SAFE_AREA_TOP_ADDITIONS: std::sync::Mutex<Vec<SafeAreaTopAddition>> =
    std::sync::Mutex::new(Vec::new());
static DCONF_STATUSBAR_HEIGHT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static DCONF_CUTOUT_HEIGHT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static GUEST_STATUSBAR_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static STATUSBAR_INSET_PENDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static STATUSBAR_LAYOUT_PENDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static SAFE_AREA_LAYOUT_PENDING_SINCE: std::sync::Mutex<Option<std::time::Instant>> =
    std::sync::Mutex::new(None);
static CLIPBOARD_SMOKE_PENDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static NETWORK_SMOKE_PENDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static OUTSIDE_FOCUS_PENDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static EDITOR_FOCUS_REQUEST: std::sync::Mutex<Option<usize>> = std::sync::Mutex::new(None);

fn outside_focus_enabled() -> bool {
    std::env::var("PENGUDROID_CLEAR_FOCUS_ON_OUTSIDE")
        .map(|value| value != "0" && !value.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
}

enum EditorTouchHit {
    Miss,
    Blocked,
    Focused(bool), // whether the editor permits soft input
    Unfocused(JObject), // owned global reference; handed to the main Looper
}

/// The IME fallback must not walk through a touchable overlay to an editor
/// behind it. Follow the front-to-back child order used by ViewGroup, stopping
/// on the first editor or other touchable view. Normal event dispatch is left
/// to Android; this only decides whether to force focus / show the keyboard.
fn text_editor_at_point(env: &JniEnv, x: f32, y: f32) -> Option<EditorTouchHit> {
    struct Probe<'a> {
        env: &'a JniEnv,
        rect: JObject,
        contains: JMethodId,
        view_class: JClass,
        group_class: JClass,
    }
    impl Probe<'_> {
        fn visit(&self, view: JObject, x: i32, y: i32) -> Option<EditorTouchHit> {
            let env = self.env;
            let _frame = env.local_frame(32)?;
            let view_class = self.view_class;
            let visible = env.method_id(view_class, "getVisibility", "()I")?;
            let get_rect = env.method_id(
                view_class, "getGlobalVisibleRect", "(Landroid/graphics/Rect;)Z",
            )?;
            if env.call_int(view, visible, &[])? != 0
                || !env.call_boolean(view, get_rect, &[JValue { l: self.rect }])?
                || !env.call_boolean(self.rect, self.contains, &[JValue { i: x }, JValue { i: y }])?
            {
                return Some(EditorTouchHit::Miss);
            }
            let is_editor = env.method_id(view_class, "onCheckIsTextEditor", "()Z")?;
            if env.call_boolean(view, is_editor, &[])? {
                let enabled = env.method_id(view_class, "isEnabled", "()Z")?;
                if !env.call_boolean(view, enabled, &[])? {
                    return Some(EditorTouchHit::Blocked);
                }
                let focused = env.method_id(view_class, "isFocused", "()Z")?;
                return if env.call_boolean(view, focused, &[])? {
                    Some(EditorTouchHit::Focused(soft_input_allowed(env, view_class, view)?))
                } else {
                    Some(EditorTouchHit::Unfocused(env.new_global_ref(view)?))
                };
            }

            let group = self.group_class;
            let class = env.find_class("java/lang/Class")?;
            let is_instance = env.method_id(class, "isInstance", "(Ljava/lang/Object;)Z")?;
            if env.call_boolean(group, is_instance, &[JValue { l: view }])? {
                let count = env.method_id(group, "getChildCount", "()I")?;
                let child_at = env.method_id(group, "getChildAt", "(I)Landroid/view/View;")?;
                let order_enabled = env.method_id(group, "isChildrenDrawingOrderEnabled", "()Z")?;
                let order = env.call_boolean(view, order_enabled, &[])?
                    .then(|| env.method_id(group, "getChildDrawingOrder", "(I)I"))
                    .flatten();
                let get_z = env.method_id(view_class, "getZ", "()F")?;
                let mut children = Vec::new();
                for position in (0..env.call_int(view, count, &[])?).rev() {
                    let index = match order {
                        Some(order) => env.call_int(view, order, &[JValue { i: position }])?,
                        None => position,
                    };
                    let child = env.call_object(view, child_at, &[JValue { i: index }])?;
                    if !child.is_null() {
                        children.push((child, env.call_float(child, get_z, &[])?));
                    }
                }
                // Stable sort preserves reverse drawing order for siblings at equal Z.
                children.sort_by(|a, b| b.1.total_cmp(&a.1));
                for (child, _) in children {
                    match self.visit(child, x, y)? {
                        EditorTouchHit::Miss => continue,
                        hit => return Some(hit),
                    }
                }
            }
            for name in ["isClickable", "isLongClickable", "isContextClickable"] {
                let method = env.method_id(view_class, name, "()Z")?;
                if env.call_boolean(view, method, &[])? {
                    return Some(EditorTouchHit::Blocked);
                }
            }
            // setOnTouchListener does not set the clickable flag.
            let listener_info = env.field_id(view_class, "mListenerInfo", "Landroid/view/View$ListenerInfo;")?;
            let info = env.object_field(view, listener_info);
            if !info.is_null() {
                let info_class = env.find_class("android/view/View$ListenerInfo")?;
                let listener = env.field_id(info_class, "mOnTouchListener", "Landroid/view/View$OnTouchListener;")?;
                if !env.object_field(info, listener).is_null() {
                    return Some(EditorTouchHit::Blocked);
                }
            }
            Some(EditorTouchHit::Miss)
        }
    }

    let _frame = env.local_frame(32)?;
    let root = current_keyboard_root(env)?;
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let view_field = env.field_id(root_class, "mView", "Landroid/view/View;")?;
    let view = env.object_field(root, view_field);
    if view.is_null() {
        return None;
    }
    let (left, top) = window_origin(env, root_class, root);
    let (rect_class, rect) = new_instance(env, "android/graphics/Rect")?;
    Probe {
        env,
        rect,
        contains: env.method_id(rect_class, "contains", "(II)Z")?,
        view_class: env.find_class("android/view/View")?,
        group_class: env.find_class("android/view/ViewGroup")?,
    }
    .visit(view, (x - left).round() as i32, (y - top).round() as i32)
}

fn request_editor_focus_on_main(env: &JniEnv) {
    let editor = EDITOR_FOCUS_REQUEST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let Some(editor) = editor else { return };
    let editor = editor as JObject;
    let result = (|| -> Option<()> {
        let view_class = env.find_class("android/view/View")?;
        let request = env.method_id(view_class, "requestFocus", "()Z")?;
        if !env.call_boolean(editor, request, &[])? {
            eprintln!("apphost: Android editor requestFocus rejected after tap");
            return None;
        }
        let show = soft_input_allowed(env, view_class, editor).unwrap_or(false);
        if let Some(symbol) = shim_symbol("pengudroid_set_ime_state") {
            let set_ime: unsafe extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(symbol) };
            if unsafe { set_ime(i32::from(show)) } == 1 {
                note_ime_request(show);
            }
        }
        println!("apphost: restored Android editor focus; soft-input show={show}");
        Some(())
    })();
    env.delete_global_ref(editor);
    let _ = result;
}

/// Return true outside the focused editor, false inside, or None without one.
fn text_focus_hit(env: &JniEnv, x: f32, y: f32) -> Option<bool> {
    let _frame = env.local_frame(32)?;
    let root = current_keyboard_root(env)?;
    let (root_class, view_class) = (
        env.find_class("android/view/ViewRootImpl")?,
        env.find_class("android/view/View")?,
    );
    let (view_field, find_focus, is_editor) = (
        env.field_id(root_class, "mView", "Landroid/view/View;")?,
        env.method_id(view_class, "findFocus", "()Landroid/view/View;")?,
        env.method_id(view_class, "onCheckIsTextEditor", "()Z")?,
    );
    let view = env.object_field(root, view_field);
    if view.is_null() {
        return None;
    }
    let focused = env.call_object(view, find_focus, &[])?;
    if focused.is_null() || env.call_boolean(focused, is_editor, &[]) != Some(true) {
        return None;
    }
    text_view_contains(env, root, focused, x, y).map(|contains| !contains)
}

fn text_view_contains(env: &JniEnv, root: JObject, view: JObject, x: f32, y: f32) -> Option<bool> {
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let view_class = env.find_class("android/view/View")?;
    let rect_class = env.find_class("android/graphics/Rect")?;
    let (ctor, get_rect, contains) = (
        env.method_id(rect_class, "<init>", "()V")?,
        env.method_id(
            view_class,
            "getGlobalVisibleRect",
            "(Landroid/graphics/Rect;)Z",
        )?,
        env.method_id(rect_class, "contains", "(II)Z")?,
    );
    let rect = env.new_object(rect_class, ctor, &[])?;
    if env.call_boolean(view, get_rect, &[JValue { l: rect }]) != Some(true) {
        return None;
    }
    let (left, top) = window_origin(env, root_class, root);
    env.call_boolean(
        rect,
        contains,
        &[
            JValue { i: (x - left).round() as i32 },
            JValue { i: (y - top).round() as i32 },
        ],
    )
}

fn clear_outside_text_focus_on_main(env: &JniEnv) {
    let Some(root) = current_keyboard_root(env) else {
        return;
    };
    let (Some(root_class), Some(view_class)) = (
        env.find_class("android/view/ViewRootImpl"),
        env.find_class("android/view/View"),
    ) else {
        return;
    };
    let (Some(view_field), Some(find_focus), Some(clear_focus)) = (
        env.field_id(root_class, "mView", "Landroid/view/View;"),
        env.method_id(view_class, "findFocus", "()Landroid/view/View;"),
        env.method_id(view_class, "clearFocus", "()V"),
    ) else {
        return;
    };
    let view = env.object_field(root, view_field);
    if view.is_null() {
        return;
    }
    let focused = env.call_object(view, find_focus, &[]);
    let Some(focused) = focused.filter(|focused| !focused.is_null()) else {
        return;
    };
    env.call_void(focused, clear_focus, &[]);
    if let Some(symbol) = shim_symbol("pengudroid_set_ime_state") {
        let set_ime: unsafe extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(symbol) };
        if unsafe { set_ime(0) } == 1 {
            note_ime_request(false);
        }
    }
    println!("apphost: cleared text focus after outside tap");
}

fn drain_ime_text_events(env: &JniEnv) {
    loop {
        let Some((text, mode)) = IME_TEXT_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
        else {
            break;
        };
        let Some(_frame) = env.local_frame(64) else {
            break;
        };
        let Some(root) = current_keyboard_root(env) else {
            continue;
        };
        if mode >= 3 {
            let _ = handle_clipboard_action(env, root, (mode - 3) as u8);
            continue;
        }
        let _ = deliver_input_connection_text(env, root, &text, mode);
    }
}

fn current_keyboard_root(env: &JniEnv) -> Option<JObject> {
    let wmg_class = env.find_class("android/view/WindowManagerGlobal")?;
    let get_instance = env.static_method_id(
        wmg_class,
        "getInstance",
        "()Landroid/view/WindowManagerGlobal;",
    )?;
    let wmg = env.call_static_object(wmg_class, get_instance, &[])?;
    let roots_field = env.field_id(wmg_class, "mRoots", "Ljava/util/ArrayList;")?;
    let roots = env.object_field(wmg, roots_field);
    if roots.is_null() {
        return None;
    }
    let list_class = env.find_class("java/util/ArrayList")?;
    let size = env.method_id(list_class, "size", "()I")?;
    let get = env.method_id(list_class, "get", "(I)Ljava/lang/Object;")?;
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    keyboard_root(env, roots, root_class, size, get)
}

/// Apply opt-in View-mutating diagnostics only on the main Looper thread.
/// When the first Activity started being resumed; the main-thread warm-up
/// waits for its first frame.
static ACTIVITY_STARTED_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MAIN_WARMUP_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Text layout and `View` construction need the main thread (they crashed
/// the process from another one); run them once, on the main Looper, after
/// the first frame had time to appear. See [`spawn_framework_warmup`].
fn warm_on_main_thread_once(env: &JniEnv) {
    use std::sync::atomic::Ordering;
    if MAIN_WARMUP_DONE.load(Ordering::Acquire) {
        return;
    }
    let started = ACTIVITY_STARTED_MS.load(Ordering::Acquire);
    if started == 0 || monotonic_ms() < started as u128 + 1500 {
        return;
    }
    MAIN_WARMUP_DONE.store(true, Ordering::Release);
    let total = std::time::Instant::now();
    let _frame = env.local_frame(64);
    for (name, step) in [
        ("text layout", warm_text as fn(&JniEnv) -> Option<()>),
        ("views", warm_views),
    ] {
        let step_started = std::time::Instant::now();
        let done = step(env).is_some();
        println!(
            "apphost: warm-up {name} (main thread): {} in {} ms",
            if done { "done" } else { "unavailable" },
            step_started.elapsed().as_millis()
        );
    }
    println!(
        "apphost: main-thread warm-up finished in {} ms",
        total.elapsed().as_millis()
    );
}

/// The waker and the main Looper must agree on what can actually run.
/// A hidden window has no keyboard root. Keep its latest insets pending;
/// the visibility event wakes the Looper independently on focus restoration.
fn deferred_window_updates_pending() -> bool {
    OUTSIDE_FOCUS_PENDING.load(std::sync::atomic::Ordering::Acquire)
        || EDITOR_FOCUS_REQUEST.lock().unwrap_or_else(|e| e.into_inner()).is_some()
        || host_visibility::root_updates_ready(host_visibility::focused(), &[
            &STATUSBAR_INSET_PENDING,
            &IME_INSET_PENDING,
            &STATUSBAR_LAYOUT_PENDING,
            &CLIPBOARD_SMOKE_PENDING,
            &NETWORK_SMOKE_PENDING,
        ])
}

fn apply_deferred_window_updates(env: &JniEnv) {
    use std::sync::atomic::Ordering;
    warm_on_main_thread_once(env);
    if !deferred_window_updates_pending() {
        return;
    }
    request_editor_focus_on_main(env);
    if OUTSIDE_FOCUS_PENDING.swap(false, Ordering::AcqRel) {
        clear_outside_text_focus_on_main(env);
    }
    let Some(root) = current_keyboard_root(env) else {
        return;
    };
    let status_update = STATUSBAR_INSET_PENDING.swap(false, Ordering::AcqRel);
    let ime_update = IME_INSET_PENDING.swap(false, Ordering::AcqRel);
    if ime_update {
        let _ = sync_ime_insets_controller(env, root, ime_inset_height() > 0);
    }
    if (status_update || ime_update) && apply_safe_area_insets(env, root, status_update).is_some() {
        *SAFE_AREA_LAYOUT_PENDING_SINCE
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        STATUSBAR_LAYOUT_PENDING.store(true, Ordering::Release);
    }
    if STATUSBAR_LAYOUT_PENDING.load(Ordering::Acquire)
        && ensure_safe_area_layout_insets(env, root).is_some()
    {
        STATUSBAR_LAYOUT_PENDING.store(false, Ordering::Release);
        *SAFE_AREA_LAYOUT_PENDING_SINCE
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
    if CLIPBOARD_SMOKE_PENDING.swap(false, Ordering::AcqRel) {
        let _ = run_android_clipboard_smoke(env, root);
    }
    if NETWORK_SMOKE_PENDING.swap(false, Ordering::AcqRel) {
        let _ = run_android_network_smoke(env, root);
    }
}

fn keyboard_root(
    env: &JniEnv,
    roots: JObject,
    root_class: JClass,
    size: JMethodId,
    get: JMethodId,
) -> Option<JObject> {
    keyboard_root_for_input(env, roots, root_class, size, get).map(|(root, _)| root)
}

fn keyboard_root_for_input(
    env: &JniEnv,
    roots: JObject,
    root_class: JClass,
    size: JMethodId,
    get: JMethodId,
) -> Option<(JObject, (i32, i32))> {
    let view_class = env.find_class("android/view/View")?;
    let params_class = env.find_class("android/view/WindowManager$LayoutParams")?;
    let params_field = env.field_id(
        root_class,
        "mWindowAttributes",
        "Landroid/view/WindowManager$LayoutParams;",
    )?;
    let view_field = env.field_id(root_class, "mView", "Landroid/view/View;")?;
    let flags_field = env.field_id(params_class, "flags", "I")?;
    let type_field = env.field_id(params_class, "type", "I")?;
    let visibility = env.method_id(view_class, "getVisibility", "()I")?;
    let has_focus = env.method_id(view_class, "hasWindowFocus", "()Z")?;
    let change_focus = env.method_id(root_class, "windowFocusChanged", "(Z)V")?;
    let stopped = env.field_id(root_class, "mStopped", "Z")?;
    let count = env.call_int(roots, size, &[])?;
    let order = window_scene::InputOrder::current(env, roots, count);
    let mut windows = Vec::new();
    let mut target = None;
    for i in 0..count {
        let Some(root) = env.call_object(roots, get, &[JValue { i }]) else {
            continue;
        };
        if root.is_null() {
            continue;
        }
        let view = env.object_field(root, view_field);
        let params = env.object_field(root, params_field);
        if view.is_null() || params.is_null() {
            continue;
        }
        windows.push((root, view));
        let flags = env.int_field(params, flags_field);
        // FLAG_NOT_FOCUSABLE and hidden roots cannot take physical keys. Do
        // not require a valid Surface here: popup replacement briefly makes
        // the Java Surface invalid while the dialog is still modal and visible.
        // Sending that interval's events to the parent instead leaves the UI
        // apparently unresponsive and blocks every subsequent touch.
        if flags & 8 != 0
            || env.boolean_field(root, stopped)
            || env.call_int(view, visibility, &[]) != Some(0)
        {
            continue;
        }
        let kind = env.int_field(params, type_field);
        let rank = order.rank(kind, i);
        if target.as_ref().map_or(true, |(best, _, _)| rank > *best) {
            target = Some((rank, root, kind));
        }
    }
    if !host_visibility::focused() {
        target = None;
    }
    for (root, view) in windows {
        let focused = target.is_some_and(|(_, selected, _)| env.is_same_object(root, selected));
        if env.call_boolean(view, has_focus, &[]) != Some(focused) {
            env.call_void(root, change_focus, &[JValue { z: focused as u8 }]);
        }
    }
    let (rank, target, kind) = target?;
    println!(
        "input: keyboard_root selected {target:p} type={kind} index={} among {count}",
        rank.1
    );
    Some((target, rank))
}

fn rect_contains([left, top, right, bottom]: [i32; 4], [x, y]: [f32; 2]) -> bool {
    x >= left as f32 && y >= top as f32 && x < right as f32 && y < bottom as f32
}

// Snapshot the Java Region on the main Looper. The input thread must not
// traverse the underlying native Region while Android is mutating it.
fn popup_touch_regions() -> &'static std::sync::Mutex<std::collections::HashMap<u64, Vec<[i32; 4]>>> {
    static REGIONS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<u64, Vec<[i32; 4]>>>> =
        std::sync::OnceLock::new();
    REGIONS.get_or_init(Default::default)
}

fn is_touchable_accessory(window_type: i32, flags: i32) -> bool {
    const FLAG_NOT_FOCUSABLE: i32 = 0x8;
    const FLAG_NOT_TOUCHABLE: i32 = 0x10;
    (1000..=1999).contains(&window_type)
        && flags & (FLAG_NOT_FOCUSABLE | FLAG_NOT_TOUCHABLE) == FLAG_NOT_FOCUSABLE
}

/// Selection handles and toolbars do not take keyboard focus, but still own
/// pointer gestures that start in their actual touchable region. Never use
/// the composition buffer size for this test: those buffers can be as large
/// as the whole display even for a single handle.
fn touchable_popup_at(
    env: &JniEnv,
    roots: JObject,
    root_class: JClass,
    size: JMethodId,
    get: JMethodId,
    [x, y]: [f32; 2],
) -> Option<((i32, i32), JObject)> {
    if std::env::var_os("PENGUDROID_QT_HOST").is_none() || roots.is_null() {
        return None;
    }
    let params_class = env.find_class("android/view/WindowManager$LayoutParams")?;
    let view_class = env.find_class("android/view/View")?;
    let params_field = env.field_id(root_class, "mWindowAttributes", "Landroid/view/WindowManager$LayoutParams;")?;
    let view_field = env.field_id(root_class, "mView", "Landroid/view/View;")?;
    let type_field = env.field_id(params_class, "type", "I")?;
    let flags_field = env.field_id(params_class, "flags", "I")?;
    let visibility = env.method_id(view_class, "getVisibility", "()I")?;
    let added = env.field_id(root_class, "mAdded", "Z")?;
    let stopped = env.field_id(root_class, "mStopped", "Z")?;
    let system = env.find_class("java/lang/System")?;
    let identity = env.static_method_id(system, "identityHashCode", "(Ljava/lang/Object;)I")?;
    let count = env.call_int(roots, size, &[])?;
    let order = window_scene::InputOrder::current(env, roots, count);
    let mut best = None;
    for i in 0..count {
        let Some(root) = env.call_object(roots, get, &[JValue { i }]).filter(|r| !r.is_null()) else {
            continue;
        };
        let Some(_frame) = env.local_frame(48) else { continue };
        let params = env.object_field(root, params_field);
        if params.is_null() || !env.boolean_field(root, added) || env.boolean_field(root, stopped) {
            continue;
        }
        let window_type = env.int_field(params, type_field);
        if !is_touchable_accessory(window_type, env.int_field(params, flags_field)) {
            continue;
        }
        let view = env.object_field(root, view_field);
        if view.is_null() || env.call_int(view, visibility, &[]) != Some(0) {
            continue;
        }
        let (ox, oy) = window_origin(env, root_class, root);
        let point = [x - ox, y - oy];
        let root_id = env.call_static_int(system, identity, &[JValue { l: root }])? as u32 as u64;
        let region_hit = popup_touch_regions().lock().unwrap_or_else(|e| e.into_inner())
            .get(&root_id).map(|rects| rects.iter().any(|rect| rect_contains(*rect, point)));
        let hit = region_hit.or_else(|| {
            let dimension = |getter, attr| {
                let size = env.call_int(view, env.method_id(view_class, getter, "()I")?, &[])?;
                let requested = env.int_field(params, env.field_id(params_class, attr, "I")?);
                Some(if requested > 0 { size.min(requested) } else { size })
            };
            Some(rect_contains([0, 0, dimension("getWidth", "width")?, dimension("getHeight", "height")?], point))
        });
        let rank = order.rank(window_type, i);
        if hit == Some(true) && best.as_ref().is_none_or(|(previous, _)| rank > *previous) {
            best = Some((rank, root));
        }
    }
    best
}

fn snapshot_popup_touch_region(
    env: &JniEnv,
    root_class: JClass,
    root: JObject,
) -> Option<Vec<[i32; 4]>> {
    let _frame = env.local_frame(32)?;
    let insets = env.object_field(root, env.field_id(
        root_class, "mLastGivenInsets", "Landroid/view/ViewTreeObserver$InternalInsetsInfo;",
    )?);
    if insets.is_null() {
        return None;
    }
    let class = env.find_class("android/view/ViewTreeObserver$InternalInsetsInfo")?;
    const TOUCHABLE_INSETS_REGION: i32 = 3;
    if env.int_field(insets, env.field_id(class, "mTouchableInsets", "I")?) != TOUCHABLE_INSETS_REGION {
        return None;
    }
    let region = env.object_field(insets, env.field_id(class, "touchableRegion", "Landroid/graphics/Region;")?);
    let iterator_class = env.find_class("android/graphics/RegionIterator")?;
    let ctor = env.method_id(iterator_class, "<init>", "(Landroid/graphics/Region;)V")?;
    let iterator = env.new_object(iterator_class, ctor, &[JValue { l: region }])?;
    let next = env.method_id(iterator_class, "next", "(Landroid/graphics/Rect;)Z")?;
    let (rect_class, rect) = new_instance(env, "android/graphics/Rect")?;
    let fields = [
        env.field_id(rect_class, "left", "I")?, env.field_id(rect_class, "top", "I")?,
        env.field_id(rect_class, "right", "I")?, env.field_id(rect_class, "bottom", "I")?,
    ];
    let mut rects = Vec::new();
    while rects.len() < 128 && env.call_boolean(iterator, next, &[JValue { l: rect }])? {
        rects.push(fields.map(|field| env.int_field(rect, field)));
    }
    Some(rects)
}

/// Convert compositor coordinates into the selected Android window's local
/// coordinates. `ViewRootImpl.dispatchInputEvent` is normally reached after
/// InputEventReceiver has removed the window-frame origin; calling it directly
/// must perform the same translation for dialogs and popup windows.
fn window_origin(env: &JniEnv, root_class: JClass, root: JObject) -> (f32, f32) {
    let Some(frame_field) = env.field_id(root_class, "mWinFrame", "Landroid/graphics/Rect;") else {
        return (0.0, 0.0);
    };
    let frame = env.object_field(root, frame_field);
    if frame.is_null() {
        return (0.0, 0.0);
    }
    let Some(rect_class) = env.find_class("android/graphics/Rect") else {
        return (0.0, 0.0);
    };
    let edge = |name| {
        env.field_id(rect_class, name, "I")
            .map(|field| env.int_field(frame, field))
            .unwrap_or(0)
    };
    let bounds = normalized_root_frame(
        [edge("left"), edge("top"), edge("right"), edge("bottom")],
        [surface_w(), surface_h()],
    );
    let [left, top, _, _] = bounds;
    (|| {
        let view = env.object_field(root, env.field_id(root_class, "mView", "Landroid/view/View;")?);
        if view.is_null() {
            return None;
        }
        let view_class = env.find_class("android/view/View")?;
        let view_offset = |method: &str| {
            env.method_id(view_class, method, "()F")
                .and_then(|id| env.call_float(view, id, &[]))
                .unwrap_or(0.0)
        };
        let params = env
            .field_id(root_class, "mWindowAttributes", "Landroid/view/WindowManager$LayoutParams;")
            .map(|id| env.object_field(root, id))
            .unwrap_or(std::ptr::null_mut());
        let [x, y] = fallback_popup_frame(env, params, view, bounds)
            .map(|[x, y, _, _]| [x, y])
            .unwrap_or([left, top]);
        let [center_x, center_y] = (|| {
            if bounds != [0, 0, surface_w(), surface_h()] || params.is_null() {
                return None;
            }
            let class = env.find_class("android/view/WindowManager$LayoutParams")?;
            let window_type = env.int_field(params, env.field_id(class, "type", "I")?);
            let gravity = env.int_field(params, env.field_id(class, "gravity", "I")?);
            Some(centered_application_dialog_axes(window_type, gravity))
        })()
        .unwrap_or([false, false]);
        // getX/getY include the layout left/top as well as the translation.
        // Legacy centering uses both to place the decor inside the buffer.
        Some((
            x as f32 + view_offset(if center_x { "getX" } else { "getTranslationX" }),
            y as f32 + view_offset(if center_y { "getY" } else { "getTranslationY" }),
        ))
    })()
    .unwrap_or((left as f32, top as f32))
}

fn centered_application_dialog_axes(window_type: i32, gravity: i32) -> [bool; 2] {
    const TYPE_APPLICATION: i32 = 2;
    [
        window_type == TYPE_APPLICATION && gravity & 0x7 == 0x1,
        window_type == TYPE_APPLICATION && gravity & 0x70 == 0x10,
    ]
}

/// Poll the first `ViewRootImpl` from a host thread and print what the draw
/// path is doing.
///
/// The main thread is inside `Looper.loop()` by the time this runs, so the only
/// way to observe `performDraw` from the outside is to read the fields it
/// mutates. `mAttachInfo.mDrawingTime` is written by `ViewRootImpl.draw()`, so a
/// non-zero value proves the draw path was entered.
fn dump_main_java_stack(env: &JniEnv) {
    let _frame = env.local_frame(128);
    // Do not use Thread.getAllStackTraces here. It suspends every Java thread;
    // while RenderThread is blocked in native HWUI initialization that request
    // can itself wait forever and hides the very stack we need. The main Looper
    // exposes its Thread directly, so only that thread needs inspecting.
    let Some(looper_class) = env.find_class("android/os/Looper") else {
        return;
    };
    let Some(get_main) =
        env.static_method_id(looper_class, "getMainLooper", "()Landroid/os/Looper;")
    else {
        return;
    };
    let Some(looper) = env.call_static_object(looper_class, get_main, &[]) else {
        return;
    };
    if looper.is_null() {
        return;
    }
    let Some(get_thread) = env.method_id(looper_class, "getThread", "()Ljava/lang/Thread;") else {
        return;
    };
    let Some(thread) = env.call_object(looper, get_thread, &[]) else {
        return;
    };
    if thread.is_null() {
        return;
    }
    let Some(thread_class) = env.find_class("java/lang/Thread") else {
        return;
    };
    let Some(get_stack) = env.method_id(
        thread_class,
        "getStackTrace",
        "()[Ljava/lang/StackTraceElement;",
    ) else {
        return;
    };
    let Some(frames) = env.call_object(thread, get_stack, &[]) else {
        return;
    };
    let Some(element_class) = env.find_class("java/lang/StackTraceElement") else {
        return;
    };
    let Some(to_string) = env.method_id(element_class, "toString", "()Ljava/lang/String;") else {
        return;
    };
    println!("apphost: Java stack for main");
    for line in stack_lines(&env, frames, element_class, to_string, 64) {
        println!("apphost:   at {line}");
    }
}

/// `StackTraceElement.toString()` of the first `limit` frames.
fn stack_lines(
    env: &JniEnv,
    frames: JObject,
    element_class: JClass,
    to_string: JMethodId,
    limit: i32,
) -> Vec<String> {
    let mut lines = Vec::new();
    for index in 0..env.array_length(frames).min(limit) {
        let frame = env.array_get(frames, index);
        if frame.is_null() {
            continue;
        }
        if let Some(line) = env
            .call_object(frame, to_string, &[])
            .and_then(|line| env.get_string(line))
        {
            lines.push(line);
        }
    }
    lines
}

/// The main thread's stack, innermost frame first, without the looper plumbing
/// at its root.
fn main_java_stack(env: &JniEnv) -> Vec<String> {
    let _frame = env.local_frame(256);
    let Some(looper_class) = env.find_class("android/os/Looper") else {
        return Vec::new();
    };
    let Some(get_main) =
        env.static_method_id(looper_class, "getMainLooper", "()Landroid/os/Looper;")
    else {
        return Vec::new();
    };
    let Some(looper) = env.call_static_object(looper_class, get_main, &[]) else {
        return Vec::new();
    };
    let Some(get_thread) = env.method_id(looper_class, "getThread", "()Ljava/lang/Thread;") else {
        return Vec::new();
    };
    let Some(thread) = env.call_object(looper, get_thread, &[]) else {
        return Vec::new();
    };
    if thread.is_null() {
        return Vec::new();
    }
    let Some(thread_class) = env.find_class("java/lang/Thread") else {
        return Vec::new();
    };
    let Some(get_stack) = env.method_id(
        thread_class,
        "getStackTrace",
        "()[Ljava/lang/StackTraceElement;",
    ) else {
        return Vec::new();
    };
    let Some(frames) = env.call_object(thread, get_stack, &[]) else {
        return Vec::new();
    };
    let Some(element_class) = env.find_class("java/lang/StackTraceElement") else {
        return Vec::new();
    };
    let Some(to_string) = env.method_id(element_class, "toString", "()Ljava/lang/String;") else {
        return Vec::new();
    };
    stack_lines(env, frames, element_class, to_string, 48)
}

/// Load what a list's rows touch for the first time, off the main thread.
///
/// The first swipe through MAX's Chats list stalled for 120-300 ms with the
/// main thread inside `SimpleDateFormat.format`: ICU's number and date
/// formatting loads its resource bundles, groupers and number systems for the
/// locale the first time a row's timestamp is formatted, and on this device
/// that is a third of a second. Text measurement, `Uri` decoding and colours
/// cost the same the first time a row needs them. A thread attached after
/// the first frame runs each of those once for nothing; the caches they fill
/// are process-wide. Text layout and `TextView` construction follow on the
/// main thread after its first frame ([`warm_on_main_thread_once`]).
/// `PENGUDROID_WARMUP=0` disables it, `PENGUDROID_WARMUP_DELAY_MS` (1500)
/// postpones it past startup.
fn spawn_framework_warmup(env: &JniEnv) {
    if std::env::var("PENGUDROID_WARMUP").is_ok_and(|value| value.trim() == "0") {
        MAIN_WARMUP_DONE.store(true, std::sync::atomic::Ordering::Release);
        return;
    }
    let delay = std::env::var("PENGUDROID_WARMUP_DELAY_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(1500);
    let Some(vm) = env.get_java_vm() else {
        return;
    };
    let vm_addr = vm as usize;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(delay));
        let Some(env) = attach_current_thread(vm_addr as *mut c_void) else {
            return;
        };
        let started = std::time::Instant::now();
        // Formatting and URI decoding proved safe from this thread;
        // `Collator.getInstance()` from it tripped an ART class-state check
        // ("klass->IsResolved() ... state=NotReady") on an imageless runtime.
        let steps: [(&str, fn(&JniEnv) -> Option<()>); 4] = [
            ("dates", warm_dates),
            ("numbers", warm_numbers),
            ("java.time", warm_java_time),
            ("uri and colour", warm_uri_colour),
        ];
        for (name, step) in steps {
            let _frame = env.local_frame(64);
            let step_started = std::time::Instant::now();
            let done = step(&env).is_some();
            println!(
                "apphost: warm-up {name}: {} in {} ms",
                if done { "done" } else { "unavailable" },
                step_started.elapsed().as_millis()
            );
        }
        println!("apphost: warm-up finished in {} ms", started.elapsed().as_millis());
    });
}

/// Call the no-argument or integer-argument static factory `name` of
/// `class_name` and `format` its result with `value`.
fn warm_format(
    env: &JniEnv,
    class_name: &str,
    factory: &str,
    factory_args: &[JValue],
    format: &str,
    value: JValue,
) -> Option<()> {
    let class = env.find_class_quiet(class_name)?;
    let arg_types: String = factory_args
        .iter()
        .map(|_| "I".to_string())
        .collect::<Vec<_>>()
        .join("");
    let factory_sig = if arg_types.is_empty() {
        format!("()L{class_name};")
    } else {
        format!("({arg_types})L{class_name};")
    };
    let factory = env.static_method_id_quiet(class, factory, &factory_sig)?;
    let formatter = env.call_static_object(class, factory, factory_args)?;
    let format = env.method_id(class, "format", format)?;
    env.call_object(formatter, format, &[value]);
    Some(())
}

fn warm_dates(env: &JniEnv) -> Option<()> {
    let date_class = env.find_class_quiet("java/util/Date")?;
    let date = env.new_object(
        date_class,
        env.method_id(date_class, "<init>", "()V")?,
        &[],
    )?;
    for (factory, args) in [
        ("getTimeInstance", vec![JValue { i: 3 }]),
        ("getTimeInstance", vec![JValue { i: 2 }]),
        ("getDateInstance", vec![JValue { i: 3 }]),
        ("getDateInstance", vec![JValue { i: 2 }]),
        ("getDateTimeInstance", vec![JValue { i: 2 }, JValue { i: 2 }]),
        ("getInstance", vec![]),
    ] {
        let _ = warm_format(
            env,
            "java/text/DateFormat",
            factory,
            &args,
            "(Ljava/util/Date;)Ljava/lang/String;",
            JValue { l: date },
        );
    }
    let simple = env.find_class_quiet("java/text/SimpleDateFormat")?;
    let ctor = env.method_id(simple, "<init>", "(Ljava/lang/String;)V")?;
    let format = env.method_id(simple, "format", "(Ljava/util/Date;)Ljava/lang/String;")?;
    for pattern in ["d MMM", "HH:mm", "EEE, d MMM yyyy HH:mm:ss Z", "yyyyMMddHHmmss", "h:mm a"] {
        let pattern = env.new_string(pattern);
        let Some(formatter) = env.new_object(simple, ctor, &[JValue { l: pattern }]) else {
            continue;
        };
        env.call_object(formatter, format, &[JValue { l: date }]);
    }
    Some(())
}

fn warm_numbers(env: &JniEnv) -> Option<()> {
    for factory in [
        "getInstance",
        "getNumberInstance",
        "getIntegerInstance",
        "getCurrencyInstance",
        "getPercentInstance",
    ] {
        let _ = warm_format(
            env,
            "java/text/NumberFormat",
            factory,
            &[],
            "(D)Ljava/lang/String;",
            JValue { d: 1234567.891 },
        );
    }
    let locale_class = env.find_class_quiet("java/util/Locale")?;
    let default = env.static_method_id_quiet(locale_class, "getDefault", "()Ljava/util/Locale;")?;
    let locale = env.call_static_object(locale_class, default, &[])?;
    let _ = warm_format(
        env,
        "java/text/NumberFormat",
        "getCurrencyInstance",
        &[],
        "(D)Ljava/lang/String;",
        JValue { d: 12.5 },
    );
    let class = env.find_class_quiet("android/icu/text/NumberFormat")?;
    let factory = env.static_method_id_quiet(
        class,
        "getCurrencyInstance",
        "(Ljava/util/Locale;)Landroid/icu/text/NumberFormat;",
    )?;
    let formatter = env.call_static_object(class, factory, &[JValue { l: locale }])?;
    let format = env.method_id(class, "format", "(D)Ljava/lang/String;")?;
    env.call_object(formatter, format, &[JValue { d: 9999.5 }]);
    Some(())
}

fn warm_java_time(env: &JniEnv) -> Option<()> {
    let formatter_class = env.find_class_quiet("java/time/format/DateTimeFormatter")?;
    let pattern = env.new_string("d MMM uuuu HH:mm");
    let of_pattern = env.static_method_id_quiet(
        formatter_class,
        "ofPattern",
        "(Ljava/lang/String;)Ljava/time/format/DateTimeFormatter;",
    )?;
    let formatter = env.call_static_object(formatter_class, of_pattern, &[JValue { l: pattern }])?;
    let now_class = env.find_class_quiet("java/time/ZonedDateTime")?;
    let now = env.static_method_id_quiet(
        now_class,
        "now",
        "()Ljava/time/ZonedDateTime;",
    )?;
    let now = env.call_static_object(now_class, now, &[])?;
    let format = env.method_id(
        formatter_class,
        "format",
        "(Ljava/time/temporal/TemporalAccessor;)Ljava/lang/String;",
    )?;
    env.call_object(formatter, format, &[JValue { l: now }]);
    // The localized styles load java.time's own locale data.
    let style_class = env.find_class_quiet("java/time/format/FormatStyle")?;
    let medium = env.static_field_id(style_class, "MEDIUM", "Ljava/time/format/FormatStyle;")?;
    for factory in ["ofLocalizedTime", "ofLocalizedDate"] {
        let Some(id) = env.static_method_id_quiet(
            formatter_class,
            factory,
            "(Ljava/time/format/FormatStyle;)Ljava/time/format/DateTimeFormatter;",
        ) else {
            continue;
        };
        let style = env.static_object_field(style_class, medium);
        if style.is_null() {
            continue;
        }
        if let Some(localized) = env.call_static_object(formatter_class, id, &[JValue { l: style }]) {
            env.call_object(localized, format, &[JValue { l: now }]);
        }
    }
    Some(())
}


fn warm_text(env: &JniEnv) -> Option<()> {
    let paint_class = env.find_class_quiet("android/text/TextPaint")?;
    let paint = env.new_object(
        paint_class,
        env.method_id(paint_class, "<init>", "()V")?,
        &[],
    )?;
    let sample = "Hello, список чатов 12:30";
    let text = env.new_string(sample);
    let text_end = sample.encode_utf16().count() as i32;
    let boring = env.find_class_quiet("android/text/BoringLayout");
    if let Some(boring) = boring {
        if let Some(is_boring) = env.static_method_id_quiet(
            boring,
            "isBoring",
            "(Ljava/lang/CharSequence;Landroid/text/TextPaint;)Landroid/text/BoringLayout;",
        ) {
            let layout =
                env.call_static_object(boring, is_boring, &[JValue { l: text }, JValue { l: paint }]);
            println!(
                "apphost: warm-up text: BoringLayout.isBoring -> {}",
                if layout.is_some() { "ok" } else { "none" }
            );
        }
    }
    let builder_class = env.find_class_quiet("android/text/StaticLayout$Builder")?;
    let obtain = env.static_method_id_quiet(
        builder_class,
        "obtain",
        "(Ljava/lang/CharSequence;IILandroid/text/TextPaint;I)Landroid/text/StaticLayout$Builder;",
    )?;
    let builder = env.call_static_object(
        builder_class,
        obtain,
        &[
            JValue { l: text },
            JValue { i: 0 },
            JValue { i: text_end },
            JValue { l: paint },
            JValue { i: 540 },
        ],
    )?;
    println!("apphost: warm-up text: StaticLayout.Builder.obtain ok");
    let build = env.method_id(builder_class, "build", "()Landroid/text/StaticLayout;")?;
    let layout = env.call_object(builder, build, &[]);
    println!(
        "apphost: warm-up text: StaticLayout.build -> {}",
        if layout.is_some() { "ok" } else { "none" }
    );
    let paint_class = env.find_class_quiet("android/graphics/Paint")?;
    let measure = env.method_id(paint_class, "measureText", "(Ljava/lang/String;)F")?;
    let width = env.call_float(paint, measure, &[JValue { l: text }]);
    println!("apphost: warm-up text: measureText -> {width:?}");
    let bounds = env.find_class_quiet("android/graphics/Rect")?;
    let bounds = env.new_object(bounds, env.method_id(bounds, "<init>", "()V")?, &[])?;
    let get_bounds = env.method_id(
        paint_class,
        "getTextBounds",
        "(Ljava/lang/String;IILandroid/graphics/Rect;)V",
    )?;
    env.call_void(
        paint,
        get_bounds,
        &[
            JValue { l: text },
            JValue { i: 0 },
            JValue { i: 9 },
            JValue { l: bounds },
        ],
    );
    println!("apphost: warm-up text: getTextBounds ok");
    Some(())
}

/// A `TextView` built and measured: class loading and text measurement for
/// the row views a list creates.
fn warm_views(env: &JniEnv) -> Option<()> {
    let activity_thread = env.find_class_quiet("android/app/ActivityThread")?;
    let current = env.static_method_id_quiet(
        activity_thread,
        "currentActivityThread",
        "()Landroid/app/ActivityThread;",
    )?;
    let thread = env.call_static_object(activity_thread, current, &[])?;
    let application = env.call_object(
        thread,
        env.method_id(activity_thread, "getApplication", "()Landroid/app/Application;")?,
        &[],
    )?;
    println!("apphost: warm-up views: application context ok");
    let text_view = env.find_class_quiet("android/widget/TextView")?;
    let ctor = env.method_id(text_view, "<init>", "(Landroid/content/Context;)V")?;
    let view = env.new_object(text_view, ctor, &[JValue { l: application }])?;
    println!("apphost: warm-up views: TextView created");
    let text = env.new_string("Раздел чатов");
    env.call_void(
        view,
        env.method_id(text_view, "setText", "(Ljava/lang/CharSequence;)V")?,
        &[JValue { l: text }],
    );
    println!("apphost: warm-up views: setText ok");
    env.call_void(
        view,
        env.method_id(text_view, "measure", "(II)V")?,
        &[JValue { i: 0 }, JValue { i: 0 }],
    );
    let width = env.call_int(view, env.method_id(text_view, "getMeasuredWidth", "()I")?, &[]);
    println!("apphost: warm-up views: measured width {width:?}");
    Some(())
}

fn warm_uri_colour(env: &JniEnv) -> Option<()> {
    let uri = env.find_class_quiet("android/net/Uri")?;
    let encoded = env.new_string("a%20b%c3%a9%2f");
    if let Some(decode) = env.static_method_id_quiet(uri, "decode", "(Ljava/lang/String;)Ljava/lang/String;") {
        env.call_static_object(uri, decode, &[JValue { l: encoded }]);
    }
    let url = env.new_string("https://example.com/path?q=1&r=2#frag");
    if let Some(parse) = env.static_method_id_quiet(uri, "parse", "(Ljava/lang/String;)Landroid/net/Uri;") {
        if let Some(parsed) = env.call_static_object(uri, parse, &[JValue { l: url }]) {
            let _ = env.call_object(parsed, env.method_id(uri, "toString", "()Ljava/lang/String;")?, &[]);
            let _ = env.call_object(parsed, env.method_id(uri, "getQueryParameter", "(Ljava/lang/String;)Ljava/lang/String;")?, &[JValue { l: env.new_string("q") }]);
        }
    }
    let color = env.find_class_quiet("android/graphics/Color")?;
    if let Some(parse) = env.static_method_id_quiet(color, "parseColor", "(Ljava/lang/String;)I") {
        env.call_static_int(color, parse, &[JValue { l: env.new_string("#80ff6030") }]);
    }
    Some(())
}



/// `PENGUDROID_LATE_FRAME_MS=N` (default 60): while frames are flowing, a
/// thread polls the time of the last `eglSwapBuffers` (gleshim's
/// `__pengudroid_last_swap_ms`) and, whenever no frame came for N ms, prints
/// the main thread's Java stack *during* the stall — what it is busy with
/// when a frame is late, rather than after it. A list that draws nothing
/// at all is not a late frame: the watchdog only acts when the frame before
/// the last came within 100 ms of it.
fn spawn_late_frame_watchdog(env: &JniEnv) {
    let Ok(threshold) = std::env::var("PENGUDROID_LATE_FRAME_MS") else {
        return;
    };
    let Ok(threshold) = threshold.trim().parse::<u128>() else {
        eprintln!("apphost: late-frame watchdog: PENGUDROID_LATE_FRAME_MS={threshold:?} is not a number");
        return;
    };
    let last_swap: unsafe extern "C" fn() -> u64 = match shim_symbol("__pengudroid_last_swap_ms") {
        Some(symbol) => unsafe { std::mem::transmute(symbol) },
        None => return,
    };
    let Some(vm) = env.get_java_vm() else {
        eprintln!("apphost: late-frame watchdog: no JavaVM");
        return;
    };
    let vm_addr = vm as usize;
    eprintln!("apphost: late-frame watchdog: stacks when no frame comes for {threshold} ms");
    std::thread::spawn(move || {
        let vm = vm_addr as *mut c_void;
        let Some(env) = attach_current_thread(vm) else {
            eprintln!("apphost: late-frame watchdog: attach failed");
            return;
        };
        let mut previous_last = 0u128;
        let mut mut_last = 0u128;
        let mut reported_last = 0u128;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(3));
            // SAFETY: plain function pointer into gleshim.
            let last = unsafe { last_swap() } as u128;
            if last != mut_last {
                previous_last = mut_last;
                mut_last = last;
            }
            let now = monotonic_ms();
            if last == 0 || now - last < threshold || last == reported_last {
                continue;
            }
            // Only inside an animation: the frame before came quickly too.
            if last - previous_last >= 100 {
                continue;
            }
            reported_last = last;
            println!(
                "[late-frame] no frame for {} ms after the swap at {last} ms (previous gap {} ms); main thread:",
                now - last,
                last - previous_last
            );
            dump_main_java_stack(&env);
            // `PENGUDROID_LATE_FRAME_SAMPLES=N`: keep sampling the main thread
            // every few milliseconds until the next frame (at most N stacks),
            // one line per sample, for a profile of what the stall is made of.
            let samples = std::env::var("PENGUDROID_LATE_FRAME_SAMPLES")
                .ok()
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            // `PENGUDROID_LATE_FRAME_RENDER=1`: every sample also interrupts
            // RenderThread and the presenter with a signal and records their
            // native program counters and frame-pointer chains (the shim's
            // `__pengudroid_sample_thread`), since the main thread usually
            // just waits for one of them inside `syncAndDrawFrame`.
            let mut native = NativeSampler::new();
            let stall_last = last;
            for _ in 0..samples {
                std::thread::sleep(std::time::Duration::from_millis(2));
                // SAFETY: plain function pointer into gleshim.
                if unsafe { last_swap() } as u128 != stall_last {
                    break;
                }
                let stack = main_java_stack(&env);
                println!(
                    "[late-frame-sample] +{} ms: {}",
                    monotonic_ms() - stall_last,
                    stack.join(" | ")
                );
                native.sample_all(monotonic_ms() - stall_last);
            }
        }
    });
}

/// Matches `ThreadSample` of the shim.
#[repr(C)]
struct ThreadSample {
    tid: libc::pid_t,
    pc: u64,
    sp: u64,
    frames: [u64; 24],
}

/// The threads whose native stacks the late-frame watchdog samples: the main
/// thread (named after the process), RenderThread and the presenter.
fn native_sample_threads() -> Vec<String> {
    let main = std::fs::read_to_string("/proc/self/comm")
        .map(|comm| comm.trim().to_string())
        .unwrap_or_default();
    let mut names: Vec<String> = ["RenderThread", "pengudroid-present"]
        .iter()
        .map(|name| name.to_string())
        .collect();
    if !main.is_empty() {
        names.insert(0, main);
    }
    names
}

/// Native samples of RenderThread and the presenter during a stall.
struct NativeSampler {
    sample: Option<unsafe extern "C" fn(libc::pid_t, *mut ThreadSample, u32) -> libc::c_int>,
    /// `(start, end, file offset, name, path)`.
    maps: Vec<(u64, u64, u64, String, String)>,
    listed: bool,
}

impl NativeSampler {
    fn new() -> Self {
        if std::env::var_os("PENGUDROID_LATE_FRAME_RENDER").is_none() {
            return Self::disabled();
        }
        Self::from_shim()
    }

    fn from_shim() -> Self {
        let Some(symbol) = shim_symbol("__pengudroid_sample_thread") else {
            return Self::disabled();
        };
        Self {
            sample: Some(unsafe { std::mem::transmute(symbol) }),
            maps: load_maps(),
            listed: false,
        }
    }

    fn disabled() -> Self {
        Self {
            sample: None,
            maps: Vec::new(),
            listed: true,
        }
    }

    /// Once: the executable files behind the sample addresses, for the host
    /// to find the same binaries and resolve names.
    fn list_mappings(&mut self) {
        if self.listed {
            return;
        }
        self.listed = true;
        let mut paths: Vec<&str> = Vec::new();
        for (_, _, _, _, path) in &self.maps {
            if !paths.contains(&path.as_str()) {
                paths.push(path);
            }
        }
        println!("[late-frame-maps] {}", paths.join(" "));
    }

    fn enabled(&self) -> bool {
        !self.maps.is_empty()
    }

    /// `name+0xoffset` for an address, from the process's memory map.
    fn symbol(&self, address: u64) -> String {
        let index = self
            .maps
            .partition_point(|(start, ..)| *start <= address)
            .saturating_sub(1);
        match self.maps.get(index) {
            Some((start, end, offset, name, _)) if address < *end => {
                format!("{name}+{:#x}", address - start + offset)
            }
            _ => format!("{address:#x}"),
        }
    }

    fn thread_tid(name: &str) -> Option<libc::pid_t> {
        let tasks = std::fs::read_dir("/proc/self/task").ok()?;
        for task in tasks.flatten() {
            let Ok(comm) = std::fs::read_to_string(task.path().join("comm")) else {
                continue;
            };
            if comm.trim_end() == name {
                return task.file_name().to_str()?.parse().ok();
            }
        }
        None
    }

    fn thread_state(tid: libc::pid_t) -> (char, String) {
        let stat = std::fs::read_to_string(format!("/proc/self/task/{tid}/stat"))
            .unwrap_or_default();
        let state = stat.rsplit_once(')').and_then(|rest| {
            rest.1
                .split_whitespace()
                .next()
                .and_then(|state| state.chars().next())
        });
        let wchan = std::fs::read_to_string(format!("/proc/self/task/{tid}/wchan"))
            .unwrap_or_default()
            .trim()
            .to_string();
        (state.unwrap_or('?'), wchan)
    }

    fn sample_all(&mut self, since: u128) {
        let Some(sample_thread) = self.sample else {
            return;
        };
        self.list_mappings();
        for name in native_sample_threads() {
            let Some(tid) = Self::thread_tid(&name) else {
                continue;
            };
            let (state, wchan) = Self::thread_state(tid);
            // Only a running thread or one in a futex wait is interrupted: a
            // signal that hits a thread inside epoll_wait/poll/select makes
            // the syscall fail on this kernel, and HWUI treats a failed
            // RenderThread Looper poll as fatal.
            let interruptible = state == 'R' || wchan.starts_with("futex");
            if !interruptible {
                println!(
                    "[late-frame-native] +{since} ms {name} {state} {wchan}: not sampled (syscall wait)"
                );
                continue;
            }
            let mut sample = ThreadSample {
                tid: 0,
                pc: 0,
                sp: 0,
                frames: [0; 24],
            };
            // SAFETY: plain function pointer into the shim; `sample` is valid
            // for one `ThreadSample`.
            let rc = unsafe { sample_thread(tid, &mut sample, 2_000) };
            if rc != 0 {
                println!("[late-frame-native] +{since} ms {name}: no sample ({rc})");
                continue;
            }
            let epoll = if name == "RenderThread" && wchan.contains("epoll") {
                Self::epoll_sets(tid)
            } else {
                String::new()
            };
            let mut chain = vec![self.symbol(sample.pc)];
            chain.extend(
                sample
                    .frames
                    .iter()
                    .take_while(|pc| **pc != 0)
                    .map(|pc| self.symbol(*pc)),
            );
            println!(
                "[late-frame-native] +{since} ms {name} {state} {wchan}: {}",
                chain.join(" | ")
            );
            if !epoll.is_empty() {
                println!("[late-frame-epoll] +{since} ms {name}: {epoll}");
            }
        }
    }

    /// What the thread's epoll descriptors wait for: `epfd: tfd=target ...`,
    /// the target being the fd's link (or `closed` when the fd is gone).
    fn epoll_sets(tid: libc::pid_t) -> String {
        let mut out = String::new();
        let Ok(fds) = std::fs::read_dir(format!("/proc/self/task/{tid}/fd")) else {
            return out;
        };
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            if !target.to_string_lossy().contains("eventpoll") {
                continue;
            }
            let name = fd.file_name();
            let Some(epfd) = name.to_str() else {
                continue;
            };
            out.push_str(&format!(" {epfd}:"));
            let Ok(info) = std::fs::read_to_string(format!(
                "/proc/self/task/{tid}/fdinfo/{epfd}"
            )) else {
                continue;
            };
            let mut tokens = info.split_whitespace().peekable();
            while let Some(token) = tokens.next() {
                if token != "tfd:" {
                    continue;
                }
                let Some(tfd) = tokens.next() else {
                    break;
                };
                let link = std::fs::read_link(format!("/proc/self/fd/{tfd}"))
                    .map(|t| t.to_string_lossy().to_string())
                    .unwrap_or_else(|e| format!("closed/{e}"));
                out.push_str(&format!(" {tfd}={link}"));
            }
        }
        out.trim().to_string()
    }
}

/// Bounded, opt-in native stack sampling of selected Linux thread names.
/// An optional trigger lets us sample an observed stall without touching the UI.
fn spawn_native_stack_probe() {
    let Ok(names) = std::env::var("PENGUDROID_NATIVE_STACK_THREADS") else {
        return;
    };
    let trigger = std::env::var_os("PENGUDROID_NATIVE_STACK_TRIGGER")
        .map(std::path::PathBuf::from);
    let names: Vec<_> = names
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty() && name.len() <= 15)
        .take(8)
        .map(str::to_owned)
        .collect();
    if names.is_empty() || trigger.as_ref().is_some_and(|path| !path.is_absolute()) {
        eprintln!("[native-stack] invalid thread names or non-absolute trigger path");
        return;
    }
    let monitor = std::thread::Builder::new().name("pd-stack-probe".into()).spawn(move || {
        let (rounds, interval) = if let Some(trigger) = trigger {
            eprintln!("[native-stack] armed; waiting for trigger");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(900);
            while std::fs::File::open(&trigger).is_err() {
                if std::time::Instant::now() >= deadline {
                    eprintln!("[native-stack] trigger timeout");
                    return;
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            (3, std::time::Duration::from_millis(250))
        } else {
            eprintln!("[native-stack] armed; sampling every 10 seconds");
            std::thread::sleep(std::time::Duration::from_secs(20));
            (24, std::time::Duration::from_secs(10))
        };
        let mut sampler = NativeSampler::from_shim();
        let Some(sample_thread) = sampler.sample else {
            eprintln!("[native-stack] sampler unavailable");
            return;
        };
        for round in 1..=rounds {
            let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
                eprintln!("[native-stack] cannot enumerate threads");
                return;
            };
            sampler.maps = load_maps();
            let mut matched = 0;
            for task in tasks.flatten() {
                let Ok(tid) = task.file_name().to_string_lossy().parse::<libc::pid_t>() else {
                    continue;
                };
                let Ok(name) = std::fs::read_to_string(task.path().join("comm")) else {
                    continue;
                };
                let name = name.trim_end();
                if !names.iter().any(|wanted| wanted == name) {
                    continue;
                }
                matched += 1;
                let (state, wchan) = NativeSampler::thread_state(tid);
                // Signals interrupt some syscalls even with SA_RESTART. Only
                // sample runnable threads and threads waiting on a futex.
                if state != 'R' && !wchan.starts_with("futex") {
                    eprintln!("[native-stack] round={round} {name} tid={tid} {state} {wchan}: skipped syscall wait");
                    continue;
                }
                let mut sample = ThreadSample { tid: 0, pc: 0, sp: 0, frames: [0; 24] };
                let rc = unsafe { sample_thread(tid, &mut sample, 20_000) };
                if rc != 0 || sample.tid != tid {
                    eprintln!("[native-stack] round={round} {name} tid={tid} {state} {wchan}: no sample ({rc})");
                    continue;
                }
                let chain: Vec<_> = std::iter::once(sample.pc)
                    .chain(sample.frames.into_iter().take_while(|pc| *pc != 0))
                    .map(|pc| sampler.symbol(pc))
                    .collect();
                eprintln!("[native-stack] round={round} {name} tid={tid} {state} {wchan}: {}", chain.join(" | "));
            }
            if matched == 0 {
                eprintln!("[native-stack] round={round}: no matching threads");
            }
            if round < rounds {
                std::thread::sleep(interval);
            }
        }
        eprintln!("[native-stack] complete");
    });
    if let Err(error) = monitor {
        eprintln!("[native-stack] cannot start probe: {error}");
    }
}

/// The executable mappings of this process:
/// `(start, end, file offset, name, path)`.
fn load_maps() -> Vec<(u64, u64, u64, String, String)> {
    let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for line in maps.lines() {
        let mut fields = line.split_whitespace();
        let Some(range) = fields.next() else {
            continue;
        };
        let Some((start, end)) = range.split_once('-') else {
            continue;
        };
        let (Ok(start), Ok(end)) = (u64::from_str_radix(start, 16), u64::from_str_radix(end, 16)) else {
            continue;
        };
        let Some(perms) = fields.next() else {
            continue;
        };
        if !perms.contains('x') {
            continue;
        }
        let offset = fields
            .next()
            .and_then(|offset| u64::from_str_radix(offset, 16).ok())
            .unwrap_or(0);
        let path = fields
            .nth(2)
            .map(str::to_string)
            .unwrap_or_else(|| "[jit]".to_string());
        let name = path
            .rsplit_once('/')
            .map_or(path.as_str(), |(_, name)| name)
            .to_string();
        rows.push((start, end, offset, name, path));
    }
    rows
}

fn spawn_draw_monitor(env: &JniEnv) {
    if std::env::var_os("PENGUDROID_TRACE_DRAW").is_none() {
        return;
    }
    let Some(vm) = env.get_java_vm() else {
        eprintln!("apphost: draw monitor: no JavaVM");
        return;
    };
    let vm_addr = vm as usize;
    std::thread::spawn(move || {
        let vm = vm_addr as *mut c_void;
        let Some(env) = attach_current_thread(vm) else {
            eprintln!("apphost: draw monitor: attach failed");
            return;
        };
        if std::env::var_os("PENGUDROID_TRACE_RENDER_NATIVE").is_some() {
            if let Some(dump) = shim_symbol("__pengudroid_dump_native_thread") {
                let install: unsafe extern "C" fn(i32) -> i32 =
                    unsafe { std::mem::transmute(dump) };
                // ART installs its unexpected-signal handlers during VM startup.
                // Reinstall our non-fatal probe afterwards, on the monitor
                // thread, so SIGSTKFLT does not become an ART fatal signal.
                unsafe {
                    install(0);
                }
            }
        }
        let Some(wmg_class) = env.find_class("android/view/WindowManagerGlobal") else {
            return;
        };
        let Some(root_class) = env.find_class("android/view/ViewRootImpl") else {
            return;
        };
        let Some(attach_class) = env.find_class("android/view/View$AttachInfo") else {
            return;
        };
        let Some(rect_class) = env.find_class("android/graphics/Rect") else {
            return;
        };
        let Some(surface_class) = env.find_class("android/view/Surface") else {
            return;
        };
        let (Some(get_instance), Some(roots_field)) = (
            env.static_method_id(
                wmg_class,
                "getInstance",
                "()Landroid/view/WindowManagerGlobal;",
            ),
            env.field_id(wmg_class, "mRoots", "Ljava/util/ArrayList;"),
        ) else {
            return;
        };
        let Some(list_class) = env.find_class("java/util/ArrayList") else {
            return;
        };
        let (Some(size_m), Some(get_m)) = (
            env.method_id(list_class, "size", "()I"),
            env.method_id(list_class, "get", "(I)Ljava/lang/Object;"),
        ) else {
            return;
        };
        let attach_field =
            env.field_id(root_class, "mAttachInfo", "Landroid/view/View$AttachInfo;");
        let drawing_time = env.field_id(attach_class, "mDrawingTime", "J");
        let dirty_field = env.field_id(root_class, "mDirty", "Landroid/graphics/Rect;");
        let is_drawing = env.field_id(root_class, "mIsDrawing", "Z");
        let first_field = env.field_id(root_class, "mFirst", "Z");
        let width_field = env.field_id(root_class, "mWidth", "I");
        let height_field = env.field_id(root_class, "mHeight", "I");
        let surface_field = env.field_id(root_class, "mSurface", "Landroid/view/Surface;");
        let renderer_field = env.field_id(
            attach_class,
            "mThreadedRenderer",
            "Landroid/view/ThreadedRenderer;",
        );
        let is_valid = env.method_id(surface_class, "isValid", "()Z");
        let left = env.field_id(rect_class, "left", "I");
        let top = env.field_id(rect_class, "top", "I");
        let right = env.field_id(rect_class, "right", "I");
        let bottom = env.field_id(rect_class, "bottom", "I");
        let mut last = String::new();
        for tick in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            if tick == 4 {
                dump_main_java_stack(&env);
            }
            let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
                continue;
            };
            let roots = env.object_field(wmg, roots_field);
            if roots.is_null() {
                continue;
            }
            let count = env.call_int(roots, size_m, &[]).unwrap_or(0);
            if count == 0 {
                continue;
            }
            let Some(root) = env.call_object(roots, get_m, &[JValue { i: 0 }]) else {
                continue;
            };
            if root.is_null() {
                continue;
            }
            let attach = attach_field
                .map(|f| env.object_field(root, f))
                .unwrap_or(std::ptr::null_mut());
            let time = match (drawing_time, attach.is_null()) {
                (Some(f), false) => env.long_field(attach, f),
                _ => -1,
            };
            let dirty = dirty_field
                .map(|f| env.object_field(root, f))
                .unwrap_or(std::ptr::null_mut());
            let dirty_str = if dirty.is_null() {
                "null".to_string()
            } else {
                format!(
                    "[{},{},{},{}]",
                    left.map(|f| env.int_field(dirty, f)).unwrap_or(0),
                    top.map(|f| env.int_field(dirty, f)).unwrap_or(0),
                    right.map(|f| env.int_field(dirty, f)).unwrap_or(0),
                    bottom.map(|f| env.int_field(dirty, f)).unwrap_or(0),
                )
            };
            let surface = surface_field
                .map(|f| env.object_field(root, f))
                .unwrap_or(std::ptr::null_mut());
            let valid = match (is_valid, surface.is_null()) {
                (Some(m), false) => env.call_boolean(surface, m, &[]).unwrap_or(false),
                _ => false,
            };
            let renderer = renderer_field
                .map(|f| env.object_field(attach, f))
                .unwrap_or(std::ptr::null_mut());
            let line = format!(
                "tick={tick} drawingTime={time} dirty={dirty_str} isDrawing={:?} first={:?} w={:?} h={:?} surfaceValid={valid} renderer={}",
                is_drawing.map(|f| env.boolean_field(root, f)),
                first_field.map(|f| env.boolean_field(root, f)),
                width_field.map(|f| env.int_field(root, f)),
                height_field.map(|f| env.int_field(root, f)),
                class_name_of(&env, renderer).unwrap_or_else(|| "null".into()),
            );
            if line != last {
                println!("apphost: draw monitor {line}");
                last = line;
            }
        }
    });
}

/// Give the calling thread a `Looper` if it has none.
/// PenguDroid starts ART directly rather than forking a fully initialized
/// Zygote. Preserve ZygoteInit.warmUpJcaProviders' provider registration so
/// KeyStore.getInstance("AndroidKeyStore") uses Android's real implementation.
fn install_android_keystore_provider(env: &JniEnv) -> Option<()> {
    let provider = env.find_class("android/security/keystore2/AndroidKeyStoreProvider")?;
    let install = env.static_method_id(provider, "install", "()V")?;
    env.call_static_void(provider, install, &[]).then_some(())
}

/// Exercise the real Android JCA provider end to end without logging plaintext,
/// key bytes, IVs, ciphertext or tags. The fixed smoke payload is not app data.
fn run_android_keystore_smoke(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(96)?;
    let alias = "pengudroid_keystore2_smoke";
    let alias_object = env.new_string(alias);
    let aes = env.new_string("AES");
    let provider = env.new_string("AndroidKeyStore");
    let gcm = env.new_string("GCM");
    let no_padding = env.new_string("NoPadding");
    let null = std::ptr::null_mut();

    let key_store_class = env.find_class("java/security/KeyStore")?;
    let get_key_store = env.static_method_id(
        key_store_class,
        "getInstance",
        "(Ljava/lang/String;)Ljava/security/KeyStore;",
    )?;
    let key_store =
        env.call_static_object(key_store_class, get_key_store, &[JValue { l: provider }])?;
    let load = env.method_id(
        key_store_class,
        "load",
        "(Ljava/security/KeyStore$LoadStoreParameter;)V",
    )?;
    if !env.call_void(key_store, load, &[JValue { l: null }]) {
        return None;
    }
    let delete = env.method_id(key_store_class, "deleteEntry", "(Ljava/lang/String;)V")?;
    let contains = env.method_id(key_store_class, "containsAlias", "(Ljava/lang/String;)Z")?;
    if env.call_boolean(key_store, contains, &[JValue { l: alias_object }]) == Some(true) {
        if !env.call_void(key_store, delete, &[JValue { l: alias_object }]) {
            return None;
        }
    }

    let builder_class = env.find_class("android/security/keystore/KeyGenParameterSpec$Builder")?;
    let builder_ctor = env.method_id(builder_class, "<init>", "(Ljava/lang/String;I)V")?;
    let builder = env.new_object(
        builder_class,
        builder_ctor,
        &[
            JValue { l: alias_object },
            JValue { i: 3 }, // ENCRYPT | DECRYPT
        ],
    )?;
    let string_class = env.find_class("java/lang/String")?;
    let modes = env.new_object_array(1, string_class, gcm)?;
    let paddings = env.new_object_array(1, string_class, no_padding)?;
    let set_modes = env.method_id(
        builder_class,
        "setBlockModes",
        "([Ljava/lang/String;)Landroid/security/keystore/KeyGenParameterSpec$Builder;",
    )?;
    env.call_object(builder, set_modes, &[JValue { l: modes }])?;
    let set_paddings = env.method_id(
        builder_class,
        "setEncryptionPaddings",
        "([Ljava/lang/String;)Landroid/security/keystore/KeyGenParameterSpec$Builder;",
    )?;
    env.call_object(builder, set_paddings, &[JValue { l: paddings }])?;
    let set_size = env.method_id(
        builder_class,
        "setKeySize",
        "(I)Landroid/security/keystore/KeyGenParameterSpec$Builder;",
    )?;
    env.call_object(builder, set_size, &[JValue { i: 256 }])?;
    let build = env.method_id(
        builder_class,
        "build",
        "()Landroid/security/keystore/KeyGenParameterSpec;",
    )?;
    let spec = env.call_object(builder, build, &[])?;

    let generator_class = env.find_class("javax/crypto/KeyGenerator")?;
    let get_generator = env.static_method_id(
        generator_class,
        "getInstance",
        "(Ljava/lang/String;Ljava/lang/String;)Ljavax/crypto/KeyGenerator;",
    )?;
    let generator = env.call_static_object(
        generator_class,
        get_generator,
        &[JValue { l: aes }, JValue { l: provider }],
    )?;
    let init = env.method_id(
        generator_class,
        "init",
        "(Ljava/security/spec/AlgorithmParameterSpec;)V",
    )?;
    if !env.call_void(generator, init, &[JValue { l: spec }]) {
        return None;
    }
    let generate = env.method_id(generator_class, "generateKey", "()Ljavax/crypto/SecretKey;")?;
    let key = env.call_object(generator, generate, &[])?;
    if env.call_boolean(key_store, contains, &[JValue { l: alias_object }]) != Some(true) {
        return None;
    }

    let cipher_class = env.find_class("javax/crypto/Cipher")?;
    let get_cipher = env.static_method_id(
        cipher_class,
        "getInstance",
        "(Ljava/lang/String;)Ljavax/crypto/Cipher;",
    )?;
    let transformation = env.new_string("AES/GCM/NoPadding");
    let encrypt =
        env.call_static_object(cipher_class, get_cipher, &[JValue { l: transformation }])?;
    let init_key = env.method_id(cipher_class, "init", "(ILjava/security/Key;)V")?;
    if !env.call_void(encrypt, init_key, &[JValue { i: 1 }, JValue { l: key }]) {
        return None;
    }
    let update_aad = env.method_id(cipher_class, "updateAAD", "([B)V")?;
    let aad = env.new_byte_array(8)?;
    env.set_byte_array_region(aad, 0, b"smoke123");
    if !env.call_void(encrypt, update_aad, &[JValue { l: aad }]) {
        return None;
    }
    let do_final = env.method_id(cipher_class, "doFinal", "([B)[B")?;
    let plaintext = env.new_byte_array(3)?;
    env.set_byte_array_region(plaintext, 0, b"123");
    let ciphertext = env.call_object(encrypt, do_final, &[JValue { l: plaintext }])?;
    let get_iv = env.method_id(cipher_class, "getIV", "()[B")?;
    let iv = env.call_object(encrypt, get_iv, &[])?;

    let gcm_spec_class = env.find_class("javax/crypto/spec/GCMParameterSpec")?;
    let gcm_spec_ctor = env.method_id(gcm_spec_class, "<init>", "(I[B)V")?;
    let gcm_spec = env.new_object(
        gcm_spec_class,
        gcm_spec_ctor,
        &[JValue { i: 128 }, JValue { l: iv }],
    )?;
    let decrypt =
        env.call_static_object(cipher_class, get_cipher, &[JValue { l: transformation }])?;
    let init_spec = env.method_id(
        cipher_class,
        "init",
        "(ILjava/security/Key;Ljava/security/spec/AlgorithmParameterSpec;)V",
    )?;
    if !env.call_void(
        decrypt,
        init_spec,
        &[JValue { i: 2 }, JValue { l: key }, JValue { l: gcm_spec }],
    ) {
        return None;
    }
    if !env.call_void(decrypt, update_aad, &[JValue { l: aad }]) {
        return None;
    }
    let decrypted = env.call_object(decrypt, do_final, &[JValue { l: ciphertext }])?;
    if env.byte_array_copy(decrypted)? != b"123" {
        return None;
    }
    if !env.call_void(key_store, delete, &[JValue { l: alias_object }]) {
        return None;
    }
    if env.call_boolean(key_store, contains, &[JValue { l: alias_object }]) != Some(false) {
        return None;
    }
    Some(())
}

/// Restore Android's normal final uncaught-exception handler for diagnostics.
/// Without RuntimeInit the default is null, so an early provider exception can
/// terminate the process without printing its original Throwable.
fn install_kill_application_handler(env: &JniEnv) -> Option<()> {
    let logging_class = env.find_class("com/android/internal/os/RuntimeInit$LoggingHandler")?;
    let logging_ctor = env.method_id(logging_class, "<init>", "()V")?;
    let logging = env.new_object(logging_class, logging_ctor, &[])?;
    let kill_class =
        env.find_class("com/android/internal/os/RuntimeInit$KillApplicationHandler")?;
    let kill_ctor = env.method_id(
        kill_class,
        "<init>",
        "(Lcom/android/internal/os/RuntimeInit$LoggingHandler;)V",
    )?;
    let handler = env.new_object(kill_class, kill_ctor, &[JValue { l: logging }])?;
    let thread = env.find_class("java/lang/Thread")?;
    let set_default = env.static_method_id(
        thread,
        "setDefaultUncaughtExceptionHandler",
        "(Ljava/lang/Thread$UncaughtExceptionHandler;)V",
    )?;
    env.call_static_void(thread, set_default, &[JValue { l: handler }])
        .then_some(())
}

fn ensure_looper(env: &JniEnv) {
    let Some(looper_class) = env.find_class("android/os/Looper") else {
        return;
    };
    let Some(my_looper) = env.static_method_id(looper_class, "myLooper", "()Landroid/os/Looper;")
    else {
        return;
    };
    if let Some(existing) = env.call_static_object(looper_class, my_looper, &[]) {
        if !existing.is_null() {
            return;
        }
    }
    let Some(prepare) = env.static_method_id(looper_class, "prepare", "()V") else {
        return;
    };
    if env.call_static_void(looper_class, prepare, &[]) {
        println!("apphost: prepared a Looper for the bind thread");
    } else {
        eprintln!("apphost: Looper.prepare threw");
    }
}

/// One `<activity>` the host may launch.
#[derive(Clone)]
struct ActivityEntry {
    name: String,
    reuse_top: bool,
    exported: bool,
    open_uri_targets: Vec<String>,
    config_changes: u32,
    /// The component's theme, already falling back to the application theme.
    theme: Option<u32>,
    meta: Vec<(String, crate::apk::MetaValue)>,
}

/// The main-thread activity host's retained state.
///
/// JNI references are stored as addresses because every method here runs on
/// the thread that created them; the `ActivityClientRecord`s are global refs so
/// they survive the per-request local frame.
struct HostedActivityState {
    thread: usize,
    thread_class: usize,
    loaded_apk: usize,
    app_info: usize,
    package: String,
    activities: Vec<ActivityEntry>,
    /// Owned records, oldest first; the last one is resumed.
    stack: Vec<HostedActivityRecord>,
    result_callers: std::collections::HashMap<u64, ActivityResultCaller>,
}

#[derive(Clone, Copy)]
struct HostedActivityRecord {
    record: usize,
    token: u64,
    finished_in_create: bool,
}

/// An activity may forward a VIEW intent and call finish() in onCreate.
/// Its queued start precedes its finish, but it never became the resumed top.
fn launch_predecessor(stack: &[HostedActivityRecord]) -> (Option<HostedActivityRecord>, bool) {
    let top = stack.iter().rev().find(|r| !r.finished_in_create).copied();
    let paused = top.is_some() && stack.last().is_some_and(|r| r.finished_in_create);
    (top, paused)
}

#[test]
fn forwarding_launcher_has_no_single_top_target() {
    let relay = HostedActivityRecord { record: 1, token: 1, finished_in_create: true };
    let (previous, paused) = launch_predecessor(&[relay]);
    assert!(previous.is_none());
    assert!(!paused);
}

#[test]
fn forwarding_activity_keeps_the_caller_as_paused_single_top_target() {
    let main = HostedActivityRecord { record: 1, token: 1, finished_in_create: false };
    let relay = HostedActivityRecord { record: 2, token: 2, finished_in_create: true };
    let other = HostedActivityRecord { record: 3, token: 3, finished_in_create: false };
    let (caller, paused) = launch_predecessor(&[main, relay]);
    assert_eq!(caller.unwrap().token, main.token);
    assert!(paused);
    let (caller, paused) = launch_predecessor(&[main, other]);
    assert_eq!(caller.unwrap().token, other.token);
    assert!(!paused);
}

static HOSTED_ACTIVITY: std::sync::Mutex<Option<HostedActivityState>> = std::sync::Mutex::new(None);
static INITIAL_ACTIVITY_STAGE_REPORTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Deliver a foreground NFC intent to the existing top activity on the
/// framework main thread. Never launch a new activity or a foreign component.
pub(super) fn deliver_nfc_intent(env: &JniEnv, intent: JObject, target: &str) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let (thread, thread_class, record) = {
        let host = HOSTED_ACTIVITY.lock().ok()?;
        let state = host.as_ref()?;
        (
            state.thread as JObject,
            state.thread_class as JClass,
            state.stack.last()?.record as JObject,
        )
    };
    deliver_top_intent(env, thread, thread_class, record, intent, target, "android", false)?.then_some(())
}

/// Reuse the active instance through ActivityThread. A different component
/// returns Some(false); failure during delivery must not launch a duplicate.
fn deliver_top_intent(
    env: &JniEnv,
    thread: JObject,
    thread_class: JClass,
    record: JObject,
    intent: JObject,
    target: &str,
    caller: &str,
    already_paused: bool,
) -> Option<bool> {
    let record_class = env.find_class("android/app/ActivityThread$ActivityClientRecord")?;
    let activity_field = env.field_id(record_class, "activity", "Landroid/app/Activity;")?;
    let activity = env.object_field(record, activity_field);
    if activity.is_null() || intent.is_null() {
        return None;
    }
    let activity_class = env.find_class("android/app/Activity")?;
    let component = env.method_id(
        activity_class,
        "getComponentName",
        "()Landroid/content/ComponentName;",
    )?;
    let component = env.call_object(activity, component, &[])?;
    let component_class = env.find_class("android/content/ComponentName")?;
    let class_name = env.method_id(component_class, "getClassName", "()Ljava/lang/String;")?;
    let class_name = env.call_object(component, class_name, &[])?;
    if env.get_string(class_name)? != target {
        return Some(false);
    }
    // Only the matching instance must be ready for onNewIntent. A different
    // component must still be launched even if the old one never resumed.
    let resumed = env.method_id(activity_class, "isResumed", "()Z")?;
    if env.call_boolean(activity, resumed, &[])? == already_paused {
        return None;
    }

    let referrer = env.find_class("com/android/internal/content/ReferrerIntent")?;
    let new_referrer = env.method_id(
        referrer,
        "<init>",
        "(Landroid/content/Intent;Ljava/lang/String;)V",
    )?;
    let wrapped = env.new_object(
        referrer,
        new_referrer,
        &[JValue { l: intent }, JValue { l: env.new_string(caller) }],
    )?;
    let collections = env.find_class("java/util/Collections")?;
    let list = env.static_method_id(
        collections,
        "singletonList",
        "(Ljava/lang/Object;)Ljava/util/List;",
    )?;
    let intents = env.call_static_object(collections, list, &[JValue { l: wrapped }])?;
    let deliver = env.method_id(
        thread_class,
        "handleNewIntent",
        "(Landroid/app/ActivityThread$ActivityClientRecord;Ljava/util/List;)V",
    )?;
    // Android delivers a singleTop launch between onPause and onResume. Apps
    // can save the intent in onNewIntent and process it only on resume.
    if !already_paused && !pause_activity(env, thread, thread_class, record, false) {
        return None;
    }
    let delivered = env.call_void(thread, deliver, &[JValue { l: record }, JValue { l: intents }]);
    // The forwarding activity's pending finish will resume the caller once.
    let resumed = already_paused || resume_activity(env, thread_class, thread, record);
    (delivered && resumed).then_some(true)
}

fn loaded_apk_application_info(env: &JniEnv, loaded_apk: JObject) -> JObject {
    let Some(apk_class) = env.find_class("android/app/LoadedApk") else {
        return std::ptr::null_mut();
    };
    let Some(field) = env.field_id(
        apk_class,
        "mApplicationInfo",
        "Landroid/content/pm/ApplicationInfo;",
    ) else {
        return std::ptr::null_mut();
    };
    env.object_field(loaded_apk, field)
}

/// Start an Activity through `ActivityThread.handleLaunchActivity`.
///
/// This is what `system_server` triggers with `scheduleLaunchActivity`; calling
/// it directly skips the parcel and the binder round trip.
fn preload_activity_class(env: &JniEnv, loaded_apk: JObject, activity_name: &str) -> bool {
    let Some(apk_class) = env.find_class("android/app/LoadedApk") else {
        return false;
    };
    let Some(get_loader) = env.method_id(apk_class, "getClassLoader", "()Ljava/lang/ClassLoader;")
    else {
        return false;
    };
    let loader = env
        .call_object(loaded_apk, get_loader, &[])
        .unwrap_or(std::ptr::null_mut());
    if loader.is_null() {
        eprintln!("apphost: LoadedApk.getClassLoader() is null before Activity launch");
        return false;
    }
    let Some(loader_class) = env.find_class("java/lang/ClassLoader") else {
        return false;
    };
    let Some(load) = env.method_id(
        loader_class,
        "loadClass",
        "(Ljava/lang/String;)Ljava/lang/Class;",
    ) else {
        return false;
    };
    println!("apphost: preloading Activity class {activity_name}");
    let name = env.new_string(activity_name);
    match env.call_object(loader, load, &[JValue { l: name }]) {
        Some(class) if !class.is_null() => {
            println!("apphost: Activity class loaded successfully");
            if std::env::var_os("PENGUDROID_PROBE_ACTIVITY_INSTANCE").is_some() {
                let Some(class_class) = env.find_class("java/lang/Class") else {
                    return false;
                };
                let Some(new_instance) =
                    env.method_id(class_class, "newInstance", "()Ljava/lang/Object;")
                else {
                    return false;
                };
                println!("apphost: probing Class.newInstance for {activity_name}");
                match env.call_object(class, new_instance, &[]) {
                    Some(instance) if !instance.is_null() => {
                        println!("apphost: Activity constructor probe returned");
                    }
                    _ => {
                        env.describe_exception();
                        eprintln!("apphost: Activity constructor probe failed");
                        return false;
                    }
                }
            }
            true
        }
        _ => {
            env.describe_exception();
            eprintln!("apphost: could not load Activity class {activity_name}");
            false
        }
    }
}

fn configure_launcher_intent(env: &JniEnv, class: JClass, intent: JObject) -> Option<()> {
    for (method, value) in [
        ("setAction", "android.intent.action.MAIN"),
        ("addCategory", "android.intent.category.LAUNCHER"),
    ] {
        let id = env.method_id(class, method, "(Ljava/lang/String;)Landroid/content/Intent;")?;
        env.call_object(intent, id, &[JValue { l: env.new_string(value) }])?;
    }
    const NEW_TASK: i32 = 0x1000_0000;
    const RESET_TASK_IF_NEEDED: i32 = 0x0020_0000;
    let add_flags = env.method_id(class, "addFlags", "(I)Landroid/content/Intent;")?;
    env.call_object(intent, add_flags, &[JValue { i: NEW_TASK | RESET_TASK_IF_NEEDED }])?;
    println!("apphost: MAIN/LAUNCHER intent with NEW_TASK | RESET_TASK_IF_NEEDED");
    Some(())
}

fn launch_activity(
    env: &JniEnv,
    thread: JObject,
    data: JObject,
    spec: &AppSpec<'_>,
    activity_name: &str,
) -> bool {
    let initial_launch =
        !INITIAL_ACTIVITY_STAGE_REPORTED.swap(true, std::sync::atomic::Ordering::AcqRel);
    if initial_launch {
        // Only the initial Activity belongs to runtime bring-up. Later in-app
        // navigation must never replace an already rendered surface with the
        // loading placeholder.
        crate::launcher::report_launch_stage("23/25 LOADING ACTIVITY CLASS...");
        println!("pengudroid launch activity: {activity_name}");
    }
    let Some(thread_class) = env.find_class("android/app/ActivityThread") else {
        return false;
    };
    // `Activity`'s constructor creates a `Handler`, which requires a `Looper` on
    // the calling thread. `ActivityThread.main` prepared the main looper on the
    // helper thread; this thread needs its own before an Activity can be built.
    ensure_looper(env);
    let Some(bind_class) = env.find_class("android/app/ActivityThread$AppBindData") else {
        return false;
    };
    let Some(info_field) = env.field_id(bind_class, "info", "Landroid/app/LoadedApk;") else {
        return false;
    };
    let loaded_apk = env.object_field(data, info_field);
    if loaded_apk.is_null() {
        eprintln!("apphost: cannot launch an Activity before the app is bound");
        return false;
    }
    // Instrumentation.newActivity delegates to AppComponentFactory. A factory
    // can supply an Activity for a manifest name that is not itself a class.
    // Do not reject it first with ClassLoader.loadClass or instantiate it twice.
    if (spec.app_component_factory.is_none()
        || std::env::var_os("PENGUDROID_PROBE_ACTIVITY_INSTANCE").is_some())
        && !preload_activity_class(env, loaded_apk, activity_name)
    {
        return false;
    }
    let app_info = loaded_apk_application_info(env, loaded_apk);
    if app_info.is_null() {
        eprintln!("apphost: LoadedApk.mApplicationInfo is null");
        return false;
    }

    // Intent naming the component.
    let Some(intent_class) = env.find_class("android/content/Intent") else {
        return false;
    };
    let Some((_, intent)) = new_instance(env, "android/content/Intent") else {
        eprintln!("apphost: cannot allocate Intent");
        return false;
    };
    let Some(set_class_name) = env.method_id(
        intent_class,
        "setClassName",
        "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
    ) else {
        eprintln!("apphost: Intent.setClassName missing");
        return false;
    };
    let pkg = env.new_string(spec.package);
    let cls = env.new_string(activity_name);
    if env
        .call_object(
            intent,
            set_class_name,
            &[JValue { l: pkg }, JValue { l: cls }],
        )
        .is_none()
    {
        eprintln!("apphost: Intent.setClassName threw");
        return false;
    }
    // `PENGUDROID_INTENT_DATA=<uri>`: give the launch intent a data URI and the
    // `VIEW` action, the way a share/opener intent arrives on a device. That is
    // how an activity that handles external URLs (NewPipe's `RouterActivity`)
    // can be pointed at a specific stream without any UI interaction.
    if let Ok(uri) = std::env::var("PENGUDROID_INTENT_DATA") {
        let text = env.new_string(&uri);
        let uri_class = env.find_class("android/net/Uri");
        let parse = uri_class.and_then(|c| {
            env.static_method_id(c, "parse", "(Ljava/lang/String;)Landroid/net/Uri;")
        });
        let set_data = env.method_id(
            intent_class,
            "setData",
            "(Landroid/net/Uri;)Landroid/content/Intent;",
        );
        let set_action = env.method_id(
            intent_class,
            "setAction",
            "(Ljava/lang/String;)Landroid/content/Intent;",
        );
        if let (Some(uri_class), Some(parse), Some(set_data)) = (uri_class, parse, set_data) {
            if let Some(parsed) = env.call_static_object(uri_class, parse, &[JValue { l: text }]) {
                env.call_object(intent, set_data, &[JValue { l: parsed }]);
                if let Some(set_action) = set_action {
                    let view = env.new_string("android.intent.action.VIEW");
                    env.call_object(intent, set_action, &[JValue { l: view }]);
                }
                println!("apphost: launch intent data = {uri}");
            } else {
                eprintln!("apphost: Uri.parse returned null for {uri}");
            }
        } else {
            eprintln!("apphost: cannot attach a data URI to the launch intent");
        }
    } else if spec.activities.iter().any(|a| a.name == activity_name && a.is_launcher_activity()) {
        // An alias can declare the launcher filter on a second entry for
        // this class. Never add launcher semantics to a VIEW intent.
        if configure_launcher_intent(env, intent_class, intent).is_none() {
            eprintln!("apphost: cannot configure MAIN/LAUNCHER intent");
            return false;
        }
    }

    let component = spec.activities.iter().find(|activity| activity.name == activity_name);
    let Some(record) = launch_hosted_activity(
        env,
        thread_class,
        thread,
        loaded_apk,
        app_info,
        spec.package,
        activity_name,
        spec.theme,
        component.map_or(0, |activity| activity.config_changes),
        component.map_or(&[][..], |activity| activity.meta.as_slice()),
        intent,
        initial_launch,
    ) else {
        return false;
    };

    let activities: Vec<ActivityEntry> = spec
        .activities
        .iter()
        .map(|component| ActivityEntry {
            name: component.name.clone(),
            exported: component.exported,
            open_uri_targets: if component.enabled && component.exported {
                component.browsable_view_uris.clone()
            } else {
                Vec::new()
            },
            reuse_top: component.reuse_top,
            theme: component.theme.or(spec.application_theme),
            config_changes: component.config_changes,
            meta: component.meta.clone(),
        })
        .collect();
    // Preserve the launcher root on unhandled Back. Do not filter key
    // events: the activity may still have its own menus or navigation stack.
    if initial_launch && std::env::var_os("PENGUDROID_QT_HOST").is_some()
        && std::env::var_os("PENGUDROID_INTENT_DATA").is_none()
    {
        if let Some(setter) = shim_symbol("__pengudroid_binder_keep_launcher_on_back") {
            let keep: unsafe extern "C" fn(u64) = unsafe { std::mem::transmute(setter) };
            unsafe { keep(record.token) };
        }
    }
    let declared = activities.len();
    *HOSTED_ACTIVITY.lock().unwrap_or_else(|e| e.into_inner()) = Some(HostedActivityState {
        thread: thread as usize,
        thread_class: thread_class as usize,
        loaded_apk: loaded_apk as usize,
        app_info: app_info as usize,
        package: spec.package.to_string(),
        activities,
        stack: vec![record],
        result_callers: std::collections::HashMap::new(),
    });
    println!("apphost: activity host ready ({declared} declared activities)");
    // Diagnostic: exercise the real `Activity.startActivity` -> binder broker ->
    // main-thread host path without a synthetic touch. The app must still be
    // the caller, so this goes through the same `IActivityTaskManager`
    // transaction a click would produce.
    if let Ok(target) = std::env::var("PENGUDROID_PROBE_START_ACTIVITY") {
        probe_start_activity(env, record.record as JObject, spec.package, &target);
    }
    true
}

/// Call `Activity.startActivity` for `target` on the resumed activity.
fn probe_start_activity(env: &JniEnv, record: JObject, package: &str, target: &str) {
    let _frame = env.local_frame(16);
    let Some(record_class) = env.find_class("android/app/ActivityThread$ActivityClientRecord")
    else {
        return;
    };
    let Some(activity_field) = env.field_id(record_class, "activity", "Landroid/app/Activity;")
    else {
        return;
    };
    let activity = env.object_field(record, activity_field);
    if activity.is_null() {
        eprintln!("apphost: cannot start {target}: the initial activity is null");
        return;
    }
    let Some(intent_class) = env.find_class("android/content/Intent") else {
        return;
    };
    let Some(ctor) = env.method_id(intent_class, "<init>", "()V") else {
        return;
    };
    let Some(intent) = env.new_object(intent_class, ctor, &[]) else {
        return;
    };
    if !set_activity_component(env, intent, package, target) {
        eprintln!("apphost: Intent.setClassName threw in the startActivity probe");
        return;
    }
    let Some(activity_class) = env.find_class("android/app/Activity") else {
        return;
    };
    let Some(start) = env.method_id(
        activity_class,
        "startActivity",
        "(Landroid/content/Intent;)V",
    ) else {
        return;
    };
    println!("apphost: startActivity probe calling Activity.startActivity");
    if env.call_void(activity, start, &[JValue { l: intent }]) {
        println!("apphost: startActivity probe returned");
    } else {
        eprintln!("apphost: startActivity probe threw");
    }
}

/// Create one Activity, attach it, resume it and make its window visible.
///
/// Returns a global reference to the `ActivityClientRecord`, or `None` when the
/// framework rejected the launch. The record's token is a distinct
/// `BinderProxy`, so `ActivityThread.mActivities` keeps every hosted activity rather
/// than collapsing them onto a null key.
#[allow(clippy::too_many_arguments)]
fn launch_hosted_activity(
    env: &JniEnv,
    thread_class: JClass,
    thread: JObject,
    loaded_apk: JObject,
    app_info: JObject,
    package: &str,
    activity_name: &str,
    theme: Option<u32>,
    config_changes: u32,
    meta: &[(String, crate::apk::MetaValue)],
    intent: JObject,
    initial_launch: bool,
) -> Option<HostedActivityRecord> {
    let _frame = env.local_frame(64)?;
    // ActivityInfo
    let ai_class = env.find_class("android/content/pm/ActivityInfo")?;
    let (_, activity_info) = new_instance(env, "android/content/pm/ActivityInfo")?;
    if let Some(id) = env.field_id(ai_class, "name", "Ljava/lang/String;") {
        env.set_object_field(activity_info, id, env.new_string(activity_name));
    }
    if let Some(id) = env.field_id(ai_class, "packageName", "Ljava/lang/String;") {
        env.set_object_field(activity_info, id, env.new_string(package));
    }
    if let Some(id) = env.field_id(
        ai_class,
        "applicationInfo",
        "Landroid/content/pm/ApplicationInfo;",
    ) {
        env.set_object_field(activity_info, id, app_info);
    }
    // ActivityThread.shouldReportChange consults this mask before calling
    // Activity.onConfigurationChanged, even if Resources already resized.
    let changes = env.field_id(ai_class, "configChanges", "I")?;
    env.set_int_field(activity_info, changes, config_changes as i32);
    if let Some(id) = env.field_id(ai_class, "exported", "Z") {
        env.set_boolean_field(activity_info, id, true);
    }
    // `Activity.attach` passes `(info.flags & ActivityInfo.FLAG_HARDWARE_ACCELERATED)
    // != 0` to `Window.setWindowManager`, and that is what puts
    // `FLAG_HARDWARE_ACCELERATED` on the window attributes. An opt-in probe
    // can keep a secondary Activity entirely off this HWUI path without
    // changing the launch Activity or its native SurfaceViews.
    let software_window = !initial_launch
        && std::env::var_os("PENGUDROID_SECONDARY_VIEW_SOFTWARE").as_deref()
            == Some(std::ffi::OsStr::new("window"));
    if let Some(id) = env.field_id(ai_class, "flags", "I") {
        // `ActivityInfo.FLAG_HARDWARE_ACCELERATED` is 0x200 in this build
        // (read out with `--dump-class`).
        env.set_int_field(activity_info, id, if software_window { 0 } else { 0x200 });
    }
    if software_window {
        println!("apphost: secondary software window for {activity_name}");
    }
    if let Some(theme) = theme {
        if let Some(id) = env.field_id(ai_class, "theme", "I") {
            env.set_int_field(activity_info, id, theme as i32);
        }
    }
    if let Some(bundle) = build_meta_bundle(env, meta) {
        let id = env.field_id(ai_class, "metaData", "Landroid/os/Bundle;")?;
        env.set_object_field(activity_info, id, bundle);
    }
    // AppCompat reads the theme from getActivityInfo during onCreate. Qt
    // loaders use the same reply's metaData to find their libraries. Publish
    // the manifest information before invoking either kind of activity.
    if let Some(bytes) = marshal_object(env, activity_info, "android/content/pm/ActivityInfo") {
        install_reply(&bytes, "__pengudroid_binder_set_activity_info");
    }

    // ActivityClientRecord
    let rec_class = env.find_class("android/app/ActivityThread$ActivityClientRecord")?;
    let (_, record) = new_instance(env, "android/app/ActivityThread$ActivityClientRecord")?;
    let mut set = |field: &str, sig: &str, value: JObject| {
        if let Some(id) = env.field_id(rec_class, field, sig) {
            env.set_object_field(record, id, value);
        } else {
            eprintln!("apphost: ActivityClientRecord.{field} not found");
        }
    };
    if let Ok(unity_args) = std::env::var("PENGUDROID_UNITY_ARGS") {
        let trimmed = unity_args.trim();
        if !trimmed.is_empty() && !intent.is_null() {
            if let Some(intent_cls) = env.find_class("android/content/Intent") {
                let key = env.new_string("unity");
                let has_extra = env
                    .method_id(intent_cls, "hasExtra", "(Ljava/lang/String;)Z")
                    .and_then(|m| env.call_boolean(intent, m, &[JValue { l: key }]))
                    .unwrap_or(false);
                if !has_extra {
                    if let Some(put_extra) = env.method_id(
                        intent_cls,
                        "putExtra",
                        "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
                    ) {
                        let val = env.new_string(trimmed);
                        let _ = env.call_object(
                            intent,
                            put_extra,
                            &[JValue { l: key }, JValue { l: val }],
                        );
                    }
                }
            }
        }
    }
    set(
        "activityInfo",
        "Landroid/content/pm/ActivityInfo;",
        activity_info,
    );
    set("intent", "Landroid/content/Intent;", intent);
    set("packageInfo", "Landroid/app/LoadedApk;", loaded_apk);
    // A real launch carries the activity token assigned by the task manager.
    // The framework uses it as the key of `mActivities`; null would make every
    // hosted activity overwrite the previous one.
    let (registration, token) = register_activity_token(env)?;
    set("token", "Landroid/os/IBinder;", token);
    if std::env::var_os("PENGUDROID_PROBE_ACTIVITY_CONTEXT").is_some() {
        let Some(context_class) = env.find_class("android/app/ContextImpl") else {
            return None;
        };
        let Some(create) = env.static_method_id(
            context_class,
            "createActivityContext",
            "(Landroid/app/ActivityThread;Landroid/app/LoadedApk;Landroid/content/pm/ActivityInfo;Landroid/os/IBinder;ILandroid/content/res/Configuration;)Landroid/app/ContextImpl;",
        ) else {
            eprintln!("apphost: ContextImpl.createActivityContext contract missing");
            return None;
        };
        println!("apphost: probing ContextImpl.createActivityContext");
        let context = env.call_static_object(
            context_class,
            create,
            &[
                JValue { l: thread },
                JValue { l: loaded_apk },
                JValue { l: activity_info },
                JValue { l: token },
                JValue { i: 0 },
                JValue {
                    l: std::ptr::null_mut(),
                },
            ],
        );
        match context {
            Some(context) if !context.is_null() => {
                println!("apphost: createActivityContext probe returned");
                let Some(get_loader) =
                    env.method_id(context_class, "getClassLoader", "()Ljava/lang/ClassLoader;")
                else {
                    return None;
                };
                let loader = env
                    .call_object(context, get_loader, &[])
                    .unwrap_or(std::ptr::null_mut());
                if loader.is_null() {
                    eprintln!("apphost: activity context returned a null classloader");
                    return None;
                }
                println!("apphost: activity context classloader returned");
                let Some(thread_class) = env.find_class("android/app/ActivityThread") else {
                    return None;
                };
                let Some(instrumentation_field) = env.field_id(
                    thread_class,
                    "mInstrumentation",
                    "Landroid/app/Instrumentation;",
                ) else {
                    return None;
                };
                let instrumentation = env.object_field(thread, instrumentation_field);
                let Some(instrumentation_class) = env.find_class("android/app/Instrumentation")
                else {
                    return None;
                };
                let Some(new_activity) = env.method_id(
                    instrumentation_class,
                    "newActivity",
                    "(Ljava/lang/ClassLoader;Ljava/lang/String;Landroid/content/Intent;)Landroid/app/Activity;",
                ) else {
                    return None;
                };
                let name = env.new_string(activity_name);
                println!("apphost: probing Instrumentation.newActivity");
                match env.call_object(
                    instrumentation,
                    new_activity,
                    &[
                        JValue { l: loader },
                        JValue { l: name },
                        JValue { l: intent },
                    ],
                ) {
                    Some(activity) if !activity.is_null() => {
                        println!("apphost: Instrumentation.newActivity probe returned");
                    }
                    _ => {
                        env.describe_exception();
                        eprintln!("apphost: Instrumentation.newActivity probe failed");
                        return None;
                    }
                }
            }
            _ => {
                env.describe_exception();
                eprintln!("apphost: createActivityContext probe failed");
                return None;
            }
        }
    }
    // The activity gets its own `Resources`, built from this override
    // configuration. Leaving it null makes `ResourcesManager` fall back to a
    // bare `Configuration` whose locale list is null, and
    // `ConfigurationCompat.getLocales(...)` then NPEs.
    if let Some(config) = new_configuration(env) {
        if let Some(cfg_class) = env.find_class("android/content/res/Configuration") {
            if let Some(get_locales) =
                env.method_id(cfg_class, "getLocales", "()Landroid/os/LocaleList;")
            {
                let locales = env.call_object(config, get_locales, &[]);
                match locales {
                    Some(l) if !l.is_null() => println!("apphost: overrideConfig locales = ok"),
                    _ => eprintln!("apphost: overrideConfig locales = NULL"),
                }
            }
        }
        // Deliberately *not* setting `overrideConfig`: with an override,
        // `ResourcesManager.generateConfig` builds a fresh `Configuration` copy,
        // while without one it hands out the live `mResConfiguration` — the very
        // object `fix_app_configuration` patched. That is the only way to be
        // sure the activity sees the locale list.
        let _ = config;
    }

    let Some(handle) = env.method_id(thread_class, "handleLaunchActivity",
        "(Landroid/app/ActivityThread$ActivityClientRecord;Landroid/app/servertransaction/PendingTransactionActions;ILandroid/content/Intent;)Landroid/app/Activity;") else {
        eprintln!("apphost: Android 17 ActivityThread.handleLaunchActivity contract missing");
        return None;
    };
    let (_, pending) = new_instance(
        env,
        "android/app/servertransaction/PendingTransactionActions",
    )?;
    let args = [
        JValue { l: record },
        JValue { l: pending },
        JValue { i: 0 }, // Context.DEVICE_ID_DEFAULT
        JValue {
            l: std::ptr::null_mut(),
        },
    ];
    let direct_perform = std::env::var_os("PENGUDROID_HANDLE_LAUNCH_ACTIVITY").is_none()
        && (cfg!(target_arch = "aarch64")
            || std::env::var_os("PENGUDROID_DIRECT_PERFORM_LAUNCH").is_some());
    if initial_launch {
        crate::launcher::report_launch_stage("24/25 CREATING ACTIVITY AND ONCREATE...");
    }
    let activity = if direct_perform {
        // The full handleLaunchActivity prefix hangs in this ARM64 framework's
        // GraphicsEnvironment.hintActivityLaunch path. performLaunchActivity is
        // the framework's own next step and preserves the real Activity attach
        // and lifecycle. Keep WindowManagerGlobal initialization. Renderer
        // preload is opt-in: it reproduces the same stuck launch on AArch64.
        if let Some(window_global) = env.find_class("android/view/WindowManagerGlobal") {
            if let Some(initialize) = env.static_method_id(window_global, "initialize", "()V") {
                env.call_static_void(window_global, initialize, &[]);
            }
        }
        if let Some(renderer) = env.find_class("android/view/ThreadedRenderer") {
            let enabled = env
                .static_field_id(renderer, "sRendererEnabled", "Z")
                .map(|field| env.static_boolean_field(renderer, field))
                .unwrap_or(false);
            if enabled && std::env::var_os("PENGUDROID_PRELOAD_RENDERER").is_some() {
                if let Some(hardware) = env.find_class("android/graphics/HardwareRenderer") {
                    if let Some(preload) = env.static_method_id(hardware, "preload", "()I") {
                        let result = env.call_static_int(hardware, preload, &[]);
                        println!("apphost: HardwareRenderer.preload = {result:?}");
                    }
                }
            }
        }
        let Some(perform) = env.method_id(
            thread_class,
            "performLaunchActivity",
            "(Landroid/app/ActivityThread$ActivityClientRecord;Landroid/content/Intent;)Landroid/app/Activity;",
        ) else {
            eprintln!("apphost: ActivityThread.performLaunchActivity contract missing");
            return None;
        };
        println!("apphost: calling performLaunchActivity directly for {activity_name}");
        env.call_object(
            thread,
            perform,
            &[JValue { l: record }, JValue { l: intent }],
        )
    } else {
        println!("apphost: calling handleLaunchActivity for {activity_name}");
        env.call_object(thread, handle, &args)
    };
    match activity {
        Some(activity) if activity.is_null() => {
            eprintln!("apphost: handleLaunchActivity returned null for {activity_name}");
            None
        }
        Some(activity) => {
            println!("apphost: Activity launch returned for {activity_name}");
            // A launcher can itself be a trampoline. Retain its token for the
            // queued finish, but never start, resume or attach its window.
            let class = env.find_class("android/app/Activity")?;
            let finishing = env.method_id(class, "isFinishing", "()Z")?;
            if env.call_boolean(activity, finishing, &[])? {
                println!("apphost: {activity_name} finished during onCreate");
                let record = env.new_global_ref(record)?;
                let token = registration.id;
                std::mem::forget(registration);
                return Some(HostedActivityRecord {
                    record: record as usize,
                    token,
                    finished_in_create: true,
                });
            }
            // Initial resource lookup needs no override. A subsequent local
            // relaunch, however, copies both parts of MergedConfiguration
            // unconditionally, so supply an empty delta before the next loop.
            let (_, empty) = new_instance(env, "android/content/res/Configuration")?;
            set("overrideConfig", "Landroid/content/res/Configuration;", empty);
            let _ = webview::software_views(env, activity);
            if !initial_launch
                && std::env::var_os("PENGUDROID_SECONDARY_VIEW_SOFTWARE").as_deref()
                    == Some(std::ffi::OsStr::new("1"))
            {
                // Keep the Activity's EGL window/SurfaceViews. Only the
                // ordinary Android view tree is rasterized into a CPU layer.
                let software = (|| -> Option<bool> {
                    let activity_class = env.find_class("android/app/Activity")?;
                    let window_class = env.find_class("android/view/Window")?;
                    let view_class = env.find_class("android/view/View")?;
                    let get_window =
                        env.method_id(activity_class, "getWindow", "()Landroid/view/Window;")?;
                    let peek_decor =
                        env.method_id(window_class, "peekDecorView", "()Landroid/view/View;")?;
                    let set_layer = env.method_id(
                        view_class,
                        "setLayerType",
                        "(ILandroid/graphics/Paint;)V",
                    )?;
                    let window = env
                        .call_object(activity, get_window, &[])
                        .filter(|w| !w.is_null())?;
                    let decor = env
                        .call_object(window, peek_decor, &[])
                        .filter(|v| !v.is_null())?;
                    Some(env.call_void(
                        decor,
                        set_layer,
                        &[
                            JValue { i: 1 }, // View.LAYER_TYPE_SOFTWARE
                            JValue { l: std::ptr::null_mut() },
                        ],
                    ))
                })();
                env.exception_clear();
                println!("apphost: secondary software view layer for {activity_name}: {software:?}");
            }
            // Stage 25 and framework warm-up belong to the first non-finishing
            // activity, which may be the target of one or more trampolines.
            let first_start = ACTIVITY_STARTED_MS.load(std::sync::atomic::Ordering::Acquire) == 0;
            if first_start {
                crate::launcher::report_launch_stage("25/25 STARTING AND RESUMING ACTIVITY...");
                ACTIVITY_STARTED_MS.store(monotonic_ms() as u64, std::sync::atomic::Ordering::Release);
            }
            // The device's TransactionExecutor steps ON_CREATE -> ON_START ->
            // ON_RESUME; deliver the missing START step so activities that gate
            // behavior on `onStart` (SDLActivity's native thread) work.
            {
                let _span = first_start.then(|| crate::launcher::launch_span("activity.on_start"));
                start_activity(env, thread_class, thread, record);
            }
            {
                let _span = first_start.then(|| crate::launcher::launch_span("activity.on_resume"));
                resume_activity(env, thread_class, thread, record);
                // Receivers are often registered in Activity.onResume.
                let _ = deliver_connectivity_receivers(env, loaded_apk);
            }
            // The framework calls makeVisible only when it decides the window
            // will be visible; explicitly attach the decor for the first draw.
            {
                let _span = first_start.then(|| crate::launcher::launch_span("activity.make_visible_and_attach"));
                force_visible(env, record);
            }
            if first_start {
                crate::launcher::report_launch_complete();
            }
            if std::env::var_os("PENGUDROID_TRACE_GEOMETRY").is_some() {
                trace_activity_geometry(env, activity);
            }
            let record = env.new_global_ref(record)?;
            let token = registration.id;
            std::mem::forget(registration); // released when this record is destroyed
            Some(HostedActivityRecord {
                record: record as usize,
                token,
                finished_in_create: false,
            })
        }
        None => {
            eprintln!("apphost: handleLaunchActivity threw for {activity_name}");
            None
        }
    }
}

struct ActivityTokenRegistration {
    id: u64,
}

impl Drop for ActivityTokenRegistration {
    fn drop(&mut self) {
        forget_activity_token(self.id);
    }
}

fn forget_activity_token(id: u64) {
    if let Some(forget) = shim_symbol("__pengudroid_binder_forget_activity_token") {
        let forget: unsafe extern "C" fn(u64) = unsafe { std::mem::transmute(forget) };
        unsafe { forget(id) };
    }
}

/// ActivityThread skips Activity.recreate() for local Binder tokens (embedded
/// activities). Ask our task manager for a distinct BinderProxy, as in a real
/// app process. The ActivityClientRecord holds its strong Java reference.
fn register_activity_token(env: &JniEnv) -> Option<(ActivityTokenRegistration, JObject)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let parcel_class = env.find_class("android/os/Parcel")?;
    let obtain = env.static_method_id(parcel_class, "obtain", "()Landroid/os/Parcel;")?;
    let recycle = env.method_id(parcel_class, "recycle", "()V")?;
    let write_interface =
        env.method_id(parcel_class, "writeInterfaceToken", "(Ljava/lang/String;)V")?;
    let read_binder = env.method_id(parcel_class, "readStrongBinder", "()Landroid/os/IBinder;")?;
    let write_long = env.method_id(parcel_class, "writeLong", "(J)V")?;
    let exception = env.method_id(parcel_class, "readException", "()V")?;
    let manager = env.find_class("android/os/ServiceManager")?;
    let get = env.static_method_id(
        manager,
        "getService",
        "(Ljava/lang/String;)Landroid/os/IBinder;",
    )?;
    let broker = env.call_static_object(
        manager,
        get,
        &[JValue {
            l: env.new_string("pengudroid.activity_host"),
        }],
    )?;
    if broker.is_null() {
        return None;
    }
    let binder_class = env.find_class("android/os/IBinder")?;
    let transact = env.method_id(
        binder_class,
        "transact",
        "(ILandroid/os/Parcel;Landroid/os/Parcel;I)Z",
    )?;
    let request = env.call_static_object(parcel_class, obtain, &[])?;
    let reply = env.call_static_object(parcel_class, obtain, &[])?;
    let admitted = env.call_void(
        request,
        write_interface,
        &[JValue {
            l: env.new_string("org.pengudroid.IHostedActivity"),
        }],
    ) && env.call_void(request, write_long, &[JValue { j: id as i64 }])
        && env.call_boolean(
            broker,
            transact,
            &[
                JValue { i: 2 },
                JValue { l: request },
                JValue { l: reply },
                JValue { i: 0 },
            ],
        ) == Some(true)
        && env.call_void(reply, exception, &[]);
    let token = if admitted {
        env.call_object(reply, read_binder, &[]).filter(|token| !token.is_null())
    } else {
        None
    };
    env.call_void(reply, recycle, &[]);
    env.call_void(request, recycle, &[]);
    let Some(token) = token else {
        if admitted {
            forget_activity_token(id);
        }
        return None;
    };
    Some((ActivityTokenRegistration { id }, token))
}

/// Pause a record with the API-37 `handlePauseActivity` signal.
fn pause_activity(
    env: &JniEnv,
    thread: JObject,
    thread_class: JClass,
    record: JObject,
    finished: bool,
) -> bool {
    let Some(handle) = env.method_id(
        thread_class,
        "handlePauseActivity",
        "(Landroid/app/ActivityThread$ActivityClientRecord;ZZZLandroid/app/servertransaction/PendingTransactionActions;Ljava/lang/String;)V",
    ) else {
        eprintln!("apphost: Android 17 ActivityThread.handlePauseActivity contract missing");
        return false;
    };
    let Some((_, pending)) = new_instance(
        env,
        "android/app/servertransaction/PendingTransactionActions",
    ) else {
        return false;
    };
    let reason = env.new_string("pengudroid");
    env.call_void(
        thread,
        handle,
        &[
            JValue { l: record },
            JValue { z: finished as u8 },
            JValue { z: 0 }, // userLeaving
            JValue { z: 0 }, // autoEnteringPip
            JValue { l: pending },
            JValue { l: reason },
        ],
    )
}

/// Start and resume a record that was previously paused and stopped.
fn resume_existing_activity(env: &JniEnv, thread: JObject, thread_class: JClass, record: JObject) -> bool {
    let Some(record_class) = env.find_class("android/app/ActivityThread$ActivityClientRecord")
    else {
        return false;
    };
    let Some(stopped) = env.field_id(record_class, "stopped", "Z") else {
        return false;
    };
    // A failed launch rolls back from PAUSED, whereas finishing the next
    // activity returns to a STOPPED record. Only the latter needs onRestart /
    // onStart; API 37 deliberately throws when asked to start a paused record.
    if env.boolean_field(record, stopped) {
        // TransactionExecutor's ON_RESTART precedes ON_START. performRestart
        // also releases the window stop for this token and its subwindows.
        let Some(restart) = env.method_id(
            thread_class,
            "performRestartActivity",
            "(Landroid/app/ActivityThread$ActivityClientRecord;Z)V",
        ) else {
            return false;
        };
        if !env.call_void(thread, restart, &[JValue { l: record }, JValue { z: 0 }])
            || !start_activity(env, thread_class, thread, record)
        {
            return false;
        }
    }
    if !resume_activity(env, thread_class, thread, record) {
        return false;
    }
    force_visible(env, record);
    true
}

/// Stop a paused record and hide its decor view, as a device does once the next
/// activity has been resumed.
fn stop_activity(env: &JniEnv, thread: JObject, thread_class: JClass, record: JObject) -> bool {
    let Some(handle) = env.method_id(
        thread_class,
        "handleStopActivity",
        "(Landroid/app/ActivityThread$ActivityClientRecord;Landroid/app/servertransaction/PendingTransactionActions;ZLjava/lang/String;)V",
    ) else {
        eprintln!("apphost: Android 17 ActivityThread.handleStopActivity contract missing");
        return false;
    };
    let Some((_, pending)) = new_instance(
        env,
        "android/app/servertransaction/PendingTransactionActions",
    ) else {
        return false;
    };
    let reason = env.new_string("pengudroid");
    if !env.call_void(
        thread,
        handle,
        &[
            JValue { l: record },
            JValue { l: pending },
            JValue { z: 0 },
            JValue { l: reason },
        ],
    ) {
        eprintln!("apphost: handleStopActivity threw");
        return false;
    }
    true
}

/// Destroy a record after it finished.
fn destroy_activity(env: &JniEnv, thread: JObject, thread_class: JClass, record: JObject) {
    let Some(handle) = env.method_id(
        thread_class,
        "handleDestroyActivity",
        "(Landroid/app/ActivityThread$ActivityClientRecord;ZZLjava/lang/String;)V",
    ) else {
        eprintln!("apphost: Android 17 ActivityThread.handleDestroyActivity contract missing");
        return;
    };
    let reason = env.new_string("pengudroid");
    if !env.call_void(
        thread,
        handle,
        &[
            JValue { l: record },
            JValue { z: 1 }, // finishing
            JValue { z: 0 }, // getNonConfigInstance
            JValue { l: reason },
        ],
    ) {
        eprintln!("apphost: handleDestroyActivity threw");
    }
}

/// Force `ViewRootImpl`'s window frame to the surface size.
///
/// The frame reaches `ViewRootImpl` through the `ClientWindowFrames`
/// out-parameter of `IWindowSession.relayout`, which the broker answers. When
/// that reply is not picked up (or the traversal runs before it), the frame
/// stays `0x0`; `performMeasure` then measures the whole tree to nothing and
/// `performDraw` finds an empty dirty rect, so hwui is never asked to draw.
///
/// Setting it here is the same kind of nudge the rest of this file makes: the
/// framework object is mutated in place through JNI, so the very next traversal
/// measures against the real surface.
fn client_window_frame(env: &JniEnv, root_class: JClass, root: JObject) -> Option<JObject> {
    if let Some(field) = env.field_id(
        root_class,
        "mClientWindowFrames",
        "Landroid/window/ClientWindowFrames;",
    ) {
        let frames = env.object_field(root, field);
        if !frames.is_null() {
            if let Some(class) = env.find_class("android/window/ClientWindowFrames") {
                if let Some(frame) = env.field_id(class, "frame", "Landroid/graphics/Rect;") {
                    let rect = env.object_field(frames, frame);
                    if !rect.is_null() {
                        return Some(rect);
                    }
                }
            }
        }
    } else {
        // This framework moved the public shape to mWinFrame. A diagnostic
        // lookup must not poison scheduleTraversals with NoSuchFieldError.
        env.exception_clear();
    }
    if env.exception_check() {
        env.exception_clear();
    }
    let field = env.field_id(root_class, "mWinFrame", "Landroid/graphics/Rect;")?;
    let rect = env.object_field(root, field);
    (!rect.is_null()).then_some(rect)
}

fn force_window_frame(env: &JniEnv, root: JObject, width: i32, height: i32) {
    let Some(root_class) = env.find_class("android/view/ViewRootImpl") else {
        return;
    };
    let Some(rect_class) = env.find_class("android/graphics/Rect") else {
        return;
    };
    let set = env.method_id(rect_class, "set", "(IIII)V");

    let target = client_window_frame(env, root_class, root);
    let Some(rect) = target.filter(|r| !r.is_null()) else {
        eprintln!("apphost: ViewRootImpl window frame is unavailable");
        return;
    };
    let Some(set) = set else {
        return;
    };
    if env.call_void(
        rect,
        set,
        &[
            JValue { i: 0 },
            JValue { i: 0 },
            JValue { i: width },
            JValue { i: height },
        ],
    ) {
        println!("apphost: window frame set to {width}x{height}");
    } else {
        eprintln!("apphost: Rect.set on the window frame threw");
    }
}

/// `PENGUDROID_DUMP_ROOTS=<ms>`: print every window's real frame after a delay.
///
/// The `dump_draw_state` call in `force_visible` runs *before* the first
/// traversal, so it only sees the pre-traversal sentinels (`w=-1`,
/// `mViewVisibility=GONE`). This attaches to the VM on a timer and reports what
/// `ViewRootImpl` actually settled on, which is the only way to see the frame a
/// second window (a dialog) was given.
fn schedule_roots_dump(env: &JniEnv) {
    let Some(ms) = std::env::var("PENGUDROID_DUMP_ROOTS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
    else {
        return;
    };
    let Some(vm) = env.get_java_vm() else { return };
    let vm_addr = vm as usize;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        let vm = vm_addr as *mut c_void;
        let Some(env) = attach_current_thread(vm) else {
            return;
        };
        let (Some(wmg_class), Some(root_class)) = (
            env.find_class("android/view/WindowManagerGlobal"),
            env.find_class("android/view/ViewRootImpl"),
        ) else {
            return;
        };
        let (Some(get_instance), Some(roots_field)) = (
            env.static_method_id(
                wmg_class,
                "getInstance",
                "()Landroid/view/WindowManagerGlobal;",
            ),
            env.field_id(wmg_class, "mRoots", "Ljava/util/ArrayList;"),
        ) else {
            return;
        };
        let Some(list_class) = env.find_class("java/util/ArrayList") else {
            return;
        };
        let (Some(list_get), Some(list_size)) = (
            env.method_id(list_class, "get", "(I)Ljava/lang/Object;"),
            env.method_id(list_class, "size", "()I"),
        ) else {
            return;
        };
        let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
            return;
        };
        let roots = env.object_field(wmg, roots_field);
        let count = env.call_int(roots, list_size, &[]).unwrap_or(0);
        let int = |name: &str, obj: JObject| -> Option<i32> {
            let f = env.field_id(root_class, name, "I")?;
            Some(env.int_field(obj, f))
        };
        for i in 0..count {
            let Some(root) = env.call_object(roots, list_get, &[JValue { i }]) else {
                continue;
            };
            if root.is_null() {
                continue;
            }
            let mut frame = String::from("none");
            let rect_source = client_window_frame(&env, root_class, root);
            if let (Some(rect), Some(rect_class)) =
                (rect_source, env.find_class("android/graphics/Rect"))
            {
                if let Some(desc) = env.method_id(rect_class, "toString", "()Ljava/lang/String;") {
                    frame = env
                        .call_object(rect, desc, &[])
                        .and_then(|s| env.get_string(s))
                        .unwrap_or_else(|| "?".into());
                }
            }
            println!(
                "apphost: root {i} settled w={:?} h={:?} mClientWindowFrames.frame={frame}",
                int("mWidth", root),
                int("mHeight", root),
            );
            dump_draw_state(&env, root, i as usize);
        }
    });
}

/// `Object.getClass().getName()` for diagnostics.
fn class_name_of(env: &JniEnv, obj: JObject) -> Option<String> {
    if obj.is_null() {
        return None;
    }
    let obj_class = env.find_class("java/lang/Object")?;
    let get_class = env.method_id(obj_class, "getClass", "()Ljava/lang/Class;")?;
    let cls = env.call_object(obj, get_class, &[])?;
    let class_class = env.find_class("java/lang/Class")?;
    let get_name = env.method_id(class_class, "getName", "()Ljava/lang/String;")?;
    env.call_object(cls, get_name, &[])
        .and_then(|n| env.get_string(n))
}

/// Print the flags `performTraversals` consults before it decides to draw.
///
/// `performDraw` is skipped when `cancelDraw` is true, and `cancelDraw` is
/// `mAttachInfo.mTreeObserver.dispatchOnPreDraw() || !isViewVisible`. This says
/// which of the two fired and who the pre-draw listeners are.
fn dump_draw_state(env: &JniEnv, root: JObject, index: usize) {
    let Some(root_class) = env.find_class("android/view/ViewRootImpl") else {
        return;
    };
    let boolean = |name: &str| -> Option<bool> {
        let f = env.field_id(root_class, name, "Z")?;
        Some(env.boolean_field(root, f))
    };
    let int = |name: &str| -> Option<i32> {
        let f = env.field_id(root_class, name, "I")?;
        Some(env.int_field(root, f))
    };
    println!(
        "apphost: root {index} flags first={:?} added={:?} stopped={:?} inTraversal={:?} appVisible={:?} reportNextDraw={:?} w={:?} h={:?} viewVisibility={:?}",
        boolean("mFirst"),
        boolean("mAdded"),
        boolean("mStopped"),
        boolean("mIsInTraversal"),
        boolean("mAppVisible"),
        boolean("mReportNextDraw"),
        int("mWidth"),
        int("mHeight"),
        int("mViewVisibility"),
    );
    let Some(attach_field) =
        env.field_id(root_class, "mAttachInfo", "Landroid/view/View$AttachInfo;")
    else {
        return;
    };
    let attach = env.object_field(root, attach_field);
    if attach.is_null() {
        println!("apphost: root {index} mAttachInfo is null");
        return;
    }
    let Some(attach_class) = env.find_class("android/view/View$AttachInfo") else {
        return;
    };
    for (name, signature) in [
        ("mHardwareAccelerated", "Z"),
        ("mHardwareAccelerationRequested", "Z"),
    ] {
        if let Some(field) = env.field_id(attach_class, name, signature) {
            println!(
                "apphost: root {index} {name} = {}",
                env.boolean_field(attach, field)
            );
        }
    }
    if let Some(attributes_field) = env.field_id(
        root_class,
        "mWindowAttributes",
        "Landroid/view/WindowManager$LayoutParams;",
    ) {
        let attributes = env.object_field(root, attributes_field);
        if let Some(attributes_class) = env.find_class("android/view/WindowManager$LayoutParams") {
            if let Some(flags) = env.field_id(attributes_class, "flags", "I") {
                println!(
                    "apphost: root {index} window flags = {:#x}",
                    env.int_field(attributes, flags)
                );
            }
        }
    }
    if let Some(f) = env.field_id(
        attach_class,
        "mThreadedRenderer",
        "Landroid/view/ThreadedRenderer;",
    ) {
        let renderer = env.object_field(attach, f);
        println!(
            "apphost: root {index} mThreadedRenderer = {}",
            class_name_of(env, renderer).unwrap_or_else(|| "null".into())
        );
        if !renderer.is_null() {
            // `isEnabled` is declared on the superclass; `GetMethodID` searches
            // the hierarchy, so asking the concrete class works.
            if let Some(renderer_class) = env.find_class("android/view/ThreadedRenderer") {
                if let Some(is_enabled) = env.method_id(renderer_class, "isEnabled", "()Z") {
                    println!(
                        "apphost: root {index} mThreadedRenderer.isEnabled() = {:?}",
                        env.call_boolean(renderer, is_enabled, &[])
                    );
                }
            }
            if let Some(hardware_class) = env.find_class("android/graphics/HardwareRenderer") {
                if let Some(native_proxy) = env.field_id(hardware_class, "mNativeProxy", "J") {
                    println!(
                        "apphost: root {index} renderer native proxy = {:#x}",
                        env.long_field(renderer, native_proxy)
                    );
                }
            }
        }
    }
    if let Some(f) = env.field_id(attach_class, "mWindowVisibility", "I") {
        println!(
            "apphost: root {index} mWindowVisibility = {}",
            env.int_field(attach, f)
        );
    }
    if let Some(f) = env.field_id(attach_class, "mDisplayState", "I") {
        println!(
            "apphost: root {index} mDisplayState = {} (0=UNKNOWN 1=OFF 2=ON)",
            env.int_field(attach, f)
        );
    }
    if let Some(display_field) = env.field_id(root_class, "mDisplay", "Landroid/view/Display;") {
        let display = env.object_field(root, display_field);
        if !display.is_null() {
            if let Some(display_class) = env.find_class("android/view/Display") {
                if let Some(get_state) = env.method_id(display_class, "getState", "()I") {
                    println!(
                        "apphost: root {index} mDisplay.getState() = {:?}",
                        env.call_int(display, get_state, &[])
                    );
                }
            }
        }
    }
    let Some(obs_field) = env.field_id(
        attach_class,
        "mTreeObserver",
        "Landroid/view/ViewTreeObserver;",
    ) else {
        return;
    };
    let observer = env.object_field(attach, obs_field);
    if observer.is_null() {
        println!("apphost: root {index} mTreeObserver is null");
        return;
    }
    let Some(obs_class) = env.find_class("android/view/ViewTreeObserver") else {
        return;
    };
    for (field_name, label) in [
        ("mOnPreDrawListeners", "preDraw"),
        ("mOnGlobalLayoutListeners", "globalLayout"),
    ] {
        let Some(f) = env.field_id(
            obs_class,
            field_name,
            "Landroid/view/ViewTreeObserver$CopyOnWriteArray;",
        ) else {
            continue;
        };
        let array = env.object_field(observer, f);
        if array.is_null() {
            println!("apphost: root {index} {label} listeners = null");
            continue;
        }
        let Some(array_class) = env.find_class("android/view/ViewTreeObserver$CopyOnWriteArray")
        else {
            continue;
        };
        let Some(data_field) = env.field_id(array_class, "mData", "[Ljava/lang/Object;") else {
            continue;
        };
        let data = env.object_field(array, data_field);
        if data.is_null() {
            println!("apphost: root {index} {label} listeners = empty");
            continue;
        }
        let len = env.array_length(data);
        let mut names = Vec::new();
        for i in 0..len {
            let item = env.array_get(data, i);
            if item.is_null() {
                continue;
            }
            names.push(class_name_of(env, item).unwrap_or_else(|| "?".into()));
        }
        println!(
            "apphost: root {index} {label} listeners ({len}) = {}",
            if names.is_empty() {
                "-".to_string()
            } else {
                names.join(", ")
            }
        );
    }
}

/// Attach the decor view and ask for a traversal.
///
/// Without this the window is created but `ViewRootImpl` never reaches
/// `performDraw`: `isViewVisible()` stays false, so hwui is initialised (it
/// creates its EGL surface) and then never draws a frame.
fn force_visible(env: &JniEnv, record: JObject) {
    let Some(record_class) = env.find_class("android/app/ActivityThread$ActivityClientRecord")
    else {
        return;
    };
    let Some(activity_field) = env.field_id(record_class, "activity", "Landroid/app/Activity;")
    else {
        return;
    };
    let activity = env.object_field(record, activity_field);
    if activity.is_null() {
        return;
    }
    let Some(activity_class) = env.find_class("android/app/Activity") else {
        return;
    };
    // A result callback can finish a routing activity during handleResumeActivity.
    // Android deliberately leaves it without a window; do not reattach its decor.
    if env.method_id(activity_class, "isFinishing", "()Z")
        .and_then(|method| env.call_boolean(activity, method, &[]))
        == Some(true)
    {
        return;
    }
    let Some(decor_field) = env.field_id(activity_class, "mDecor", "Landroid/view/View;") else {
        return;
    };
    // A redirect during onResume may intentionally leave mDecor unset.
    // makeVisible assumes ActivityThread already prepared the window.
    let decor = env.object_field(activity, decor_field);
    if decor.is_null() {
        return;
    }
    if let Some(make_visible) = env.method_id(activity_class, "makeVisible", "()V") {
        if !env.call_void(activity, make_visible, &[]) {
            eprintln!("apphost: Activity.makeVisible threw");
            return;
        }
        println!("apphost: Activity.makeVisible() done");
    }

    // Reach the real `ViewRootImpl` through
    // `WindowManagerGlobal.getInstance().mRoots` (both @hide/private; JNI ignores
    // access modifiers). `View.getViewRootImpl()` is null for this decor view.
    let Some(wmg_class) = env.find_class("android/view/WindowManagerGlobal") else {
        return;
    };
    let Some(get_instance) = env.static_method_id(
        wmg_class,
        "getInstance",
        "()Landroid/view/WindowManagerGlobal;",
    ) else {
        return;
    };
    let Some(wmg) = env.call_static_object(wmg_class, get_instance, &[]) else {
        return;
    };
    if wmg.is_null() {
        return;
    }
    let Some(roots_field) = env.field_id(wmg_class, "mRoots", "Ljava/util/ArrayList;") else {
        return;
    };
    let roots = env.object_field(wmg, roots_field);
    if roots.is_null() {
        return;
    }
    let Some(list_class) = env.find_class("java/util/ArrayList") else {
        return;
    };
    let Some(size_m) = env.method_id(list_class, "size", "()I") else {
        return;
    };
    let Some(get_m) = env.method_id(list_class, "get", "(I)Ljava/lang/Object;") else {
        return;
    };
    let count = env.call_int(roots, size_m, &[]).unwrap_or(0);
    println!("apphost: WindowManagerGlobal.mRoots size = {count}");
    let Some(root_class) = env.find_class("android/view/ViewRootImpl") else {
        return;
    };
    let Some(schedule) = env.method_id(root_class, "scheduleTraversals", "()V") else {
        return;
    };
    let Some(view_field) = env.field_id(root_class, "mView", "Landroid/view/View;") else {
        return;
    };
    for index in 0..count {
        let Some(root) = env.call_object(roots, get_m, &[JValue { i: index }]) else {
            continue;
        };
        if root.is_null() {
            continue;
        }
        if !env.is_same_object(env.object_field(root, view_field), decor) {
            continue;
        }
        // handleResumeActivity can leave the window stopped when returning
        // to an already-attached decor. makeVisible only changes visibility;
        // a stopped ViewRoot neither redraws nor participates in hit testing.
        // Clear it via the framework API on this activity's root only.
        if let Some(stopped) = env.field_id(root_class, "mStopped", "Z") {
            if env.boolean_field(root, stopped) {
                let resumed = env
                    .method_id(root_class, "setWindowStopped", "(Z)V")
                    .is_some_and(|set| env.call_void(root, set, &[JValue { z: 0 }]));
                if !resumed || env.boolean_field(root, stopped) {
                    eprintln!("apphost: could not restart stopped window root {index}");
                    break;
                }
                println!("apphost: restarted stopped window root {index}");
            }
        }
        surface_window(env, root_class, root, index as usize);
        break;
    }
}

/// The window manager's half for windows added after launch: dialogs, popups
/// and SDK overlays (a captcha box, a permission prompt) go through
/// `WindowManager.addView` and, with no window manager, never receive a
/// surface, so they exist but are never drawn. Throttled; main thread only.
fn attach_new_windows(env: &JniEnv) {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(250)) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    let _ = (|| -> Option<()> {
        let _frame = env.local_frame(32)?;
        let wmg_class = env.find_class("android/view/WindowManagerGlobal")?;
        let get_instance = env.static_method_id(
            wmg_class,
            "getInstance",
            "()Landroid/view/WindowManagerGlobal;",
        )?;
        let wmg = env.call_static_object(wmg_class, get_instance, &[])?;
        if wmg.is_null() {
            return None;
        }
        let roots = env.object_field(
            wmg,
            env.field_id(wmg_class, "mRoots", "Ljava/util/ArrayList;")?,
        );
        if roots.is_null() {
            return None;
        }
        let list_class = env.find_class("java/util/ArrayList")?;
        let size = env.method_id(list_class, "size", "()I")?;
        let get = env.method_id(list_class, "get", "(I)Ljava/lang/Object;")?;
        let root_class = env.find_class("android/view/ViewRootImpl")?;
        let view_field = env.field_id(root_class, "mView", "Landroid/view/View;")?;
        let added = env.field_id(root_class, "mAdded", "Z")?;
        let stopped = env.field_id(root_class, "mStopped", "Z")?;
        let sc_field = env.field_id(
            root_class,
            "mSurfaceControl",
            "Landroid/view/SurfaceControl;",
        )?;
        let sc_class = env.find_class("android/view/SurfaceControl")?;
        let sc_valid = env.method_id(sc_class, "isValid", "()Z")?;
        let view_class = env.find_class("android/view/View")?;
        let visibility = env.method_id(view_class, "getVisibility", "()I")?;
        // An Activity's own window is surfaced when it resumes; only windows
        // of type above TYPE_BASE_APPLICATION (1) are this function's business.
        let params_field = env.field_id(
            root_class,
            "mWindowAttributes",
            "Landroid/view/WindowManager$LayoutParams;",
        )?;
        let params_class = env.find_class("android/view/WindowManager$LayoutParams")?;
        let type_field = env.field_id(params_class, "type", "I")?;
        for i in 0..env.call_int(roots, size, &[])? {
            let Some(root) = env.call_object(roots, get, &[JValue { i }]) else {
                continue;
            };
            if root.is_null() || !env.boolean_field(root, added) || env.boolean_field(root, stopped)
            {
                continue;
            }
            let view = env.object_field(root, view_field);
            if view.is_null() || env.call_int(view, visibility, &[]) != Some(0) {
                continue;
            }
            let params = env.object_field(root, params_field);
            if params.is_null() || env.int_field(params, type_field) <= 1 {
                continue;
            }
            let sc = env.object_field(root, sc_field);
            if !sc.is_null() && env.call_boolean(sc, sc_valid, &[]) == Some(true) {
                continue;
            }
            println!(
                "apphost: window root {i} (type {}) was added without a surface; attaching one",
                env.int_field(params, type_field)
            );
            surface_window(env, root_class, root, i as usize);
        }
        Some(())
    })();
}

/// Center a dialog decor drawn inside the emulated full-display frame.
/// The decor is translated inside its buffer, so input must remove both the
/// translation and the decor's layout offset; see `window_origin`.
fn apply_full_frame_gravity(
    env: &JniEnv,
    root_class: JClass,
    view_class: JClass,
    params_class: JClass,
    root: JObject,
    view: JObject,
    params: JObject,
) {
    if root.is_null() || view.is_null() || params.is_null() {
        return;
    }
    let Some(gravity_field) = env.field_id(params_class, "gravity", "I") else {
        return;
    };
    let gravity = env.int_field(params, gravity_field);
    let center_x = gravity & 0x7 == 0x1; // Gravity.CENTER_HORIZONTAL
    let center_y = gravity & 0x70 == 0x10; // Gravity.CENTER_VERTICAL
    if !center_x && !center_y {
        return;
    }
    let width = env
        .method_id(view_class, "getWidth", "()I")
        .and_then(|method| env.call_int(view, method, &[]))
        .unwrap_or(0);
    let height = env
        .method_id(view_class, "getHeight", "()I")
        .and_then(|method| env.call_int(view, method, &[]))
        .unwrap_or(0);
    if width <= 0 || height <= 0 {
        return;
    }
    let left = env
        .method_id(view_class, "getLeft", "()I")
        .and_then(|method| env.call_int(view, method, &[]))
        .unwrap_or(0);
    let top = env
        .method_id(view_class, "getTop", "()I")
        .and_then(|method| env.call_int(view, method, &[]))
        .unwrap_or(0);
    let target_x = if center_x {
        ((surface_w() - width) / 2 - left) as f32
    } else {
        0.0
    };
    let target_y = if center_y {
        ((surface_h() - height) / 2 - top) as f32
    } else {
        0.0
    };
    let current_x = env
        .method_id(view_class, "getTranslationX", "()F")
        .and_then(|method| env.call_float(view, method, &[]))
        .unwrap_or(0.0);
    let current_y = env
        .method_id(view_class, "getTranslationY", "()F")
        .and_then(|method| env.call_float(view, method, &[]))
        .unwrap_or(0.0);
    if (!center_x || (current_x - target_x).abs() < 0.5)
        && (!center_y || (current_y - target_y).abs() < 0.5)
    {
        return;
    }
    if center_x {
        if let Some(method) = env.method_id(view_class, "setTranslationX", "(F)V") {
            env.call_void(view, method, &[JValue { f: target_x }]);
        }
    }
    if center_y {
        if let Some(method) = env.method_id(view_class, "setTranslationY", "(F)V") {
            env.call_void(view, method, &[JValue { f: target_y }]);
        }
    }
    println!(
        "apphost: centered dialog decor {width}x{height} at {left},{top}; translation={target_x},{target_y}"
    );
}

/// Recover Android gravity offsets without moving the decor inside its buffer.
fn anchored_popup_frame(
    [display_width, display_height]: [i32; 2],
    [width, height]: [i32; 2],
    [x, y]: [i32; 2],
    gravity: i32,
    rtl: bool,
) -> Option<[i32; 4]> {
    // Android uses the same axis flags horizontally and vertically: center
    // (1), near edge (3), far edge (5). Offsets from the far edge are inward.
    fn axis(display: i32, size: i32, offset: i32, anchor: i32) -> Option<i32> {
        let room = display - size.clamp(0, display);
        let origin = match anchor {
            3 => offset,
            1 if size > 0 => (room / 2).saturating_add(offset),
            5 if size > 0 => room.saturating_sub(offset),
            _ => return None, // Unsupported gravity or WRAP_CONTENT not measured yet.
        };
        Some(origin.clamp(0, room))
    }
    let mut horizontal = gravity & 0x7;
    if gravity & 0x0080_0000 != 0 && rtl && matches!(horizontal, 3 | 5) {
        horizontal = 8 - horizontal; // START ↔ END, but leave absolute LEFT/RIGHT alone.
    }
    let x = axis(display_width, width, x, horizontal)?;
    let y = axis(display_height, height, y, (gravity >> 4) & 0x7)?;
    // Keep the full-size buffer rectangle: HWUI paints the small decor at
    // its buffer origin. Only the layer's position changes.
    Some([x, y, x + display_width, y + display_height])
}

fn normalized_root_frame(frame: [i32; 4], [width, height]: [i32; 2]) -> [i32; 4] {
    if frame[2] <= frame[0] || frame[3] <= frame[1] {
        // During async relayout Android temporarily clears mWinFrame.
        [0, 0, width, height]
    } else {
        frame
    }
}

fn install_popup_frame_resolver() {
    type Resolver = unsafe extern "C" fn(*mut c_void, JObject, JObject, *mut [i32; 4]) -> bool;
    type SetResolver = unsafe extern "C" fn(Resolver);

    unsafe extern "C" fn resolve(
        env: *mut c_void,
        params: JObject,
        view: JObject,
        frame: *mut [i32; 4],
    ) -> bool {
        let env = JniEnv(env);
        let Some(_refs) = env.local_frame(32) else { return false };
        if let Some(positioned) = fallback_popup_frame(&env, params, view, *frame) {
            *frame = positioned;
            true
        } else {
            false
        }
    }

    if let Some(symbol) = shim_symbol("__pengudroid_set_popup_frame_resolver") {
        let set: SetResolver = unsafe { std::mem::transmute(symbol) };
        unsafe { set(resolve) };
    }
}

/// Recover a subwindow's anchor when the emulated session returned a
/// full-display placeholder. BLAST's first frame, later composition updates
/// and input all use this origin.
fn fallback_popup_frame(
    env: &JniEnv,
    params: JObject,
    view: JObject,
    frame: [i32; 4],
) -> Option<[i32; 4]> {
    let display = [surface_w(), surface_h()];
    if std::env::var_os("PENGUDROID_QT_HOST").is_none()
        || normalized_root_frame(frame, display) != [0, 0, display[0], display[1]]
        || params.is_null()
        || view.is_null()
    {
        return None;
    }
    let attrs = env.find_class("android/view/WindowManager$LayoutParams")?;
    let attr = |name| Some(env.int_field(params, env.field_id(attrs, name, "I")?));
    if !(1000..=1999).contains(&attr("type")?) {
        return None;
    }
    let gravity = attr("gravity")?;
    let offset = [attr("x")?, attr("y")?];
    let class = env.find_class("android/view/View")?;
    let query = |name| env.call_int(view, env.method_id(class, name, "()I")?, &[]);
    let rtl = gravity & 0x0080_0000 != 0 && query("getLayoutDirection")? == 1;
    let size = [
        query("getWidth")?.max(query("getMeasuredWidth")?).max(attr("width")?),
        query("getHeight")?.max(query("getMeasuredHeight")?).max(attr("height")?),
    ];
    anchored_popup_frame(display, size, offset, gravity, rtl)
}

/// Tracks the Java screen origin of a popup positioned by the Qt compositor.
/// Use a global AttachInfo reference only across main-Looper passes.
struct PopupScreenOrigin<'a> {
    env: &'a JniEnv,
    attach: JObject,
    fields: [crate::jni::JFieldId; 2],
    origin: [i32; 2],
}

impl PopupScreenOrigin<'_> {
    fn changed(&self) -> bool {
        self.fields.into_iter().zip(self.origin).any(|(field, value)| {
            self.env.int_field(self.attach, field) != value
        })
    }
}

impl Drop for PopupScreenOrigin<'_> {
    fn drop(&mut self) {
        self.env.delete_global_ref(self.attach);
    }
}

/// Publish real ViewRoot/Surface identities for gleshim. This observer runs on
/// the main Looper, so type/visibility and Surface.mNativeObject are read at
/// Android's ownership boundary rather than guessed from EGL creation order.
fn register_window_layers<'a>(
    env: &'a JniEnv,
    popup_origins: &mut Vec<PopupScreenOrigin<'a>>,
    stack_changed: bool,
) {
    use std::collections::HashMap;
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    // The last field is a global Surface reference retained until retirement.
    // It prevents GC-dependent native buffer lifetime without confusing a
    // Surface object that copyFrom has already retargeted to a newer queue.
    // Besides Surface, retain the renderer that owns HWUI's native sp<Surface>.
    // Keep the native renderer identity and last published frame as well.
    static REGISTERED: std::sync::LazyLock<
        std::sync::Mutex<HashMap<u64, (u64, i32, bool, usize, usize, u64, [i32; 4])>>,
    > = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if !stack_changed && last.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(50))
            // A traversal can write the placeholder origin back into AttachInfo.
            // Publish the current anchor before the next Looper message (which
            // could open an anchored panel), not after the regular scan delay.
            && !popup_origins.iter().any(PopupScreenOrigin::changed)
        {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    fn send(message: pengudroid_proto::Message) -> bool {
        static CLIENT: std::sync::OnceLock<std::sync::Mutex<Option<crate::Client>>> =
            std::sync::OnceLock::new();
        let mut slot = CLIENT
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            let Ok(client) = crate::Client::connect() else {
                return false;
            };
            if client.handshake(pengudroid_proto::Role::Guest).is_err() {
                return false;
            }
            *slot = Some(client);
        }
        let result = slot.as_ref().unwrap().request(&message);
        if result.is_err() {
            *slot = None;
        }
        matches!(result, Ok((pengudroid_proto::Message::Ack, _)))
    }
    let _ = (|| -> Option<()> {
        let _frame = env.local_frame(128)?;
        let wmg_class = env.find_class("android/view/WindowManagerGlobal")?;
        let get_instance = env.static_method_id(
            wmg_class,
            "getInstance",
            "()Landroid/view/WindowManagerGlobal;",
        )?;
        let wmg = env.call_static_object(wmg_class, get_instance, &[])?;
        let roots = env.object_field(
            wmg,
            env.field_id(wmg_class, "mRoots", "Ljava/util/ArrayList;")?,
        );
        let list_class = env.find_class("java/util/ArrayList")?;
        let size = env.method_id(list_class, "size", "()I")?;
        let get = env.method_id(list_class, "get", "(I)Ljava/lang/Object;")?;
        let root_class = env.find_class("android/view/ViewRootImpl")?;
        let params_field = env.field_id(
            root_class,
            "mWindowAttributes",
            "Landroid/view/WindowManager$LayoutParams;",
        )?;
        let surface_field = env.field_id(root_class, "mSurface", "Landroid/view/Surface;")?;
        let added = env.field_id(root_class, "mAdded", "Z")?;
        let stopped = env.field_id(root_class, "mStopped", "Z")?;
        let view_field = env.field_id(root_class, "mView", "Landroid/view/View;")?;
        let params_class = env.find_class("android/view/WindowManager$LayoutParams")?;
        let type_field = env.field_id(params_class, "type", "I")?;
        let surface_class = env.find_class("android/view/Surface")?;
        let native_field = env.field_id(surface_class, "mNativeObject", "J")?;
        let surface_release = env.method_id(surface_class, "release", "()V");
        let attach_field =
            env.field_id(root_class, "mAttachInfo", "Landroid/view/View$AttachInfo;")?;
        let attach_class = env.find_class("android/view/View$AttachInfo")?;
        let qt_host = std::env::var_os("PENGUDROID_QT_HOST").is_some();
        let origin_fields = (|| {
            qt_host.then_some(())?;
            Some([
                env.field_id(attach_class, "mWindowLeft", "I")?,
                env.field_id(attach_class, "mWindowTop", "I")?,
            ])
        })();
        let renderer_field = env.field_id(
            attach_class,
            "mThreadedRenderer",
            "Landroid/view/ThreadedRenderer;",
        )?;
        let hardware_class = env.find_class("android/graphics/HardwareRenderer")?;
        let native_proxy_field = env.field_id(hardware_class, "mNativeProxy", "J")?;
        let renderer_destroy = env.method_id(hardware_class, "destroy", "()V");
        let view_class = env.find_class("android/view/View")?;
        let visibility = env.method_id(view_class, "getVisibility", "()I")?;
        let invalidate = env.method_id(view_class, "invalidate", "()V")?;
        let system = env.find_class("java/lang/System")?;
        let identity = env.static_method_id(system, "identityHashCode", "(Ljava/lang/Object;)I")?;
        let rect_class = env.find_class("android/graphics/Rect")?;
        let frame_field = env.field_id(root_class, "mWinFrame", "Landroid/graphics/Rect;");
        let insets_field = env.field_id(params_class, "surfaceInsets", "Landroid/graphics/Rect;");
        let read_rect = |rect: JObject| -> Option<[i32; 4]> {
            if rect.is_null() {
                return None;
            }
            Some([
                env.int_field(rect, env.field_id(rect_class, "left", "I")?),
                env.int_field(rect, env.field_id(rect_class, "top", "I")?),
                env.int_field(rect, env.field_id(rect_class, "right", "I")?),
                env.int_field(rect, env.field_id(rect_class, "bottom", "I")?),
            ])
        };
        let mut current = Vec::new();
        let mut regions = HashMap::new();
        let mut current_origins = Vec::new();
        let mut scene = if qt_host {
            window_scene::Capture::new(env, root_class, params_class)
        } else {
            None
        };
        for i in 0..env.call_int(roots, size, &[])? {
            let Some(root) = env.call_object(roots, get, &[JValue { i }]) else {
                continue;
            };
            if root.is_null() {
                continue;
            }
            let params = env.object_field(root, params_field);
            if params.is_null() {
                continue;
            }
            let window_type = env.int_field(params, type_field);
            let view = env.object_field(root, view_field);
            let visible = env.boolean_field(root, added)
                && !env.boolean_field(root, stopped)
                && !view.is_null()
                && env.call_int(view, visibility, &[]) == Some(0);
            let root_id = env
                .call_static_int(system, identity, &[JValue { l: root }])
                .unwrap_or(0) as u32 as u64;
            if let Some(scene) = &mut scene {
                scene.add(env, root, params, root_id as u32, window_type, visible);
            }
            // Logical window lifetime is independent of BLAST attachment.
            let surface = env.object_field(root, surface_field);
            if surface.is_null() {
                continue;
            }
            let native = env.long_field(surface, native_field) as u64;
            if native == 0 {
                continue;
            }
            let attach = env.object_field(root, attach_field);
            let renderer = if attach.is_null() {
                std::ptr::null_mut()
            } else {
                env.object_field(attach, renderer_field)
            };
            let renderer_proxy = if renderer.is_null() {
                0
            } else {
                env.long_field(renderer, native_proxy_field) as u64
            };
            let frame = normalized_root_frame(
                frame_field.and_then(|field| read_rect(env.object_field(root, field))).unwrap_or([0; 4]),
                [surface_w(), surface_h()],
            );
            let frame = if visible && window_type > 1 {
                if let Some(popup_frame) = fallback_popup_frame(env, params, view, frame) {
                    // The compositor gives this popup a real screen origin,
                    // but the emulated relayout still returned (0,0). Mirror
                    // the visible origin in the main-thread AttachInfo used by
                    // View.getLocationOnScreen(). A second window can then
                    // anchor to a view in this popup. Leave mWinFrame and the
                    // buffer geometry alone: layout is still full-display.
                    if let Some(fields) = origin_fields.filter(|_| !attach.is_null()) {
                        let [x, y, ..] = popup_frame;
                        let origin = [x, y];
                        for (field, value) in fields.into_iter().zip(origin) {
                            if env.int_field(attach, field) != value {
                                env.set_int_field(attach, field, value);
                            }
                        }
                        if let Some(attach) = env.new_global_ref(attach) {
                            current_origins.push(PopupScreenOrigin { env, attach, fields, origin });
                        }
                    }
                    popup_frame
                } else {
                    // Legacy centering for dialogs. A positioned popup must not
                    // receive another offset inside its buffer.
                    apply_full_frame_gravity(
                        env,
                        root_class,
                        view_class,
                        params_class,
                        root,
                        view,
                        params,
                    );
                    frame
                }
            } else {
                frame
            };
            if qt_host && visible && (1000..=1999).contains(&window_type) {
                if let Some(region) = snapshot_popup_touch_region(env, root_class, root) {
                    regions.insert(root_id, region);
                }
            }
            current.push((
                native,
                root_id,
                window_type,
                visible,
                surface as usize,
                renderer as usize,
                renderer_proxy,
                view as usize,
                frame,
                insets_field
                    .and_then(|field| read_rect(env.object_field(params, field)))
                    .unwrap_or([0; 4]),
            ));
        }
        if let Some(scene) = scene {
            scene.publish(env, roots, send);
        }
        if qt_host {
            *popup_origins = current_origins;
            *popup_touch_regions().lock().unwrap_or_else(|e| e.into_inner()) = regions;
        }
        let mut registered = REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
        for &(
            native,
            root_id,
            window_type,
            visible,
            surface,
            renderer,
            renderer_proxy,
            view,
            frame,
            surface_insets,
        ) in &current
        {
            if registered.get(&native).is_some_and(|entry| {
                entry.0 == root_id && entry.1 == window_type && entry.2 == visible && entry.6 == frame
            }) {
                continue;
            }
            if !registered.contains_key(&native) && visible {
                let view = view as JObject;
                if !view.is_null() {
                    // HWUI can carry dirty regions across replacement
                    // EGLSurfaces. Its first frame then contains only changed
                    // counters/images, with unchanged text missing. A new
                    // native Surface has no valid preserved content, so force
                    // one complete redraw on the Android main thread.
                    env.call_void(view, invalidate, &[]);
                    println!(
                        "apphost: invalidated full view for new native={native:#x} root={root_id}"
                    );
                }
            }
            if send(pengudroid_proto::Message::RegisterWindowLayer {
                native_window: native,
                root_id,
                window_type,
                visible,
                frame,
                surface_insets,
            }) {
                println!("apphost: layer native={native:#x} root={root_id} type={window_type} visible={visible} frame={frame:?} surface_insets={surface_insets:?}");
                if visible && window_type == 1 {
                    crate::boot_dex_paging::activity_layer_visible();
                    crate::aurora_assets::activity_layer_visible();
                }
                let surface_ref = registered
                    .get(&native)
                    .map(|entry| entry.3)
                    .or_else(|| {
                        env.new_global_ref(surface as JObject)
                            .map(|reference| reference as usize)
                    })
                    .unwrap_or(0);
                let renderer_ref = registered
                    .get(&native)
                    .map(|entry| entry.4)
                    .or_else(|| {
                        env.new_global_ref(renderer as JObject)
                            .map(|reference| reference as usize)
                    })
                    .unwrap_or(0);
                if let Some(old) = registered.insert(
                    native,
                    (
                        root_id,
                        window_type,
                        visible,
                        surface_ref,
                        renderer_ref,
                        renderer_proxy,
                        frame,
                    ),
                ) {
                    if old.3 != surface_ref {
                        env.delete_global_ref(old.3 as JObject);
                    }
                    if old.4 != renderer_ref {
                        env.delete_global_ref(old.4 as JObject);
                    }
                }
            }
        }
        let retired: Vec<_> = registered
            .keys()
            .copied()
            .filter(|native| !current.iter().any(|(n, ..)| n == native))
            .collect();
        let mut retired_owner = false;
        for native in retired {
            if let Some((root_id, window_type, _, surface, renderer, renderer_proxy, _)) =
                registered.remove(&native)
            {
                // Relayout can replace the BLAST surface several times while
                // the same ViewRoot and HWUI renderer are still drawing the
                // first screen. Release the old references as usual, but
                // don't request a full-heap collection for a live owner.
                retired_owner |= !same_render_owner(
                    root_id,
                    renderer_proxy,
                    current.iter().map(|entry| (entry.1, entry.6)),
                );
                if send(pengudroid_proto::Message::RegisterWindowLayer {
                    native_window: native,
                    root_id,
                    window_type,
                    visible: false,
                    frame: [0; 4],
                    surface_insets: [0; 4],
                }) {
                    println!("apphost: layer native={native:#x} root={root_id} retired");
                }
                if surface != 0 {
                    let surface = surface as JObject;
                    // copyFrom may have retargeted the same Java object. In
                    // that case it already released our old native pointer and
                    // release() here would incorrectly kill the new surface.
                    if env.long_field(surface, native_field) as u64 == native {
                        if let Some(release) = surface_release {
                            env.call_void(surface, release, &[]);
                            println!("apphost: released retired Surface native={native:#x}");
                        }
                    }
                    env.delete_global_ref(surface);
                }
                if renderer != 0 {
                    let renderer = renderer as JObject;
                    let still_used = current.iter().any(|entry| entry.6 == renderer_proxy);
                    println!("apphost: retired renderer={renderer:p} proxy={renderer_proxy:#x} still_used={still_used}");
                    // A ViewRoot can reuse its renderer for a replacement
                    // surface. Destroy only a native proxy no current layer owns.
                    if renderer_proxy != 0 && !still_used {
                        if let Some(destroy) = renderer_destroy {
                            env.call_void(renderer, destroy, &[]);
                            println!(
                                "apphost: destroyed retired renderer proxy={renderer_proxy:#x}"
                            );
                        }
                    }
                    env.delete_global_ref(renderer);
                }
            }
        }
        let trim_on_root = std::env::var("PENGUDROID_TRIM_ON_ROOT")
            .map(|value| value.trim() != "0")
            .unwrap_or(true);
        if retired_owner && trim_on_root {
            request_art_gc_and_heap_trim(env, "root retirement");
        }
        Some(())
    })();
}

fn same_render_owner(
    root: u64,
    proxy: u64,
    mut current: impl Iterator<Item = (u64, u64)>,
) -> bool {
    root != 0 && proxy != 0 && current.any(|owner| owner == (root, proxy))
}

fn request_art_gc_and_heap_trim(env: &JniEnv, reason: &str) {
    // ART's asynchronous heap tasks collect retired Java roots and their
    // native HWUI owners, then return free heap pages. This is also requested
    // when process PSS crosses the configured threshold; neither call blocks
    // the UI thread for a full GC or a synchronous heap trim.
    let result = (|| -> Option<()> {
        let runtime_class = env.find_class("dalvik/system/VMRuntime")?;
        let get_runtime =
            env.static_method_id(runtime_class, "getRuntime", "()Ldalvik/system/VMRuntime;")?;
        let runtime = env.call_static_object(runtime_class, get_runtime, &[])?;
        let request_gc = env.method_id(runtime_class, "requestConcurrentGC", "()V")?;
        let request_trim = env.method_id(runtime_class, "requestHeapTrim", "()V")?;
        env.call_void(runtime, request_gc, &[]);
        env.call_void(runtime, request_trim, &[]);
        Some(())
    })();
    if result.is_some() && env.exception_check() {
        println!("apphost: requested ART GC and heap trim after {reason}");
    } else {
        env.exception_clear();
        eprintln!("apphost: ART heap trim request failed after {reason}");
    }
}
/// give it a valid surface and a frame, and schedule its first traversal.
/// Activities get this on resume; dialogs and popups added later get it from
/// [`attach_new_windows`].
fn surface_window(env: &JniEnv, root_class: JClass, root: JObject, index: usize) {
    let Some(schedule) = env.method_id(root_class, "scheduleTraversals", "()V") else {
        return;
    };
    // Never make another, stopped Activity visible while resuming this one.
    // `isViewVisible()` is false while `mAppVisible` is false, and
    // `performTraversals` then skips `performDraw` entirely. On a device the
    // window manager flips this; here the field is set directly.
    if let Some(f) = env.field_id(root_class, "mAppVisible", "Z") {
        env.set_boolean_field(root, f, true);
    }
    // `isViewVisible()` also needs the root view to be VISIBLE.
    if let Some(view_field) = env.field_id(root_class, "mView", "Landroid/view/View;") {
        let view = env.object_field(root, view_field);
        if !view.is_null() {
            if let Some(view_class) = env.find_class("android/view/View") {
                if let Some(get_vis) = env.method_id(view_class, "getVisibility", "()I") {
                    let vis = env.call_int(view, get_vis, &[]).unwrap_or(-1);
                    println!("apphost: root {index} mView.getVisibility() = {vis} (0 = VISIBLE)");
                }
            }
        }
    }
    // `performDraw` also requires a valid surface. The SurfaceControl we
    // hand back from `relayout` does not survive `SurfaceControl.readFromParcel`
    // (the parcel layout is version specific), so build one through the
    // framework's own builder - that path goes through
    // `SurfaceComposerClient.createSurface`, which the broker answers - and
    // copy it into `mSurface`.
    if let Some(sc_field) = env.field_id(
        root_class,
        "mSurfaceControl",
        "Landroid/view/SurfaceControl;",
    ) {
        let sc = env.object_field(root, sc_field);
        let valid = if sc.is_null() {
            false
        } else {
            env.find_class("android/view/SurfaceControl")
                .and_then(|c| env.method_id(c, "isValid", "()Z"))
                .and_then(|m| env.call_boolean(sc, m, &[]))
                .unwrap_or(false)
        };
        println!("apphost: root {index} mSurfaceControl.isValid() = {valid}");
        if !valid {
            if let Some(built) = build_surface_control(env) {
                // `relayoutWindow` ends with
                // `if (mSurfaceControl.isValid()) { ... } else { destroySurface(); }`,
                // so fixing only `mSurface` is not enough: the next traversal
                // releases it again. The control has to be valid too.
                if let Some(sc_field) = env.field_id(
                    root_class,
                    "mSurfaceControl",
                    "Landroid/view/SurfaceControl;",
                ) {
                    env.set_object_field(root, sc_field, built);
                    println!("apphost: root {index} mSurfaceControl := built");
                }
                // Android 17 removed `ViewRootImpl.mForceDisableBLAST`: BLAST is
                // the only render path. There is no legacy fallback to select.
                if std::env::var_os("PENGUDROID_BLAST").is_some() {
                    println!("apphost: root {index} BLAST is always enabled on Android 17");
                }
                if let Some(surface_field) =
                    env.field_id(root_class, "mSurface", "Landroid/view/Surface;")
                {
                    let surface = env.object_field(root, surface_field);
                    if !surface.is_null() {
                        if let Some(surface_class) = env.find_class("android/view/Surface") {
                            if let Some(copy_from) = env.method_id(
                                surface_class,
                                "copyFrom",
                                "(Landroid/view/SurfaceControl;)V",
                            ) {
                                if env.call_void(surface, copy_from, &[JValue { l: built }]) {
                                    println!("apphost: root {index} mSurface.copyFrom(built) done");
                                    if let Some(is_valid) =
                                        env.method_id(surface_class, "isValid", "()Z")
                                    {
                                        let ok = env.call_boolean(surface, is_valid, &[]);
                                        println!(
                                            "apphost: root {index} mSurface.isValid() = {ok:?}"
                                        );
                                    }
                                } else {
                                    eprintln!("apphost: root {index} mSurface.copyFrom threw");
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // A relayout reply without WindowManager visibility state can leave the
    // root GONE even after its window and app are visible. In that state the
    // first traversal never completes and mFirst/drawingTime never change.
    if let Some(field) = env.field_id(root_class, "mViewVisibility", "I") {
        env.set_int_field(root, field, 0);
    }
    // A window added without WindowManager can also retain GONE in AttachInfo
    // even after its View and app are visible; performTraversals then never
    // reaches HWUI and no EGL surface is created at all.
    if let Some(attach_field) =
        env.field_id(root_class, "mAttachInfo", "Landroid/view/View$AttachInfo;")
    {
        let attach = env.object_field(root, attach_field);
        if !attach.is_null() {
            if let Some(attach_class) = env.find_class("android/view/View$AttachInfo") {
                if let Some(field) = env.field_id(attach_class, "mWindowVisibility", "I") {
                    env.set_int_field(attach, field, 0);
                }
            }
        }
    }
    // This root may already have attempted its first traversal while it had no
    // Surface. Recreate the first-traversal contract so ThreadedRenderer is
    // initialized instead of remaining disabled with mFirst=false.
    if let Some(field) = env.field_id(root_class, "mFirst", "Z") {
        env.set_boolean_field(root, field, true);
    }
    if let Some(field) = env.field_id(root_class, "mFullRedrawNeeded", "Z") {
        env.set_boolean_field(root, field, true);
    }
    // There is no WindowManager to complete the sync transaction started by
    // reportNextDraw. Mark this launch's sequence IDs as already reported so
    // performDraw does not wait forever on mWindowDrawCountDown.
    for (last, current) in [("mLastSeqId", "mSeqId"), ("mLastSyncSeqId", "mSyncSeqId")] {
        if let (Some(last_field), Some(current_field)) = (
            env.field_id(root_class, last, "I"),
            env.field_id(root_class, current, "I"),
        ) {
            let value = env.int_field(root, current_field);
            env.set_int_field(root, last_field, value);
        }
    }
    if let Some(field) = env.field_id(root_class, "mReportNextDraw", "Z") {
        env.set_boolean_field(root, field, false);
    }
    if std::env::var_os("PENGUDROID_QT_HOST").is_some() {
        let _ = (|| -> Option<()> {
            let _frame = env.local_frame(16)?;
            let params_class = env.find_class("android/view/WindowManager$LayoutParams")?;
            let params = env.object_field(root, env.field_id(
                root_class, "mWindowAttributes", "Landroid/view/WindowManager$LayoutParams;",
            )?);
            if params.is_null() {
                return None;
            }
            let attr = |name| -> Option<i32> {
                Some(env.int_field(params, env.field_id(params_class, name, "I")?))
            };
            let window_type = attr("type")?;
            if window_type > 1 {
                println!(
                    "apphost: popup root {index} type={window_type} flags={:#x} gravity={:#x} requested={}x{} at {},{}",
                    attr("flags")?, attr("gravity")?, attr("width")?, attr("height")?,
                    attr("x")?, attr("y")?,
                );
            }
            Some(())
        })();
    }
    force_window_frame(env, root, surface_w(), surface_h());
    dump_draw_state(env, root, index as usize);
    schedule_roots_dump(env);
    // `performTraversals` must run inside a Choreographer frame callback:
    // calling it directly makes `Choreographer.getFrameTimeNanos()` throw
    // "must only be called as part of a callback while a frame is in
    // progress". `scheduleTraversals()` posts the framework's own
    // TraversalRunnable, which is the correct entry point.
    if env.call_void(root, schedule, &[]) {
        println!("apphost: scheduleTraversals() done for root {index}");
    } else {
        eprintln!("apphost: scheduleTraversals threw for root {index}");
    }
    if std::env::var_os("PENGUDROID_FORCE_TRAVERSAL").is_some_and(|value| value != "0") {
        if std::env::var_os("PENGUDROID_TRACE_DRAW").is_some() {
            if let Some(vm) = env.get_java_vm() {
                let vm = vm as usize;
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    if let Some(env) = attach_current_thread(vm as *mut c_void) {
                        dump_main_java_stack(&env);
                    }
                });
            }
        }
        if let Some(do_traversal) = env.method_id(root_class, "doTraversal", "(J)V") {
            let _span = crate::launcher::startup_span("window.forced_traversal");
            println!("apphost: calling doTraversal for root {index}");
            if env.call_void(root, do_traversal, &[JValue { j: 0 }]) {
                println!("apphost: doTraversal returned for root {index}");
            } else {
                eprintln!("apphost: doTraversal threw for root {index}");
            }
        }
    }
}

/// Build a `SurfaceControl` through the framework's own builder.
///
/// `SurfaceControl.Builder.build()` calls
/// `SurfaceComposerClient.createSurface`, which the broker answers with a real
/// handle, so the resulting object is valid even though the one we hand back
/// from `relayout` is not.
fn build_surface_control(env: &JniEnv) -> Option<JObject> {
    let builder_class = env.find_class("android/view/SurfaceControl$Builder")?;
    let ctor = env.method_id(builder_class, "<init>", "()V")?;
    let builder = env.new_object(builder_class, ctor, &[])?;
    let name = env.new_string("pengudroid");
    if let Some(set_name) = env.method_id(
        builder_class,
        "setName",
        "(Ljava/lang/String;)Landroid/view/SurfaceControl$Builder;",
    ) {
        env.call_object(builder, set_name, &[JValue { l: name }]);
    }
    if let Some(set_size) = env.method_id(
        builder_class,
        "setBufferSize",
        "(II)Landroid/view/SurfaceControl$Builder;",
    ) {
        env.call_object(
            builder,
            set_size,
            &[JValue { i: surface_w() }, JValue { i: surface_h() }],
        );
    }
    let build = env.method_id(builder_class, "build", "()Landroid/view/SurfaceControl;")?;
    let sc = env.call_object(builder, build, &[])?;
    if sc.is_null() {
        eprintln!("apphost: SurfaceControl.Builder.build returned null");
        return None;
    }
    println!("apphost: built a SurfaceControl via SurfaceControl.Builder");
    Some(sc)
}

/// Run the ON_START lifecycle step (`Activity.onStart`) for a record.
///
/// `handleLaunchActivity` only runs `onCreate` and `handleResumeActivity` runs
/// `onResume`; on a device `TransactionExecutor.performLifecycleSequence`
/// steps through `handleStartActivity` in between. Apps such as SDLActivity
/// gate their native main thread on `onStart` (it flips `mIsResumedCalled`,
/// which `handleNativeState` requires before starting `SDLThread`), so a launch
/// that skips the START step never runs their native code. `Activity.performResume`
/// only restarts a stopped record, so it does not cover a fresh launch.
fn start_activity(env: &JniEnv, thread_class: JClass, thread: JObject, record: JObject) -> bool {
    let Some(handle) = env.method_id(
        thread_class,
        "handleStartActivity",
        "(Landroid/app/ActivityThread$ActivityClientRecord;Landroid/app/servertransaction/PendingTransactionActions;Landroid/app/ActivityOptions$SceneTransitionInfo;)V",
    ) else {
        eprintln!("apphost: Android 17 ActivityThread.handleStartActivity contract missing");
        return false;
    };
    let Some((_, pending)) = new_instance(
        env,
        "android/app/servertransaction/PendingTransactionActions",
    ) else {
        return false;
    };
    let ok = env.call_void(
        thread,
        handle,
        &[
            JValue { l: record },
            JValue { l: pending },
            JValue {
                l: std::ptr::null_mut(),
            },
        ],
    );
    if !ok {
        eprintln!("apphost: handleStartActivity threw");
    }
    ok
}

/// Drive `onResume` and the window attach.
///
/// `handleLaunchActivity` only runs `onCreate`; on a device `TransactionExecutor`
/// follows it with `handleResumeActivity`, which calls `onResume` and then
/// `WindowManager.addView` — the first step into the window/SurfaceFlinger path.
fn resume_activity(env: &JniEnv, thread_class: JClass, thread: JObject, record: JObject) -> bool {
    let Some(handle) = env.method_id(
        thread_class,
        "handleResumeActivity",
        "(Landroid/app/ActivityThread$ActivityClientRecord;ZZZLjava/lang/String;)V",
    ) else {
        eprintln!("apphost: ActivityThread.handleResumeActivity not found");
        return false;
    };
    let reason = env.new_string("pengudroid");
    println!("apphost: calling handleResumeActivity");
    // Like ResumeActivityItem, we target RESUMED, not an intermediate
    // lifecycle step. ActivityThread must clear hideForNow and the previous
    // startActivityForResult's mStartedActivity *before* delivering results.
    // Otherwise the caller may never receive a window when its child finishes.
    let ok = env.call_void(
        thread,
        handle,
        &[
            JValue { l: record },
            JValue { z: 1 }, // finalStateRequest
            JValue { z: 0 }, // isForward
            JValue { z: 0 }, // shouldSendCompatFakeFocus
            JValue { l: reason },
        ],
    );
    if ok {
        println!("apphost: handleResumeActivity returned");
    } else {
        eprintln!("apphost: handleResumeActivity threw");
    }
    ok
}

enum ApkLoaderParent<'a> {
    System { factory: Option<&'a str> },
    Boot,
}

/// LoadedApk normally performs these steps when it constructs the default
/// loader. We supply that loader ourselves, so preserve the framework's
/// factory selection, fallback and ApplicationInfo copy semantics as well.
fn install_component_factory(
    env: &JniEnv,
    apk_class: JClass,
    apk: JObject,
    default_loader: JObject,
) -> Option<JObject> {
    let info = env.object_field(
        apk,
        env.field_id(apk_class, "mApplicationInfo", "Landroid/content/pm/ApplicationInfo;")?,
    );
    if info.is_null() {
        return None;
    }
    let create = env.method_id(
        apk_class,
        "createAppFactory",
        "(Landroid/content/pm/ApplicationInfo;Ljava/lang/ClassLoader;)Landroid/app/AppComponentFactory;",
    )?;
    let factory = env.call_object(apk, create, &[JValue { l: info }, JValue { l: default_loader }])?;
    if factory.is_null() {
        return None;
    }
    let field = env.field_id(apk_class, "mAppComponentFactory", "Landroid/app/AppComponentFactory;")?;
    env.set_object_field(apk, field, factory);
    let info_class = env.find_class("android/content/pm/ApplicationInfo")?;
    let copy = env.method_id(info_class, "<init>", "(Landroid/content/pm/ApplicationInfo;)V")?;
    let snapshot = env.new_object(info_class, copy, &[JValue { l: info }])?;
    let factory_class = env.find_class("android/app/AppComponentFactory")?;
    let instantiate = env.method_id(
        factory_class,
        "instantiateClassLoader",
        "(Ljava/lang/ClassLoader;Landroid/content/pm/ApplicationInfo;)Ljava/lang/ClassLoader;",
    )?;
    let loader = env.call_object(
        factory,
        instantiate,
        &[JValue { l: default_loader }, JValue { l: snapshot }],
    )?;
    if loader.is_null() {
        return None;
    }
    println!(
        "apphost: AppComponentFactory={} class loader={}",
        class_name_of(env, factory).unwrap_or_default(),
        class_name_of(env, loader).unwrap_or_default(),
    );
    Some(loader)
}

/// Point the app's `LoadedApk` at a class loader that actually has the APK.
///
/// The loader the framework builds here comes out with an empty dex path
/// (`DexPathList[[]]`), so the APK's own classes are unreachable and no
/// Activity can be instantiated. `LoadedApk.getClassLoader()` returns
/// `mClassLoader` when it is non-null, so installing one built from the APK is
/// enough for `performLaunchActivity`.
fn install_class_loader_on(
    env: &JniEnv,
    loaded_apk: JObject,
    apk: &Path,
    native_lib_dir: &Path,
    package: &str,
    version_name: Option<&str>,
    unpacked_dex: Option<&str>,
    parent: ApkLoaderParent<'_>,
) -> bool {
    let _span = crate::launcher::startup_span("android.install_class_loader");
    if loaded_apk.is_null() {
        return false;
    }
    let Some(apk_class) = env.find_class("android/app/LoadedApk") else {
        return false;
    };

    let original_class_path = match crate::psb_compat::class_path(apk, package, version_name) {
        Ok(Some(path)) => path,
        Ok(None) => apk.display().to_string(),
        Err(error) => {
            eprintln!("apphost: {error}");
            return false;
        }
    };
    if matches!(parent, ApkLoaderParent::System { .. })
        && std::env::var("PENGUDROID_APK_CLASSPATH").as_deref() == Ok("1")
        && original_class_path == apk.display().to_string()
    {
        // For an unmodified APK class path let LoadedApk use ApplicationLoaders
        // and register the namespace with libnativeloader. A manually constructed
        // PathClassLoader gets a late, anonymous namespace with no APK location.
        // Do not retry on failure: the factory may already have run app code.
        let Some(loader) = env.method_id(apk_class, "getClassLoader", "()Ljava/lang/ClassLoader;")
            .and_then(|get| env.call_object(loaded_apk, get, &[]))
            .filter(|loader| !loader.is_null())
        else {
            eprintln!("apphost: framework APK class loader creation failed");
            return false;
        };
        let factory = env.method_id_quiet(
            apk_class,
            "getAppFactory",
            "()Landroid/app/AppComponentFactory;",
        ).and_then(|get| env.call_object(loaded_apk, get, &[]));
        println!(
            "apphost: framework APK class loader={} AppComponentFactory={}",
            class_name_of(env, loader).unwrap_or_default(),
            factory.and_then(|f| class_name_of(env, f)).unwrap_or_default(),
        );
        return true;
    }

    let Some(pcl_class) = env.find_class("dalvik/system/PathClassLoader") else {
        eprintln!("apphost: PathClassLoader not found");
        return false;
    };
    let Some(ctor) = env.method_id(
        pcl_class,
        "<init>",
        "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/ClassLoader;)V",
    ) else {
        eprintln!("apphost: PathClassLoader(String, String, ClassLoader) missing");
        return false;
    };
    let Some(cl_class) = env.find_class("java/lang/ClassLoader") else {
        return false;
    };
    let Some(get_system) = env.static_method_id(
        cl_class,
        "getSystemClassLoader",
        "()Ljava/lang/ClassLoader;",
    ) else {
        return false;
    };
    let Some(system) = env.call_static_object(cl_class, get_system, &[]) else {
        return false;
    };
    let (parent, factory) = match parent {
        ApkLoaderParent::System { factory } => (system, factory),
        ApkLoaderParent::Boot => {
            // WebView must resolve Chromium classes from its own provider,
            // even if the system loader has a guest or diagnostic class path.
            let Some(get_parent) = env.method_id(cl_class, "getParent", "()Ljava/lang/ClassLoader;")
            else {
                return false;
            };
            let Some(boot) = env.call_object(system, get_parent, &[]) else {
                return false;
            };
            (boot, None)
        }
    };
    let class_path = if let Some(dex_path) = unpacked_dex {
        let original = apk.display().to_string();
        let suffix = format!(":{original}");
        if original_class_path == original {
            dex_path.to_string()
        } else if let Some(overlay) = original_class_path.strip_suffix(&suffix) {
            // Keep an explicitly requested in-memory compatibility overlay
            // ahead of the unpacked original classes.
            format!("{overlay}:{dex_path}")
        } else {
            original_class_path.clone()
        }
    } else {
        original_class_path.clone()
    };
    let path = env.new_string(&class_path);
    // The library search path matters: `System.loadLibrary` resolves through
    // the class loader's native library directories, and the two-argument
    // constructor leaves them at the system defaults, so the app's own
    // `lib/<abi>/*.so` would never be found.
    let lib_path = env.new_string(&native_lib_dir.display().to_string());
    let Some(loader) = env.new_object(
        pcl_class,
        ctor,
        &[
            JValue { l: path },
            JValue { l: lib_path },
            JValue { l: parent },
        ],
    ) else {
        eprintln!("apphost: PathClassLoader construction threw");
        return false;
    };
    let Some(default) = env.field_id(apk_class, "mDefaultClassLoader", "Ljava/lang/ClassLoader;") else {
        return false;
    };
    let Some(active) = env.field_id(apk_class, "mClassLoader", "Ljava/lang/ClassLoader;") else {
        return false;
    };
    env.set_object_field(loaded_apk, default, loader);
    let app_loader = if let Some(name) = factory {
        let Some(app_loader) = install_component_factory(env, apk_class, loaded_apk, loader) else {
            eprintln!("apphost: cannot initialize AppComponentFactory {name}");
            return false;
        };
        app_loader
    } else {
        loader
    };
    env.set_object_field(loaded_apk, active, app_loader);
    // LoadedApk computes the class-loader namespace from mLibDir during
    // application binding. The hosted framework created this object before
    // we install the APK's PathClassLoader, so keep its native-library
    // directory in sync or isolated `System.loadLibrary` cannot see the
    // extracted guest libraries.
    if let Some(id) = env.field_id(apk_class, "mLibDir", "Ljava/lang/String;") {
        let lib_dir = env.new_string(&native_lib_dir.display().to_string());
        env.set_object_field(loaded_apk, id, lib_dir);
    } else {
        eprintln!("apphost: LoadedApk.mLibDir not found");
    }
    if unpacked_dex.is_some() {
        println!(
            "apphost: installed a PathClassLoader for unpacked DEX; resources and signatures use {}",
            apk.display()
        );
    } else {
        println!("apphost: installed a PathClassLoader for {}", apk.display());
    }
    true
}

/// Read `LoadedApk.mIncludeCode` for the bind's package info and for a fresh
/// `getPackageInfoNoCheck` call.
///
/// The bind's instance reports `false`, which makes the class loader come out
/// with an empty dex path. Comparing it against a direct call separates "the
/// bind asks for a code-less package info" from "this build maps the
/// constructor's boolean arguments differently".
fn report_include_code(
    env: &JniEnv,
    thread: JObject,
    app_info: JObject,
    compat: JObject,
    data: JObject,
) {
    let Some(apk_class) = env.find_class("android/app/LoadedApk") else {
        return;
    };
    let Some(field) = env.field_id(apk_class, "mIncludeCode", "Z") else {
        eprintln!("apphost: LoadedApk.mIncludeCode not found");
        return;
    };
    let register_field = env.field_id(apk_class, "mRegisterPackage", "Z");
    let security_field = env.field_id(apk_class, "mSecurityViolation", "Z");
    let get_bool: unsafe extern "C" fn(*mut c_void, JObject, JFieldId) -> u8 = unsafe {
        let table = *(env.0 as *const *const *const c_void);
        std::mem::transmute(*table.add(96)) // GetBooleanField
    };

    let Some(bind_class) = env.find_class("android/app/ActivityThread$AppBindData") else {
        return;
    };
    if let Some(info_field) = env.field_id(bind_class, "info", "Landroid/app/LoadedApk;") {
        let apk = env.object_field(data, info_field);
        if !apk.is_null() {
            println!("apphost: bind's LoadedApk.mIncludeCode = {}", unsafe {
                get_bool(env.0, apk, field)
            });
        }
    }

    let Some(thread_class) = env.find_class("android/app/ActivityThread") else {
        return;
    };
    let Some(get_info) = env.method_id(
        thread_class,
        "getPackageInfoNoCheck",
        "(Landroid/content/pm/ApplicationInfo;Landroid/content/res/CompatibilityInfo;)Landroid/app/LoadedApk;",
    ) else {
        eprintln!("apphost: 2-arg getPackageInfoNoCheck not found");
        return;
    };
    match env.call_object(
        thread,
        get_info,
        &[JValue { l: app_info }, JValue { l: compat }],
    ) {
        Some(apk) if !apk.is_null() => {
            println!(
                "apphost: fresh getPackageInfoNoCheck.mIncludeCode = {}",
                unsafe { get_bool(env.0, apk, field) }
            );
            if let Some(id) = register_field {
                println!("apphost: fresh mRegisterPackage = {}", unsafe {
                    get_bool(env.0, apk, id)
                });
            }
            if let Some(id) = security_field {
                println!("apphost: fresh mSecurityViolation = {}", unsafe {
                    get_bool(env.0, apk, id)
                });
            }
        }
        Some(_) => eprintln!("apphost: getPackageInfoNoCheck returned null"),
        None => eprintln!("apphost: getPackageInfoNoCheck threw"),
    }
}

/// Resolve a class through the app's own `LoadedApk` class loader.
///
/// This is the loader `Instrumentation.newActivity` will use, so it is the
/// first thing a launch needs: if the APK's dex is not on its path, no Activity
/// can be instantiated no matter what the binder side does.
fn probe_app_class(env: &JniEnv, data: JObject, name: &str) {
    let Some(bind_class) = env.find_class("android/app/ActivityThread$AppBindData") else {
        return;
    };
    let Some(field) = env.field_id(bind_class, "info", "Landroid/app/LoadedApk;") else {
        eprintln!("apphost: AppBindData.info not found");
        return;
    };
    let loaded_apk = env.object_field(data, field);
    if loaded_apk.is_null() {
        eprintln!("apphost: AppBindData.info is null after the bind");
        return;
    }
    let Some(apk_class) = env.find_class("android/app/LoadedApk") else {
        return;
    };
    // Report what the loader was built from: an empty dex path means
    // `sourceDir` was null when `createOrUpdateClassLoaderLocked` ran.
    if let Some(id) = env.field_id(apk_class, "mIncludeCode", "Z") {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JFieldId) -> u8 = unsafe {
            let table = *(env.0 as *const *const *const c_void);
            std::mem::transmute(*table.add(96)) // GetBooleanField
        };
        println!("apphost: LoadedApk.mIncludeCode = {}", unsafe {
            f(env.0, loaded_apk, id)
        });
    }
    if let Some(id) = env.field_id(
        apk_class,
        "mApplicationInfo",
        "Landroid/content/pm/ApplicationInfo;",
    ) {
        let ai = env.object_field(loaded_apk, id);
        if !ai.is_null() {
            if let Some(sid) = env.field_id(
                env.find_class("android/content/pm/ApplicationInfo")
                    .unwrap_or(std::ptr::null_mut()),
                "sourceDir",
                "Ljava/lang/String;",
            ) {
                let s = env.object_field(ai, sid);
                println!(
                    "apphost: LoadedApk.mApplicationInfo.sourceDir = {:?}",
                    env.get_string(s)
                );
            }
        }
    }
    let Some(get_loader) = env.method_id(apk_class, "getClassLoader", "()Ljava/lang/ClassLoader;")
    else {
        eprintln!("apphost: LoadedApk.getClassLoader missing");
        return;
    };
    let Some(loader) = env.call_object(loaded_apk, get_loader, &[]) else {
        eprintln!("apphost: LoadedApk.getClassLoader threw");
        return;
    };
    if loader.is_null() {
        eprintln!("apphost: LoadedApk.getClassLoader returned null");
        return;
    }
    if let Some(base) = env.find_class("dalvik/system/BaseDexClassLoader") {
        if let Some(get_ld) = env.method_id(base, "getLdLibraryPath", "()Ljava/lang/String;") {
            if let Some(ld) = env
                .call_object(loader, get_ld, &[])
                .and_then(|s| env.get_string(s))
            {
                println!("apphost: app class loader getLdLibraryPath = {ld}");
            }
        }
    }
    let Some(loader_class) = env.find_class("java/lang/ClassLoader") else {
        return;
    };
    let Some(load) = env.method_id(
        loader_class,
        "loadClass",
        "(Ljava/lang/String;)Ljava/lang/Class;",
    ) else {
        return;
    };
    let arg = env.new_string(name);
    match env.call_object(loader, load, &[JValue { l: arg }]) {
        Some(cls) if cls.is_null() => {
            eprintln!("apphost: app class loader returned null for {name}")
        }
        Some(_) => println!("apphost: app class loader resolved {name}"),
        None => {
            eprintln!("apphost: app class loader could not load {name}");
            env.describe_exception();
        }
    }
}

/// Check settings reply types through real BinderProxy and framework Parcel.
pub fn probe_settings(env: &JniEnv) -> bool {
    let run = || -> Option<()> {
        install_service_manager_abi(env)?;
        let _frame = env.local_frame(64)?;
        // The standalone probe has no app data directory.
        let android_id = android_id::generate().ok()?;
        install_settings_replies(env, &android_id);
        let (_, empty) = new_instance(env, "android/os/Bundle")?;
        install_reply(
            &marshal_object(env, empty, "android/os/Bundle")?,
            "__pengudroid_binder_set_empty_bundle",
        );
        let sm = env.find_class("android/os/ServiceManager")?;
        let get =
            env.static_method_id(sm, "getService", "(Ljava/lang/String;)Landroid/os/IBinder;")?;
        let binder = env.call_static_object(
            sm,
            get,
            &[JValue {
                l: env.new_string("settings_provider"),
            }],
        )?;
        if binder.is_null() {
            return None;
        }
        let binder_class = env.find_class("android/os/IBinder")?;
        let transact = env.method_id(
            binder_class,
            "transact",
            "(ILandroid/os/Parcel;Landroid/os/Parcel;I)Z",
        )?;
        let parcel_class = env.find_class("android/os/Parcel")?;
        let obtain = env.static_method_id(parcel_class, "obtain", "()Landroid/os/Parcel;")?;
        let write = env.method_id(parcel_class, "writeString", "(Ljava/lang/String;)V")?;
        let exception = env.method_id(parcel_class, "readException", "()V")?;
        let read = env.method_id(parcel_class, "readBundle", "()Landroid/os/Bundle;")?;
        let recycle = env.method_id(parcel_class, "recycle", "()V")?;
        let bundle_class = env.find_class("android/os/Bundle")?;
        let string = env.method_id(
            bundle_class,
            "getString",
            "(Ljava/lang/String;)Ljava/lang/String;",
        )?;
        for (method, key, expected) in [
            ("GET_secure", "android_id", Some(android_id.as_str())),
            ("GET_system", "pengudroid_missing_setting", None),
            ("GET_secure", "prefix_android_id_suffix", None),
            ("LIST_config", "android_id", None),
        ] {
            let request = env.call_static_object(parcel_class, obtain, &[])?;
            let reply = env.call_static_object(parcel_class, obtain, &[])?;
            // The hosted provider selects the method/key in this parcel; the
            // complete IContentProvider request argument parser is separate work.
            if !env.call_void(
                request,
                write,
                &[JValue {
                    l: env.new_string(method),
                }],
            ) || !env.call_void(
                request,
                write,
                &[JValue {
                    l: env.new_string(key),
                }],
            ) {
                return None;
            }
            if env.call_boolean(
                binder,
                transact,
                &[
                    JValue { i: 21 },
                    JValue { l: request },
                    JValue { l: reply },
                    JValue { i: 0 },
                ],
            )? != true
                || !env.call_void(reply, exception, &[])
            {
                return None;
            }
            let bundle = env.call_object(reply, read, &[])?;
            if method == "LIST_config" {
                if !bundle.is_null() {
                    return None;
                }
            } else {
                if bundle.is_null() {
                    return None;
                }
                let value = env.call_object(
                    bundle,
                    string,
                    &[JValue {
                        l: env.new_string("value"),
                    }],
                )?;
                let actual = if value.is_null() {
                    None
                } else {
                    Some(env.get_string(value)?)
                };
                if actual.as_deref() != expected {
                    return None;
                }
            }
            env.call_void(request, recycle, &[]);
            env.call_void(reply, recycle, &[]);
        }
        println!("settings: Binder/Parcel scalar value, missing key and unsupported list passed");
        Some(())
    };
    if run().is_some() {
        true
    } else {
        env.describe_exception();
        false
    }
}

fn install_application_transactions(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(16)?;
    let mut codes = [0u32; 5];
    for (index, (class, field)) in [
        (
            "android/app/IActivityTaskManager$Stub",
            "TRANSACTION_getActivityClientController",
        ),
        (
            "android/app/IActivityManager$Stub",
            "TRANSACTION_getContentProvider",
        ),
        (
            "android/app/IActivityManager$Stub",
            "TRANSACTION_startService",
        ),
        (
            "android/app/IActivityManager$Stub",
            "TRANSACTION_bindService",
        ),
        (
            "android/app/IActivityManager$Stub",
            "TRANSACTION_bindServiceInstance",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let class = env.find_class(class)?;
        let field = env.static_field_id(class, field, "I")?;
        codes[index] = u32::try_from(env.static_int_field(class, field)).ok()?;
    }
    let setter = shim_symbol("__pengudroid_binder_set_application_transactions")?;
    let setter: unsafe extern "C" fn(u32, u32, u32, u32, u32) -> bool =
        unsafe { std::mem::transmute(setter) };
    if !unsafe { setter(codes[0], codes[1], codes[2], codes[3], codes[4]) } {
        return None;
    }

    // Activity transitions are resolved from the loaded API-37 Stubs too. Both
    // `startActivity` entry points exist: `Context.startActivity` uses the task
    // manager, older helpers the activity manager. `finishActivity` is only on
    // the activity manager.
    let mut lifecycle = [0u32; 4];
    for (out, (class, field)) in lifecycle.iter_mut().zip([
        (
            "android/app/IActivityTaskManager$Stub",
            "TRANSACTION_startActivity",
        ),
        (
            "android/app/IActivityManager$Stub",
            "TRANSACTION_startActivity",
        ),
        (
            "android/app/IActivityManager$Stub",
            "TRANSACTION_finishActivity",
        ),
        (
            "android/app/IActivityClientController$Stub",
            "TRANSACTION_finishActivity",
        ),
    ]) {
        let class = env.find_class(class)?;
        let field = env.static_field_id(class, field, "I")?;
        *out = u32::try_from(env.static_int_field(class, field)).ok()?;
    }
    let setter = shim_symbol("__pengudroid_binder_set_activity_lifecycle_transactions")?;
    let setter: unsafe extern "C" fn(u32, u32, u32, u32) -> bool =
        unsafe { std::mem::transmute(setter) };
    if !unsafe { setter(lifecycle[0], lifecycle[1], lifecycle[2], lifecycle[3]) } {
        return None;
    }
    if let Some(setter) = shim_symbol("__pengudroid_binder_set_activity_back_transactions") {
        let code = |class, field| {
            let stub = env.find_class(class)?;
            u32::try_from(env.static_int_field(stub, env.static_field_id(stub, field, "I")?)).ok()
        };
        let on_back = code("android/app/IActivityClientController$Stub", "TRANSACTION_onBackPressed")?;
        let finish = code("android/app/IRequestFinishCallback$Stub", "TRANSACTION_requestFinish")?;
        let setter: unsafe extern "C" fn(u32, u32) -> bool = unsafe { std::mem::transmute(setter) };
        if !unsafe { setter(on_back, finish) } {
            return None;
        }
    }
    let activity_manager = env.find_class("android/app/ActivityManager")?;
    let mut results = [0i32; 4];
    for (out, field) in results.iter_mut().zip([
        "START_SUCCESS",
        "START_INTENT_NOT_RESOLVED",
        "START_CLASS_NOT_FOUND",
        "START_CANCELED",
    ]) {
        *out = env.static_int_field(
            activity_manager,
            env.static_field_id(activity_manager, field, "I")?,
        );
    }
    let setter = shim_symbol("__pengudroid_binder_set_activity_start_results")?;
    let setter: unsafe extern "C" fn(*const i32, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    if !unsafe { setter(results.as_ptr(), results.len()) } {
        return None;
    }
    println!(
        "binder: framework application transaction codes = {codes:?}, activity lifecycle = {lifecycle:?}"
    );
    // Optional: an app without a FileProvider never asks.
    let resolve = env
        .find_class("android/content/pm/IPackageManager$Stub")
        .and_then(|class| {
            let field = env.static_field_id(class, "TRANSACTION_resolveContentProvider", "I")?;
            u32::try_from(env.static_int_field(class, field)).ok()
        });
    match (
        resolve,
        shim_symbol("__pengudroid_binder_set_package_transactions"),
    ) {
        (Some(code), Some(setter)) => {
            let setter: unsafe extern "C" fn(u32) -> bool = unsafe { std::mem::transmute(setter) };
            if unsafe { setter(code) } {
                println!("binder: resolveContentProvider = {code}");
            }
        }
        _ => {
            env.exception_check();
            eprintln!("binder: resolveContentProvider code unavailable");
        }
    }
    // `ActivityThread` asks for the packages of its uid before it enables
    // HWUI's shader disk cache; the answer is the hosted package.
    let packages = env
        .find_class("android/content/pm/IPackageManager$Stub")
        .and_then(|class| {
            let field = env.static_field_id(class, "TRANSACTION_getPackagesForUid", "I")?;
            u32::try_from(env.static_int_field(class, field)).ok()
        });
    match (
        packages,
        shim_symbol("__pengudroid_binder_set_packages_for_uid_transaction"),
    ) {
        (Some(code), Some(setter)) => {
            let setter: unsafe extern "C" fn(u32) -> bool = unsafe { std::mem::transmute(setter) };
            if unsafe { setter(code) } {
                println!("binder: getPackagesForUid = {code}");
            }
        }
        _ => {
            env.exception_check();
            eprintln!("binder: getPackagesForUid code unavailable");
        }
    }
    Some(())
}

/// Tell the broker which package it is hosting, so `startActivity` can reject a
/// component another app would have to resolve.
fn install_hosted_package(env: &JniEnv, package: &str) -> Option<()> {
    let _frame = env.local_frame(4)?;
    let setter = shim_symbol("__pengudroid_binder_set_hosted_package")?;
    let setter: unsafe extern "C" fn(*const u8, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    if !unsafe { setter(package.as_ptr(), package.len()) } {
        return None;
    }
    println!("binder: hosted package = {package}");
    Some(())
}

fn install_hosted_uid(uid: i32) {
    if let (Ok(uid), Some(symbol)) = (u32::try_from(uid), shim_symbol("__pengudroid_binder_set_hosted_uid")) {
        let set_uid: unsafe extern "C" fn(u32) = unsafe { std::mem::transmute(symbol) };
        unsafe { set_uid(uid) };
    }
}

fn install_hosted_activities<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<()> {
    let bytes = names
        .into_iter()
        .collect::<Vec<_>>()
        .join("\0")
        .into_bytes();
    let setter = shim_symbol("__pengudroid_binder_set_hosted_activities")?;
    let setter: unsafe extern "C" fn(*const u8, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    unsafe { setter(bytes.as_ptr(), bytes.len()) }.then_some(())
}

/// API 37 exposes both binder and Service-union methods. All four contracts
/// must exist on the loaded Stub; absence never selects another platform ABI.
fn install_service_manager_abi(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(16)?;
    require_android17(env)?;
    let class = env.find_class("android/os/IServiceManager$Stub")?;
    let code = |name: &str| -> Option<u32> {
        let field = env.static_field_id(class, name, "I")?;
        u32::try_from(env.static_int_field(class, field)).ok()
    };
    let get = code("TRANSACTION_getService")?;
    let check = code("TRANSACTION_checkService")?;
    let get2 = code("TRANSACTION_getService2")?;
    let check2 = code("TRANSACTION_checkService2")?;
    let setter = shim_symbol("__pengudroid_binder_set_service_manager_codes")?;
    let setter: unsafe extern "C" fn(u32, u32, u32, u32) -> bool =
        unsafe { std::mem::transmute(setter) };
    let codes = [get, check, get2, check2];
    if !unsafe { setter(codes[0], codes[1], codes[2], codes[3]) } {
        return None;
    }
    println!("binder: framework ServiceManager codes = {codes:?}");
    Some(())
}

fn install_service_transactions(
    env: &JniEnv,
    class: &str,
    setter: &str,
    methods: &[&str],
) -> Option<()> {
    let _frame = env.local_frame(16)?;
    let stub = env.find_class(class)?;
    let mut codes = Vec::with_capacity(methods.len());
    for method in methods {
        let field = env.static_field_id(stub, &format!("TRANSACTION_{method}"), "I")?;
        codes.push(u32::try_from(env.static_int_field(stub, field)).ok()?);
    }
    let setter = shim_symbol(setter)?;
    let setter: unsafe extern "C" fn(*const u32, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    if !unsafe { setter(codes.as_ptr(), codes.len()) } {
        return None;
    }
    println!("binder: framework {class} transaction codes = {codes:?}");
    Some(())
}

fn install_user_thermal_transactions(env: &JniEnv) -> Option<()> {
    install_service_transactions(
        env,
        "android/os/IUserManager$Stub",
        "__pengudroid_binder_set_user_transactions",
        &["isUserUnlocked", "isUserUnlockingOrUnlocked"],
    )?;
    install_service_transactions(
        env,
        "android/os/IThermalService$Stub",
        "__pengudroid_binder_set_thermal_transactions",
        &[
            "registerThermalEventListener",
            "registerThermalEventListenerWithType",
            "unregisterThermalEventListener",
            "getCurrentTemperatures",
            "getCurrentTemperaturesWithType",
            "registerThermalStatusListener",
            "unregisterThermalStatusListener",
            "getCurrentThermalStatus",
            "getCurrentCoolingDevices",
            "getCurrentCoolingDevicesWithType",
            "getThermalHeadroom",
        ],
    )?;
    install_empty_list_transactions(
        env,
        "shortcut",
        "android/content/pm/IShortcutService$Stub",
        &["getShortcuts", "getShareTargets"],
    )?;
    install_empty_list_transactions(
        env,
        "jobscheduler",
        "android/app/job/IJobScheduler$Stub",
        &["getAllPendingJobsInNamespace", "getAllJobSnapshots"],
    )?;
    install_notification_stubs(env)?;
    install_fd_transactions(
        env,
        "graphicsstats",
        "android/view/IGraphicsStats$Stub",
        &["requestBufferForProcess"],
    )
}

/// Register a service whose listed methods answer a `ParcelFileDescriptor`
/// over a fresh ashmem region. A status-only fallthrough decodes as a null
/// PFD and the framework NPEs on `ParcelFileDescriptor.getFd()`
/// (`HardwareRenderer` gfx stats buffer).
fn install_fd_transactions(
    env: &JniEnv,
    service: &str,
    stub_class: &str,
    methods: &[&str],
) -> Option<()> {
    let _frame = env.local_frame(8)?;
    let stub = env.find_class(stub_class)?;
    let mut codes = Vec::with_capacity(methods.len());
    for method in methods {
        let field = env.static_field_id(stub, &format!("TRANSACTION_{method}"), "I")?;
        codes.push(u32::try_from(env.static_int_field(stub, field)).ok()?);
    }
    let setter = shim_symbol("__pengudroid_binder_set_fd_transactions")?;
    let setter: unsafe extern "C" fn(*const std::ffi::c_char, *const u32, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    let name = std::ffi::CString::new(service).ok()?;
    if !unsafe { setter(name.as_ptr(), codes.as_ptr(), codes.len()) } {
        return None;
    }
    println!("binder: fd-reply {service} transaction codes = {codes:?}");
    Some(())
}

/// API 37's TrafficStats dereferences the cache config and stats results
/// returned by INetworkStatsService. The hosted app has no Android network
/// accounting service: leave the cache disabled and report UNSUPPORTED (-1)
/// rather than claiming there was no traffic or exposing Aurora's counters.
fn install_netstats_stubs(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let stub = env.find_class("android/net/INetworkStatsService$Stub")?;
    let setter: unsafe extern "C" fn(*const u8, usize, u32, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(shim_symbol("__pengudroid_binder_set_reply")?) };
    let service = b"netstats";
    let publish = |method: &str, body: &[u8]| {
        let field = env.static_field_id(stub, &format!("TRANSACTION_{method}"), "I")?;
        let code = u32::try_from(env.static_int_field(stub, field)).ok()?;
        unsafe { setter(service.as_ptr(), service.len(), code, body.as_ptr(), body.len()) }
            .then_some(())
    };
    let typed_reply = |class_name: &str, signature: &str, args: &[JValue]| {
        let class = env.find_class(class_name)?;
        let ctor = env.method_id(class, "<init>", signature)?;
        let object = env.new_object(class, ctor, args)?;
        let mut body = 1u32.to_ne_bytes().to_vec(); // non-null typed object
        body.extend(marshal_object(env, object, class_name)?);
        Some(body)
    };
    let config = typed_reply(
        "android/net/connectivity/android/net/netstats/TrafficStatsRateLimitCacheConfig",
        "(ZII)V",
        &[JValue { z: 0 }, JValue { i: 0 }, JValue { i: 0 }],
    )?;
    publish("getRateLimitCacheConfig", &config)?;
    let unavailable = typed_reply(
        "android/net/connectivity/android/net/netstats/StatsResult",
        "(JJJJ)V",
        &[JValue { j: -1 }; 4],
    )?;
    for method in ["getUidStats", "getIfaceStats", "getTotalStats"] {
        publish(method, &unavailable)?;
    }
    publish("getMobileIfaces", &0u32.to_ne_bytes())?; // empty string array
    println!("apphost: Android traffic statistics reported as unsupported");
    Some(())
}

/// The broker has one hosted Android process, not a system-wide process table.
/// Publish that process under the same name as AppBindData, with the real PID
/// seen by Process.myPid() and the guest UID seen by Process.myUid(). SDKs
/// use this list to identify the application's main process.
fn install_running_app_process(env: &JniEnv, spec: &AppSpec<'_>) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let stub = env.find_class("android/app/IActivityManager$Stub")?;
    let field = env.static_field_id(stub, "TRANSACTION_getRunningAppProcesses", "I")?;
    let code = u32::try_from(env.static_int_field(stub, field)).ok()?;
    let setter: unsafe extern "C" fn(*const u8, usize, u32, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(shim_symbol("__pengudroid_binder_set_reply")?) };

    let process = env.find_class("android/os/Process")?;
    let my_pid = env.static_method_id(process, "myPid", "()I")?;
    let pid = env.call_static_int(process, my_pid, &[])?;
    let name = env.new_string(spec.process_name);
    let package = env.new_string(spec.package);
    if name.is_null() || package.is_null() || pid <= 0 {
        return None;
    }
    let string = env.find_class("java/lang/String")?;
    let packages = env.new_object_array(1, string, package)?;
    let class_name = "android/app/ActivityManager$RunningAppProcessInfo";
    let class = env.find_class(class_name)?;
    let ctor = env.method_id(class, "<init>", "(Ljava/lang/String;I[Ljava/lang/String;)V")?;
    let record = env.new_object(
        class,
        ctor,
        &[JValue { l: name }, JValue { i: pid }, JValue { l: packages }],
    )?;
    env.set_int_field(record, env.field_id(class, "uid", "I")?, spec.uid);
    // This is the initial activity-launch snapshot, not remote process state.
    let foreground = env.static_field_id(class, "IMPORTANCE_FOREGROUND", "I")?;
    env.set_int_field(
        record,
        env.field_id(class, "importance", "I")?,
        env.static_int_field(class, foreground),
    );

    // AIDL typed list: one element, a non-null marker, then the Parcelable.
    let mut body = 1i32.to_ne_bytes().to_vec();
    body.extend_from_slice(&1i32.to_ne_bytes());
    body.extend_from_slice(&marshal_object(env, record, class_name)?);
    let service = b"activity";
    if !unsafe { setter(service.as_ptr(), service.len(), code, body.as_ptr(), body.len()) } {
        return None;
    }
    println!("apphost: installed hosted process list (transaction {code}, pid {pid})");
    Some(())
}

/// Answer NotificationManager's channel query with an empty, non-null slice.
/// There is no hosted system notification service, but Android's framework
/// cache unconditionally calls `ParceledListSlice.getList()` on the result.
/// A generic status-only Binder reply therefore becomes null and aborts
/// `MainAuthorizedActivity.onCreate` in PSB. Use the ordinary per-service
/// reply table so all unrelated notification transactions retain their
/// existing status-only behaviour.
fn install_notification_stubs(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(8)?;
    let stub = env.find_class("android/app/INotificationManager$Stub")?;
    let field = env.static_field_id(stub, "TRANSACTION_getNotificationChannels", "I")?;
    let code = u32::try_from(env.static_int_field(stub, field)).ok()?;
    let setter = shim_symbol("__pengudroid_binder_set_reply")?;
    let setter: unsafe extern "C" fn(*const u8, usize, u32, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    // AIDL typed return: presence=1, then ParceledListSlice.writeToParcel's
    // empty typed-list count. make_reply has already written the status word.
    let body = [1u32.to_le_bytes(), 0u32.to_le_bytes()].concat();
    let service = b"notification";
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
    println!("apphost: NotificationManager empty channel list installed (transaction {code})");
    Some(())
}

/// Register a service whose listed methods answer an empty `ParceledListSlice`.
/// A status-only fallthrough decodes as a null slice and the framework NPEs on
/// `ParceledListSlice.getList()` (`ShortcutManager`, `JobSchedulerImpl`).
fn install_empty_list_transactions(
    env: &JniEnv,
    service: &str,
    stub_class: &str,
    methods: &[&str],
) -> Option<()> {
    let _frame = env.local_frame(8)?;
    let stub = env.find_class(stub_class)?;
    let mut codes = Vec::with_capacity(methods.len());
    for method in methods {
        let field = env.static_field_id(stub, &format!("TRANSACTION_{method}"), "I")?;
        codes.push(u32::try_from(env.static_int_field(stub, field)).ok()?);
    }
    let setter = shim_symbol("__pengudroid_binder_set_empty_list_transactions")?;
    let setter: unsafe extern "C" fn(*const std::ffi::c_char, *const u32, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    let name = std::ffi::CString::new(service).ok()?;
    if !unsafe { setter(name.as_ptr(), codes.as_ptr(), codes.len()) } {
        return None;
    }
    println!("binder: empty-list {service} transaction codes = {codes:?}");
    Some(())
}

/// The Play Billing service games bind to. There is no vending process, so
/// the binder broker hosts `IInAppBillingService` itself; the transaction
/// codes are the interface's declaration order from FIRST_CALL_TRANSACTION=1
/// (the bundled Play Billing library obfuscates its own Stub, so the codes
/// are hardcoded here and any mismatch shows up as a traced unknown code).
const BILLING_SERVICE_NAME: &str = "com.android.vending.billing.IInAppBillingService";

/// Install the hosted Play Billing replies into the binder broker.
///
/// Codes (AIDL declaration order): 1 isBillingSupported, 2 getSkuDetails,
/// 3 getBuyIntent, 4 getPurchases, 5 consumePurchase, 6 getBuyIntentToReplaceSkus,
/// 7 getBuyIntentExtraParams, 8 consumePurchaseExtraParams, 9 getBillingConfig,
/// 10 isAlternativeBillingOnlyAvailable, 11 createAlternativeBillingOnlyToken,
/// 12 getAlternativeBillingOnlyDialogIntent, 13 isExternalPaymentAvailable,
/// 14 getExternalPaymentDialogIntent, 15 createExternalPaymentReportingDetails.
///
/// Purchase flows are answered with `RESPONSE_CODE=6` (ERROR) so BillingClient
/// never opens a purchase UI; queries answer OK with empty results, which is
/// what a logged-out, purchase-free account looks like.
fn install_billing(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(64)?;
    let is_supported_setter: unsafe extern "C" fn(u32) -> bool = unsafe {
        std::mem::transmute(shim_symbol("__pengudroid_binder_set_billing_is_supported")?)
    };
    let int_setter: unsafe extern "C" fn(u32, i32) -> bool =
        unsafe { std::mem::transmute(shim_symbol("__pengudroid_binder_set_billing_int")?) };
    let bundle_setter: unsafe extern "C" fn(u32, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(shim_symbol("__pengudroid_binder_set_billing_bundle")?) };
    if !unsafe { is_supported_setter(1) } {
        return None;
    }
    // Int-returning methods: consumePurchase(5), consumePurchaseExtraParams(8),
    // isAlternativeBillingOnlyAvailable(10), isExternalPaymentAvailable(13)
    // all answer RESPONSE_OK (0).
    for code in [5u32, 8, 10, 13] {
        if !unsafe { int_setter(code, 0) } {
            return None;
        }
    }
    let bundle_class = env.find_class("android/os/Bundle")?;
    let put_int = env.method_id(bundle_class, "putInt", "(Ljava/lang/String;I)V")?;
    let put_string = env.method_id(
        bundle_class,
        "putString",
        "(Ljava/lang/String;Ljava/lang/String;)V",
    )?;
    let put_string_list = env.method_id(
        bundle_class,
        "putStringArrayList",
        "(Ljava/lang/String;Ljava/util/ArrayList;)V",
    )?;
    let (list_class, empty_list) = new_instance(env, "java/util/ArrayList")?;
    let _ = list_class;
    let bundle_with = |env: &JniEnv, response_code: i32| -> Option<JObject> {
        let (_, bundle) = new_instance(env, "android/os/Bundle")?;
        if !env.call_void(
            bundle,
            put_int,
            &[
                JValue {
                    l: env.new_string("RESPONSE_CODE"),
                },
                JValue { i: response_code },
            ],
        ) {
            return None;
        }
        Some(bundle)
    };
    // A Bundle return value is read by the proxy with `Parcel.readBundle`,
    // which expects the outer length word that `Parcel.writeBundle` writes —
    // `Bundle.writeToParcel` + `marshall` alone is missing it, and the client
    // then reads the "BNDL" magic as the length ("Bundle length is not
    // aligned by 4"). Marshal through `writeBundle` instead.
    let parcel_class = env.find_class("android/os/Parcel")?;
    let parcel_obtain = env.static_method_id(parcel_class, "obtain", "()Landroid/os/Parcel;")?;
    let write_bundle = env.method_id(parcel_class, "writeBundle", "(Landroid/os/Bundle;)V")?;
    let parcel_marshall = env.method_id(parcel_class, "marshall", "()[B")?;
    let mut install = |env: &JniEnv, code: u32, bundle: JObject| -> Option<()> {
        let parcel = env.call_static_object(parcel_class, parcel_obtain, &[])?;
        if !env.call_void(parcel, write_bundle, &[JValue { l: bundle }]) {
            return None;
        }
        let bytes = env.call_object(parcel, parcel_marshall, &[])?;
        let bytes = env.byte_array_copy(bytes)?;
        if !unsafe { bundle_setter(code, bytes.as_ptr(), bytes.len()) } {
            return None;
        }
        Some(())
    };
    // getSkuDetails(2): OK with an empty details list.
    {
        let bundle = bundle_with(env, 0)?;
        if !env.call_void(
            bundle,
            put_string_list,
            &[
                JValue {
                    l: env.new_string("DETAILS_LIST"),
                },
                JValue { l: empty_list },
            ],
        ) {
            return None;
        }
        install(env, 2, bundle)?;
    }
    // getPurchases: OK with empty purchase lists and no continuation token.
    // Billing 8.3.0 issues this as transaction code 11 ("Querying owned
    // items"); the legacy code 4 gets the same answer. Without the three
    // INAPP_*_LIST keys the client reads a null owned-items list and reports
    // "Purchase bundle invalid" / "Querying purchases failed" even though
    // RESPONSE_CODE is OK.
    let purchases_bundle = |env: &JniEnv| -> Option<JObject> {
        let bundle = bundle_with(env, 0)?;
        for key in [
            "INAPP_PURCHASE_ITEM_LIST",
            "INAPP_PURCHASE_DATA_LIST",
            "INAPP_DATA_SIGNATURE_LIST",
        ] {
            if !env.call_void(
                bundle,
                put_string_list,
                &[
                    JValue {
                        l: env.new_string(key),
                    },
                    JValue { l: empty_list },
                ],
            ) {
                return None;
            }
        }
        if !env.call_void(
            bundle,
            put_string,
            &[
                JValue {
                    l: env.new_string("INAPP_CONTINUATION_TOKEN"),
                },
                JValue {
                    l: env.new_string(""),
                },
            ],
        ) {
            return None;
        }
        Some(bundle)
    };
    for code in [4u32, 11] {
        install(env, code, purchases_bundle(env)?)?;
    }
    // Buy-intent methods (3, 6, 7, 12, 14): RESPONSE_CODE=6 (ERROR) so the
    // client reports failure instead of showing a purchase dialog.
    for code in [3u32, 6, 7, 12, 14] {
        install(env, code, bundle_with(env, 6)?)?;
    }
    // getBillingConfig(9), createExternalPaymentReportingDetails(15): OK.
    for code in [9u32, 15] {
        install(env, code, bundle_with(env, 0)?)?;
    }
    println!(
        "binder: hosted Play Billing {BILLING_SERVICE_NAME} transaction codes 1..15 installed"
    );
    Some(())
}

/// Answer `IPackageManager.queryIntentServices` for the Play Billing probe.
///
/// `BillingClient` checks the billing service with
/// `PackageManager.queryIntentServices` before binding; on this framework
/// revision that lands on the `package` handle as
/// `IPackageManager$Stub.TRANSACTION_queryIntentServices`. An empty answer
/// makes it report "Billing service unavailable" and retry forever, so the
/// reply is a one-element `ParceledListSlice` whose `ResolveInfo` points at
/// the vending package. The shim only uses it when the request's Intent names
/// `com.android.vending`, so unrelated service queries are unaffected.
fn install_vending_query_reply(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let step = |env: &JniEnv, s: &str| {
        if env.exception_check() {
            eprintln!("apphost: install_vending_query_reply ok through {s}");
            Some(())
        } else {
            eprintln!("apphost: install_vending_query_reply FAILED at {s}");
            None
        }
    };
    let stub = env.find_class("android/content/pm/IPackageManager$Stub")?;
    step(env, "find IPackageManager$Stub")?;
    let field = env.static_field_id(stub, "TRANSACTION_queryIntentServices", "I")?;
    step(env, "static field TRANSACTION_queryIntentServices")?;
    let code = u32::try_from(env.static_int_field(stub, field)).ok()?;
    if code == 0 {
        return None;
    }
    eprintln!("apphost: TRANSACTION_queryIntentServices = {code}");
    let (ri_class, ri) = new_instance(env, "android/content/pm/ResolveInfo")?;
    step(env, "new ResolveInfo")?;
    let (si_class, si) = new_instance(env, "android/content/pm/ServiceInfo")?;
    step(env, "new ServiceInfo")?;
    let set_str = |class: JClass, obj: JObject, field: &str, value: &str| {
        if let Some(id) = env.field_id(class, field, "Ljava/lang/String;") {
            env.set_object_field(obj, id, env.new_string(value));
        }
    };
    set_str(si_class, si, "packageName", "com.android.vending");
    set_str(
        si_class,
        si,
        "name",
        "com.android.vending.billing.IInAppBillingService",
    );
    // ComponentInfo.writeToParcel NPEs without an ApplicationInfo.
    let (ai_class, ai) = new_instance(env, "android/content/pm/ApplicationInfo")?;
    set_str(ai_class, ai, "packageName", "com.android.vending");
    if let Some(id) = env.field_id(
        si_class,
        "applicationInfo",
        "Landroid/content/pm/ApplicationInfo;",
    ) {
        env.set_object_field(si, id, ai);
    }
    if let Some(id) = env.field_id(ri_class, "serviceInfo", "Landroid/content/pm/ServiceInfo;") {
        env.set_object_field(ri, id, si);
    }
    let (list_class, list) = new_instance(env, "java/util/ArrayList")?;
    step(env, "new ArrayList")?;
    let add = env.method_id(list_class, "add", "(Ljava/lang/Object;)Z")?;
    if env.call_boolean(list, add, &[JValue { l: ri }]) != Some(true) {
        eprintln!("apphost: install_vending_query_reply: ArrayList.add failed");
        return None;
    }
    step(env, "list.add")?;
    let pls_class = env.find_class("android/content/pm/ParceledListSlice")?;
    let ctor = env.method_id(pls_class, "<init>", "(Ljava/util/List;)V")?;
    let pls = env.new_object(pls_class, ctor, &[JValue { l: list }])?;
    step(env, "new ParceledListSlice")?;
    let bytes = marshal_object(env, pls, "android/content/pm/ParceledListSlice")?;
    step(env, "marshal ParceledListSlice")?;
    let sym = shim_symbol("__pengudroid_binder_set_vending_query_reply")?;
    let setter: unsafe extern "C" fn(u32, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(sym) };
    if !unsafe { setter(code, bytes.as_ptr(), bytes.len()) } {
        eprintln!("apphost: install_vending_query_reply: shim setter rejected the reply");
        return None;
    }
    step(env, "shim setter")?;
    println!("binder: vending queryIntentServices code={code} answered with a 1-entry ResolveInfo slice ({} bytes)", bytes.len());
    Some(())
}

fn install_media_transactions(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(16)?;
    let mut codes = [0u32; 4];
    for (out, (class, name)) in codes.iter_mut().zip([
        (
            "android/media/session/ISessionManager$Stub",
            "TRANSACTION_createSession",
        ),
        (
            "android/media/session/ISession$Stub",
            "TRANSACTION_getController",
        ),
        (
            "android/media/session/ISession$Stub",
            "TRANSACTION_getBinderForSetQueue",
        ),
        (
            "android/media/metrics/IMediaMetricsManager$Stub",
            "TRANSACTION_getPlaybackSessionId",
        ),
    ]) {
        let stub = env.find_class(class)?;
        let field = env.static_field_id(stub, name, "I")?;
        *out = u32::try_from(env.static_int_field(stub, field)).ok()?;
    }
    let setter = shim_symbol("__pengudroid_binder_set_media_transactions")?;
    let setter: unsafe extern "C" fn(*const u32, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    if !unsafe { setter(codes.as_ptr(), codes.len()) } {
        return None;
    }
    println!("media: framework session/metrics transaction codes = {codes:?}");
    if install_service_transactions(
        env,
        "android/media/metrics/IMediaMetricsManager$Stub",
        "__pengudroid_binder_set_media_metric_reports",
        &[
            "reportPlaybackMetrics",
            "reportNetworkEvent",
            "reportPlaybackErrorEvent",
            "reportPlaybackStateEvent",
            "reportTrackChangeEvent",
            "releaseSessionId",
        ],
    ).is_none() {
        env.exception_check();
        eprintln!("media: playback metric-report transactions unavailable");
    }
    Some(())
}

/// The hosted session has no `system_server` peer, so its setters update shim
/// state. A method this framework revision does not declare is passed as 0 and
/// never dispatches.
///
/// `ISession.aidl` was renamed over time (`connect`→`setActive`,
/// `disconnect`→`destroySession`, `setSessionActivity`→`setLaunchPendingIntent`,
/// `setSessionExtras`→`setExtras`) and `isPlaybackActive` is gone, so each
/// logical operation lists the names it has shipped under, newest first.
const MEDIA_SESSION_SETTERS: [&[&str]; 11] = [
    &["setActive", "connect"],
    &["destroySession", "disconnect"],
    &["setFlags"],
    &["setMetadata"],
    &["setPlaybackState"],
    &["setLaunchPendingIntent", "setSessionActivity"],
    &["setExtras", "setSessionExtras"],
    &["setPlaybackToLocal"],
    &["setPlaybackToRemote"],
    &["setCurrentVolume"],
    &["isPlaybackActive"],
];

fn install_media_session_transactions(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(16)?;
    let stub = env.find_class("android/media/session/ISession$Stub")?;
    let mut codes = [0u32; MEDIA_SESSION_SETTERS.len()];
    for (out, candidates) in codes.iter_mut().zip(MEDIA_SESSION_SETTERS) {
        for method in candidates {
            let name = format!("TRANSACTION_{method}");
            let Some(field) = env.try_static_field_id(stub, &name, "I") else {
                continue;
            };
            let code = env.static_int_field(stub, field);
            if code > 0 {
                *out = code as u32;
                break;
            }
        }
    }
    if codes.iter().all(|&code| code == 0) {
        eprintln!("apphost: the framework ISession$Stub declares no known setter");
        return None;
    }
    let setter = shim_symbol("__pengudroid_binder_set_media_session_transactions")?;
    let setter: unsafe extern "C" fn(*const u32, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    if !unsafe { setter(codes.as_ptr(), codes.len()) } {
        return None;
    }
    println!("media: framework ISession setter transaction codes = {codes:?}");
    Some(())
}

/// Read generated framework constants instead of assuming a platform release's
/// private AIDL method order. The APK's targetSdk never selects this wire ABI.
/// `AudioSystem.listAudioPorts`/`listAudioPatches` probe the audio policy
/// service, not the flinger, and `AudioManager.updateAudioPortCache` retries
/// them continuously. Publishing the real codes lets the shim answer with an
/// empty list instead of leaving the framework to read a count out of an empty
/// parcel.
fn install_audio_policy_transactions(env: &JniEnv) -> Option<()> {
    // The third code is getAttributesForStreamType, answered with the
    // marshalled AudioAttributes installed by install_audio_attributes_reply;
    // the fourth is getStreamTypeForAttributes, answered with STREAM_MUSIC.
    install_service_transactions(
        env,
        "android/media/IAudioPolicyService$Stub",
        "__pengudroid_binder_set_audio_policy_transactions",
        &[
            "listAudioPorts",
            "listAudioPatches",
            "getAttributesForStreamType",
            "getStreamTypeForAttributes",
        ],
    )
}

/// `AudioSystem.getAttributesForStreamType` asks the audio policy service for
/// the legacy-stream attributes and logs `getAttributesForStreamType Failed`
/// when the reply decodes as null (BBR2 hit this on every AudioTrack setup).
/// Answer with a media/music AudioAttributes for STREAM_MUSIC, marshalled by
/// the framework itself so the parcel layout matches this build.
fn install_audio_attributes_reply(env: &JniEnv) {
    // The Stub's return type is the AIDL `android.media.audio.common.AudioAttributes`
    // (fields usage/contentType/flags/source/tags), NOT the framework
    // `android.media.AudioAttributes` — the Proxy reads it with the common
    // CREATOR, so the parcel must be marshalled from the common class.
    let build = (|| -> Option<Vec<u8>> {
        let class = env.find_class("android/media/audio/common/AudioAttributes")?;
        let ctor = env.method_id(class, "<init>", "()V")?;
        let attrs = env.new_object(class, ctor, &[])?;
        // USAGE_MEDIA=1, CONTENT_TYPE_MUSIC=2.
        for (field, value) in [
            ("usage", 1),
            ("contentType", 2),
            ("flags", 0),
            ("source", 0),
        ] {
            let id = env.field_id(class, field, "I")?;
            env.set_int_field(attrs, id, value);
        }
        marshal_object(env, attrs, "android/media/audio/common/AudioAttributes")
    })();
    match build {
        Some(data) => {
            install_reply(&data, "__pengudroid_binder_set_audio_attributes");
            println!(
                "audio: legacy-stream AudioAttributes installed ({} bytes)",
                data.len()
            );
        }
        None => eprintln!(
            "apphost: could not marshal AudioAttributes; getAttributesForStreamType stays null"
        ),
    }
}

fn install_audio_focus_transactions(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(16)?;
    let stub = env.find_class("android/media/IAudioService$Stub")?;
    let mut codes = [0u32; 6];
    for (out, name) in codes.iter_mut().zip([
        "TRANSACTION_requestAudioFocus",
        "TRANSACTION_abandonAudioFocus",
        "TRANSACTION_unregisterAudioFocusClient",
        "TRANSACTION_getCurrentAudioFocus",
        "TRANSACTION_setAllowedCapturePolicy",
        "TRANSACTION_getAllowedCapturePolicy",
    ]) {
        let field = env.static_field_id(stub, name, "I")?;
        *out = u32::try_from(env.static_int_field(stub, field)).ok()?;
    }
    let setter = shim_symbol("__pengudroid_binder_set_audio_focus_transactions")?;
    let setter: unsafe extern "C" fn(u32, u32, u32, u32, u32, u32) -> bool =
        unsafe { std::mem::transmute(setter) };
    if !unsafe { setter(codes[0], codes[1], codes[2], codes[3], codes[4], codes[5]) } {
        return None;
    }
    println!("audio: framework focus transaction codes = {codes:?}");
    Some(())
}

/// `AudioTrack`/`AudioRecord` open a stream with `trackPlayer`/`trackRecorder`
/// and read the int player id from the reply; `playerEvent`/`recorderEvent` and
/// the release methods are void. BBR2's FMOD bring-up hit codes 2 and 4
/// (`trackPlayer`/`playerEvent`) as UNKNOWN_TRANSACTION until these were
/// installed.
fn install_audio_player_transactions(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(16)?;
    let stub = env.find_class("android/media/IAudioService$Stub")?;
    let mut codes = [0u32; 7];
    for (out, name) in codes.iter_mut().zip([
        "TRANSACTION_trackPlayer",
        "TRANSACTION_playerAttributes",
        "TRANSACTION_playerEvent",
        "TRANSACTION_releasePlayer",
        "TRANSACTION_trackRecorder",
        "TRANSACTION_recorderEvent",
        "TRANSACTION_releaseRecorder",
    ]) {
        let field = env.static_field_id(stub, name, "I")?;
        *out = u32::try_from(env.static_int_field(stub, field)).ok()?;
    }
    let setter = shim_symbol("__pengudroid_binder_set_audio_player_transactions")?;
    let setter: unsafe extern "C" fn(u32, u32, u32, u32, u32, u32, u32) -> bool =
        unsafe { std::mem::transmute(setter) };
    if !unsafe {
        setter(
            codes[0], codes[1], codes[2], codes[3], codes[4], codes[5], codes[6],
        )
    } {
        return None;
    }
    println!("audio: framework player transaction codes = {codes:?}");
    Some(())
}

/// Drive the real AIDL proxy so focus tests cover request argument parsing,
/// rather than only the hosted policy's Rust state machine.
pub fn probe_audio_focus(env: &JniEnv) -> bool {
    let run = || -> Option<()> {
        install_service_manager_abi(env)?;
        install_audio_focus_transactions(env)?;
        let _frame = env.local_frame(32)?;
        let sm = env.find_class("android/os/ServiceManager")?;
        let get =
            env.static_method_id(sm, "getService", "(Ljava/lang/String;)Landroid/os/IBinder;")?;
        let name = env.new_string("audio");
        let binder = env.call_static_object(sm, get, &[JValue { l: name }])?;
        if binder.is_null() {
            return None;
        }
        let stub = env.find_class("android/media/IAudioService$Stub")?;
        let as_interface = env.static_method_id(
            stub,
            "asInterface",
            "(Landroid/os/IBinder;)Landroid/media/IAudioService;",
        )?;
        let service = env.call_static_object(stub, as_interface, &[JValue { l: binder }])?;
        if service.is_null() {
            return None;
        }
        let (builder_class, builder) = new_instance(env, "android/media/AudioAttributes$Builder")?;
        let build = env.method_id(builder_class, "build", "()Landroid/media/AudioAttributes;")?;
        let attrs = env.call_object(builder, build, &[])?;
        let (_, client) = new_instance(env, "android/os/Binder")?;
        let client_id = env.new_string("pengudroid-focus-probe");
        let package = env.new_string("org.pengudroid.probe");
        let class = env.find_class("android/media/IAudioService")?;
        let null = std::ptr::null_mut();
        let current = env.method_id(class, "getCurrentAudioFocus", "(Landroid/os/IBinder;)I")?;
        let request_signature =
            "(Landroid/media/AudioAttributes;ILandroid/os/IBinder;Landroid/media/IAudioFocusDispatcher;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;ILandroid/media/audiopolicy/IAudioPolicyCallback;ILandroid/os/IBinder;)I";
        let request = env.method_id(class, "requestAudioFocus", request_signature)?;
        let version = env.find_class("android/os/Build$VERSION")?;
        let sdk_field = env.static_field_id(version, "SDK_INT", "I")?;
        let sdk = env.static_int_field(version, sdk_field);
        println!("audio: probe framework SDK_INT={sdk}, focusEnvironmentToken=true");
        let request_args = [
            JValue { l: attrs },
            JValue { i: 1 },
            JValue { l: client },
            JValue { l: null },
            JValue { l: client_id },
            JValue { l: package },
            JValue { l: null },
            JValue { i: 0 },
            JValue { l: null },
            JValue { i: sdk },
            JValue { l: null },
        ];
        let current_args = [JValue { l: null }];
        let result = env.call_int(service, request, &request_args)?;
        if result != 1 || env.call_int(service, current, &current_args)? != 1 {
            return None;
        }
        let abandon_signature =
            "(Landroid/media/IAudioFocusDispatcher;Ljava/lang/String;Landroid/media/AudioAttributes;Ljava/lang/String;Landroid/os/IBinder;)I";
        let abandon = env.method_id(class, "abandonAudioFocus", abandon_signature)?;
        let abandon_args = [
            JValue { l: null },
            JValue { l: client_id },
            JValue { l: attrs },
            JValue { l: package },
            JValue { l: null },
        ];
        let result = env.call_int(service, abandon, &abandon_args)?;
        if result != 1 || env.call_int(service, current, &current_args)? != 0 {
            return None;
        }
        println!("audio: AIDL focus granted, current gain verified, abandon cleared");
        Some(())
    };
    run().is_some()
}

/// Exercise the native display API used by hwui's wide-color initialization.
pub fn probe_native_display(env: &JniEnv) -> bool {
    let run = || -> Option<()> {
        install_service_manager_abi(env)?;
        unsafe {
            let handle = libc::dlopen(c"libnativedisplay.so".as_ptr(), libc::RTLD_NOW);
            if handle.is_null() {
                return None;
            }
            let result = (|| -> Option<()> {
                let symbol = |name: &std::ffi::CStr| {
                    let ptr = libc::dlsym(handle, name.as_ptr());
                    (!ptr.is_null()).then_some(ptr)
                };
                let acquire: unsafe extern "C" fn(*mut *mut *mut c_void) -> i32 =
                    std::mem::transmute(symbol(
                        c"_ZN7android32ADisplay_acquirePhysicalDisplaysEPPPNS_8ADisplayE",
                    )?);
                let release: unsafe extern "C" fn(*mut *mut c_void) =
                    std::mem::transmute(symbol(c"_ZN7android16ADisplay_releaseEPPNS_8ADisplayE")?);
                let display_type: unsafe extern "C" fn(*mut c_void) -> i32 = std::mem::transmute(
                    symbol(c"_ZN7android23ADisplay_getDisplayTypeEPNS_8ADisplayE")?,
                );
                let config: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32 = std::mem::transmute(
                    symbol(c"_ZN7android25ADisplay_getCurrentConfigEPNS_8ADisplayEPPNS_14ADisplayConfigE")?);
                let width: unsafe extern "C" fn(*mut c_void) -> i32 = std::mem::transmute(symbol(
                    c"_ZN7android23ADisplayConfig_getWidthEPNS_14ADisplayConfigE",
                )?);
                let height: unsafe extern "C" fn(*mut c_void) -> i32 = std::mem::transmute(symbol(
                    c"_ZN7android24ADisplayConfig_getHeightEPNS_14ADisplayConfigE",
                )?);
                let fps: unsafe extern "C" fn(*mut c_void) -> f32 = std::mem::transmute(symbol(
                    c"_ZN7android21ADisplayConfig_getFpsEPNS_14ADisplayConfigE",
                )?);
                let color: unsafe extern "C" fn(*mut c_void, *mut i32, *mut i32) = std::mem::transmute(
                    symbol(c"_ZN7android36ADisplay_getPreferredWideColorFormatEPNS_8ADisplayEP10ADataSpaceP22AHardwareBuffer_Format")?);
                let mut displays = std::ptr::null_mut();
                let count = acquire(&mut displays);
                if count <= 0 || displays.is_null() {
                    eprintln!("display: native physical-display acquisition failed ({count})");
                    return None;
                }
                let valid = (|| -> Option<()> {
                    if count != 1 || (*displays).is_null() {
                        return None;
                    }
                    let display = *displays;
                    let mut current = std::ptr::null_mut();
                    if config(display, &mut current) != 0 || current.is_null() {
                        return None;
                    }
                    let (w, h, rate) = (width(current), height(current), fps(current));
                    let (mut dataspace, mut format) = (-1, -1);
                    color(display, &mut dataspace, &mut format);
                    if display_type(display) != 0
                        || (w, h) != surface_size()
                        || !rate.is_finite()
                        || (rate - 60.0).abs() > 0.01
                        || (dataspace, format) != (0, 1)
                    {
                        return None;
                    }
                    println!("display: native internal {w}x{h} @ 60 Hz, SDR RGBA_8888 passed");
                    Some(())
                })();
                // Config/display pointers are borrowed from this single allocation.
                release(displays);
                valid
            })();
            libc::dlclose(handle);
            result
        }
    };
    run().is_some()
}

/// Exercise framework queue construction, update, destruction and recreation.
/// Consumer exit is checked by the ART test log.
pub fn probe_blast_lifecycle(env: &JniEnv) -> bool {
    let run = || -> Option<()> {
        // The real native queue queries SurfaceFlinger from onFirstRef().
        // Install the loaded framework's reply shapes before its constructor runs.
        install_service_manager_abi(env)?;
        let _frame = env.local_frame(32)?;
        let class = env.find_class("android/graphics/BLASTBufferQueue")?;
        let ctor = env.method_id(class, "<init>", "(Ljava/lang/String;Z)V")?;
        let destroy = env.method_id(class, "destroy", "()V")?;
        let native = env.field_id(class, "mNativeObject", "J")?;
        let update = env.static_method_id(class, "nativeUpdate", "(JJJJI)V")?;
        let mut previous = 0;
        for _ in 0..2 {
            let name = env.new_string("PenguDroid lifecycle probe");
            let queue = env.new_object(class, ctor, &[JValue { l: name }, JValue { z: 0 }])?;
            let pointer = env.long_field(queue, native);
            if pointer == 0 || pointer == previous {
                return None;
            }
            previous = pointer;
            for (width, height) in [(720, 405), (1280, 720)] {
                if !env.call_static_void(
                    class,
                    update,
                    &[
                        JValue { j: pointer },
                        JValue { j: 0 },
                        JValue { j: width },
                        JValue { j: height },
                        JValue { i: 4 },
                    ],
                ) {
                    return None;
                }
            }
            // Exercise destruction after the consumer has had a chance to start.
            std::thread::sleep(std::time::Duration::from_millis(100));
            if !env.call_void(queue, destroy, &[]) || env.long_field(queue, native) != 0 {
                return None;
            }
        }
        // Also cover a consumer waiting between daemon connection attempts.
        std::thread::sleep(std::time::Duration::from_millis(500));
        println!("blast: real framework create/destroy/recreate passed");
        Some(())
    };
    if run().is_some() {
        true
    } else {
        env.describe_exception();
        false
    }
}

/// Read back both maps through the platform API used by View and Compose.
fn probe_safe_area_insets(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let types = env.find_class("android/view/WindowInsets$Type")?;
    let status = env.call_static_int(types, env.static_method_id(types, "statusBars", "()I")?, &[])?;
    let class = env.find_class("android/view/WindowInsets")?;
    let get = env.method_id(class, "getInsets", "(I)Landroid/graphics/Insets;")?;
    let maximum = env.method_id(class, "getInsetsIgnoringVisibility", "(I)Landroid/graphics/Insets;")?;
    let insets = env.find_class("android/graphics/Insets")?;
    let top = env.field_id(insets, "top", "I")?;
    let bottom = env.field_id(insets, "bottom", "I")?;
    for (hidden, ime_height) in [(false, 0), (false, 400), (true, 0)] {
        let _iteration = env.local_frame(32)?;
        let geometry = HostedTopInsets::for_visibility(132, 40, hidden);
        let (window, ime) = build_safe_area_insets(env, &geometry, ime_height)?;
        let current = env.call_object(window, get, &[JValue { i: status }])?;
        let stable = env.call_object(window, maximum, &[JValue { i: status }])?;
        let keyboard = env.call_object(window, get, &[JValue { i: ime }])?;
        if env.int_field(current, top) != geometry.status
            || env.int_field(stable, top) != 132
            || env.int_field(keyboard, bottom) != ime_height
        {
            return None;
        }
    }
    println!("window: status bar ignoring visibility survives IME and fullscreen transitions");
    Some(())
}

pub fn probe_window_configuration(env: &JniEnv) -> bool {
    let run = || -> Option<()> {
        let _frame = env.local_frame(48)?;
        let config = new_configuration(env)?;
        let config_class = env.find_class("android/content/res/Configuration")?;
        let window_field = env.field_id(
            config_class,
            "windowConfiguration",
            "Landroid/app/WindowConfiguration;",
        )?;
        let window = env.object_field(config, window_field);
        if window.is_null() {
            return None;
        }
        let window_class = env.find_class("android/app/WindowConfiguration")?;
        let get_bounds = env.method_id(window_class, "getBounds", "()Landroid/graphics/Rect;")?;
        let bounds = env.call_object(window, get_bounds, &[])?;
        let (params_class, params) = new_instance(env, "android/view/WindowManager$LayoutParams")?;
        for (name, value) in [("width", -1), ("height", -1), ("type", 1)] {
            env.set_int_field(params, env.field_id(params_class, name, "I")?, value);
        }
        let (insets_class, insets) = new_instance(env, "android/view/InsetsState")?;
        let set_display = env.method_id(
            insets_class,
            "setDisplayFrame",
            "(Landroid/graphics/Rect;)V",
        )?;
        env.call_void(insets, set_display, &[JValue { l: bounds }]);
        let (_, safe) = new_instance(env, "android/graphics/Rect")?;
        let safe_method = env.method_id(
            insets_class,
            "getDisplayCutoutSafe",
            "(Landroid/graphics/Rect;)V",
        )?;
        env.call_void(insets, safe_method, &[JValue { l: safe }]);
        let (frames_class, frames) = new_instance(env, "android/window/ClientWindowFrames")?;
        let (layout_class, layout) = new_instance(env, "android/view/WindowLayout")?;
        let compute = env.method_id(layout_class, "computeFrames",
            "(Landroid/view/WindowManager$LayoutParams;Landroid/view/InsetsState;Landroid/graphics/Rect;Landroid/graphics/Rect;IIIIFLandroid/window/ClientWindowFrames;)V")?;
        let types = env.find_class("android/view/WindowInsets$Type")?;
        let default_visible = env.static_method_id(types, "defaultVisible", "()I")?;
        let visible = JValue {
            i: env.call_static_int(types, default_visible, &[])?,
        };
        if !env.call_void(
            layout,
            compute,
            &[
                JValue { l: params },
                JValue { l: insets },
                JValue { l: safe },
                JValue { l: bounds },
                JValue { i: 1 },
                JValue { i: surface_w() },
                JValue { i: surface_h() },
                visible,
                JValue { f: 1.0 },
                JValue { l: frames },
            ],
        ) {
            return None;
        }
        let frame = env.object_field(
            frames,
            env.field_id(frames_class, "frame", "Landroid/graphics/Rect;")?,
        );
        if frame.is_null() {
            return None;
        }
        let rect_class = env.find_class("android/graphics/Rect")?;
        let width = env.method_id(rect_class, "width", "()I")?;
        let height = env.method_id(rect_class, "height", "()I")?;
        let (w, h) = (
            env.call_int(frame, width, &[])?,
            env.call_int(frame, height, &[])?,
        );
        println!("window: local WindowLayout.computeFrames = {w}x{h}");
        if w != surface_w() || h != surface_h() {
            return None;
        }
        probe_window_resized_payload(env)?;
        probe_safe_area_insets(env)?;
        Some(())
    };
    run().is_some()
}

/// Headless end-to-end check of service lookup, native parcel decoding and
/// Android's own Unicode conversion. Called by the ART diagnostic entry point.
pub fn probe_keyboard(env: &JniEnv) -> bool {
    let run = || -> Option<()> {
        install_virtual_keyboard(env)?;
        let _frame = env.local_frame(16)?;
        let class = env.find_class("android/view/KeyCharacterMap")?;
        let load = env.static_method_id(class, "load", "(I)Landroid/view/KeyCharacterMap;")?;
        let map = env.call_static_object(class, load, &[JValue { i: -1 }])?;
        if map.is_null() {
            return None;
        }
        let get = env.method_id(class, "get", "(II)I")?;
        for (code, meta, expected) in [
            (29, 0, 97),
            (29, 1, 65),
            (29, 0x100000, 65),
            (29, 0x100001, 97),
            (8, 1, 33),
            (29, 0x3000, 0),
        ] {
            if env.call_int(map, get, &[JValue { i: code }, JValue { i: meta }])? != expected {
                return None;
            }
        }
        let device_class = env.find_class("android/view/InputDevice")?;
        let get_device =
            env.static_method_id(device_class, "getDevice", "(I)Landroid/view/InputDevice;")?;
        let device = env.call_static_object(device_class, get_device, &[JValue { i: -1 }])?;
        if device.is_null() {
            return None;
        }
        let virtual_method = env.method_id(device_class, "isVirtual", "()Z")?;
        if env.call_boolean(device, virtual_method, &[]) != Some(true) {
            return None;
        }
        // A genuinely absent device stays absent; only KeyCharacterMap.load
        // (not InputDevice lookup) is allowed to use the virtual fallback.
        let missing = env.call_static_object(device_class, get_device, &[JValue { i: 123456 }])?;
        if !missing.is_null() {
            return None;
        }
        println!("keyboard: InputManager -> InputDevice(-1) -> native KeyCharacterMap: 6 Unicode cases passed");
        Some(())
    };
    run().is_some()
}

/// Publish a real InputDevice and native KeyCharacterMap through IInputManager.
/// The framework reads the map itself; key events still travel through VRI.
fn install_virtual_keyboard(env: &JniEnv) -> Option<()> {
    install_service_manager_abi(env)?;
    let _frame = env.local_frame(64)?;
    require_android17(env)?;
    let input_stub = env.find_class("android/hardware/input/IInputManager$Stub")?;
    let mut input_codes = Vec::new();
    for name in [
        "getInputDevice",
        "getInputDeviceIds",
        "isInputDeviceEnabled",
        "enableInputDevice",
        "disableInputDevice",
        "hasKeys",
        "getKeyCodeForKeyLocation",
        "registerInputDevicesChangedListener",
        "getVelocityTrackerStrategy",
    ] {
        // API 37 moved enabled state into InputDevice itself.
        if name == "isInputDeviceEnabled" {
            input_codes.push(0);
            continue;
        }
        let field = env.static_field_id(input_stub, &format!("TRANSACTION_{name}"), "I")?;
        input_codes.push(u32::try_from(env.static_int_field(input_stub, field)).ok()?);
    }
    let setter = shim_symbol("__pengudroid_binder_set_input_transactions")?;
    let setter: unsafe extern "C" fn(*const u32, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    if !unsafe { setter(input_codes.as_ptr(), input_codes.len()) } {
        return None;
    }
    println!("input: framework transaction codes = {input_codes:?}");
    let parcel_class = env.find_class("android/os/Parcel")?;
    let obtain = env.static_method_id(parcel_class, "obtain", "()Landroid/os/Parcel;")?;
    let parcel = env.call_static_object(parcel_class, obtain, &[])?;
    // The desktop's own layout (published by the daemon), so `getUnicodeChar`
    // on an ordinary key event types what the user's keyboard says: EditText,
    // WebView and engines all read characters through this map.
    let (keys, source) = crate::keyboard::desktop_keys();
    println!(
        "keyboard: character map from {source} ({} keys)",
        keys.len()
    );
    let raw = crate::keyboard::character_map_parcel(&keys);
    let bytes = env.new_byte_array(raw.len() as i32)?;
    env.set_byte_array_region(bytes, 0, &raw);
    let unmarshall = env.method_id(parcel_class, "unmarshall", "([BII)V")?;
    if !env.call_void(
        parcel,
        unmarshall,
        &[
            JValue { l: bytes },
            JValue { i: 0 },
            JValue {
                i: raw.len() as i32,
            },
        ],
    ) {
        return None;
    }
    let reset = env.method_id(parcel_class, "setDataPosition", "(I)V")?;
    env.call_void(parcel, reset, &[JValue { i: 0 }]);
    let map_class = env.find_class("android/view/KeyCharacterMap")?;
    let ctor = env.method_id(map_class, "<init>", "(Landroid/os/Parcel;)V")?;
    let map = env.new_object(map_class, ctor, &[JValue { l: parcel }])?;
    let recycle = env.method_id(parcel_class, "recycle", "()V")?;
    env.call_void(parcel, recycle, &[]);
    if map.is_null() {
        return None;
    }
    // Exercise the actual libinput map, not a Rust model of its result. A
    // sysroot with a different native parcel format fails here before launch.
    let get = env.method_id(map_class, "get", "(II)I")?;
    for (code, meta, expected) in [
        (29, 0, 97),
        (29, 1, 65),
        (29, 0x100000, 65),
        (29, 0x100001, 97),
        (8, 1, 33),
        (29, 0x3000, 0),
    ] {
        let actual = env.call_int(map, get, &[JValue { i: code }, JValue { i: meta }])?;
        if actual != expected {
            eprintln!("apphost: keyboard map mismatch: code={code} meta={meta:#x} expected={expected} actual={actual}");
            return None;
        }
    }
    let name = env.new_string("PenguDroid Virtual Keyboard");
    let descriptor = env.new_string("pengudroid:virtual-keyboard");
    let device = {
        let (class, builder) = new_instance(env, "android/view/InputDevice$Builder")?;
        for (method, value) in [
            ("setId", -1),
            ("setGeneration", 1),
            ("setSources", 0x101),
            ("setKeyboardType", 2),
        ] {
            let method = env.method_id(class, method, "(I)Landroid/view/InputDevice$Builder;")?;
            env.call_object(builder, method, &[JValue { i: value }])?;
        }
        for (method, value) in [("setName", name), ("setDescriptor", descriptor)] {
            let method = env.method_id(
                class,
                method,
                "(Ljava/lang/String;)Landroid/view/InputDevice$Builder;",
            )?;
            env.call_object(builder, method, &[JValue { l: value }])?;
        }
        let enabled =
            env.method_id(class, "setEnabled", "(Z)Landroid/view/InputDevice$Builder;")?;
        env.call_object(builder, enabled, &[JValue { z: 1 }])?;
        let set_map = env.method_id(
            class,
            "setKeyCharacterMap",
            "(Landroid/view/KeyCharacterMap;)Landroid/view/InputDevice$Builder;",
        )?;
        env.call_object(builder, set_map, &[JValue { l: map }])?;
        let build = env.method_id(class, "build", "()Landroid/view/InputDevice;")?;
        env.call_object(builder, build, &[])?
    };
    if device.is_null() {
        return None;
    }
    let data = marshal_object(env, device, "android/view/InputDevice")?;
    install_reply(&data, "__pengudroid_binder_set_input_device");
    println!("apphost: virtual keyboard installed; native character map validated");
    Some(())
}

/// Build and register the virtual Xbox 360 Controller (`deviceId = 2`,
/// Vendor `0x045e`, Product `0x028e`) via `InputDevice$Builder`.
fn build_virtual_key_character_map(env: &JniEnv) -> Option<JObject> {
    let raw = crate::keyboard::virtual_character_map_parcel();
    let parcel_class = env.find_class("android/os/Parcel")?;
    let obtain = env.static_method_id(parcel_class, "obtain", "()Landroid/os/Parcel;")?;
    let parcel = env.call_static_object(parcel_class, obtain, &[])?;
    if parcel.is_null() {
        return None;
    }
    let bytes = env.new_byte_array(raw.len() as i32)?;
    env.set_byte_array_region(bytes, 0, &raw);
    let unmarshall = env.method_id(parcel_class, "unmarshall", "([BII)V")?;
    if !env.call_void(
        parcel,
        unmarshall,
        &[
            JValue { l: bytes },
            JValue { i: 0 },
            JValue {
                i: raw.len() as i32,
            },
        ],
    ) {
        return None;
    }
    let reset = env.method_id(parcel_class, "setDataPosition", "(I)V")?;
    if !env.call_void(parcel, reset, &[JValue { i: 0 }]) {
        return None;
    }
    let map_class = env.find_class("android/view/KeyCharacterMap")?;
    let ctor = env.method_id(map_class, "<init>", "(Landroid/os/Parcel;)V")?;
    let map = env.new_object(map_class, ctor, &[JValue { l: parcel }]);
    if let Some(recycle) = env.method_id(parcel_class, "recycle", "()V") {
        let _ = env.call_void(parcel, recycle, &[]);
    }
    map.filter(|m| !m.is_null())
}

fn install_virtual_gamepad(env: &JniEnv) -> Option<()> {
    let name = env.new_string("Xbox 360 Controller");
    let descriptor = env.new_string("pengudroid:xbox360-gamepad");
    let (class, builder) = new_instance(env, "android/view/InputDevice$Builder")?;
    // SOURCE_KEYBOARD (0x101) | SOURCE_DPAD (0x201) | SOURCE_GAMEPAD (0x401) | SOURCE_JOYSTICK (0x01000010)
    const SOURCES_XBOX: i32 = 0x0100_0711;
    const SOURCE_JOYSTICK: i32 = 0x0100_0010;
    for (method, value) in [
        ("setId", 2),
        ("setGeneration", 1),
        ("setControllerNumber", 1),
        ("setVendorId", 0x045e),
        ("setProductId", 0x028e),
        ("setSources", SOURCES_XBOX),
        ("setKeyboardType", 1),
    ] {
        let m = env.method_id(class, method, "(I)Landroid/view/InputDevice$Builder;")?;
        env.call_object(builder, m, &[JValue { i: value }])?;
    }
    for (method, value) in [("setName", name), ("setDescriptor", descriptor)] {
        let m = env.method_id(
            class,
            method,
            "(Ljava/lang/String;)Landroid/view/InputDevice$Builder;",
        )?;
        env.call_object(builder, m, &[JValue { l: value }])?;
    }
    for method in ["setExternal", "setEnabled"] {
        let m = env.method_id(class, method, "(Z)Landroid/view/InputDevice$Builder;")?;
        env.call_object(builder, m, &[JValue { z: 1 }])?;
    }
    let kcm = build_virtual_key_character_map(env)?;
    let set_map = env.method_id(
        class,
        "setKeyCharacterMap",
        "(Landroid/view/KeyCharacterMap;)Landroid/view/InputDevice$Builder;",
    )?;
    env.call_object(builder, set_map, &[JValue { l: kcm }])?;
    let add_range = env.method_id(
        class,
        "addMotionRange",
        "(IIFFFFF)Landroid/view/InputDevice$Builder;",
    )?;
    for &(axis, min, max, flat, fuzz) in &[
        (0, -1.0f32, 1.0f32, 0.05f32, 0.01f32), // AXIS_X
        (1, -1.0, 1.0, 0.05, 0.01),             // AXIS_Y
        (11, -1.0, 1.0, 0.05, 0.01),            // AXIS_Z (RX)
        (14, -1.0, 1.0, 0.05, 0.01),            // AXIS_RZ (RY)
        (15, -1.0, 1.0, 0.0, 0.0),              // AXIS_HAT_X
        (16, -1.0, 1.0, 0.0, 0.0),              // AXIS_HAT_Y
        (17, 0.0, 1.0, 0.0, 0.0),               // AXIS_LTRIGGER
        (18, 0.0, 1.0, 0.0, 0.0),               // AXIS_RTRIGGER
        (22, 0.0, 1.0, 0.0, 0.0),               // AXIS_GAS
        (23, 0.0, 1.0, 0.0, 0.0),               // AXIS_BRAKE
    ] {
        env.call_object(
            builder,
            add_range,
            &[
                JValue { i: axis },
                JValue { i: SOURCE_JOYSTICK },
                JValue { f: min },
                JValue { f: max },
                JValue { f: flat },
                JValue { f: fuzz },
                JValue { f: 0.0 },
            ],
        )?;
    }
    let build = env.method_id(class, "build", "()Landroid/view/InputDevice;")?;
    let device = env.call_object(builder, build, &[])?;
    if device.is_null() {
        return None;
    }
    let data = marshal_object(env, device, "android/view/InputDevice")?;
    install_reply(&data, "__pengudroid_binder_set_gamepad_device");
    println!("apphost: virtual Xbox 360 Controller (045e:028e, id=2) installed");
    Some(())
}

/// Serialize `obj` with the framework's own `writeToParcel`.
///
/// Hand-rolling a parcel for a framework class is version-specific and fails
/// silently; asking the class to write itself keeps the layout exact.
fn marshal_object(env: &JniEnv, obj: JObject, class_name: &str) -> Option<Vec<u8>> {
    let class = env.find_class(class_name)?;
    let parcel_class = env.find_class("android/os/Parcel")?;
    let obtain = env.static_method_id(parcel_class, "obtain", "()Landroid/os/Parcel;")?;
    let parcel = env.call_static_object(parcel_class, obtain, &[])?;
    let write = env.method_id(class, "writeToParcel", "(Landroid/os/Parcel;I)V")?;
    if !env.call_void(obj, write, &[JValue { l: parcel }, JValue { i: 0 }]) {
        eprintln!("apphost: {class_name}.writeToParcel threw");
        return None;
    }
    let marshall = env.method_id(parcel_class, "marshall", "()[B")?;
    let bytes = env.call_object(parcel, marshall, &[])?;
    env.byte_array_copy(bytes)
}

/// Publish or remove the current snapshot returned for the requested sticky action.
pub(super) fn publish_sticky_broadcast(
    env: &JniEnv,
    action: &str,
    intent: Option<JObject>,
) -> Option<()> {
    let _frame = env.local_frame(16)?;
    let manager = env.find_class("android/app/IActivityManager$Stub")?;
    let code = |field: &str| {
        let id = env.static_field_id(manager, field, "I")?;
        u32::try_from(env.static_int_field(manager, id)).ok()
    };
    let legacy = code("TRANSACTION_registerReceiver")?;
    let with_feature = code("TRANSACTION_registerReceiverWithFeature")?;
    let body = if let Some(intent) = intent {
        let mut body = 1u32.to_le_bytes().to_vec();
        body.extend(marshal_object(env, intent, "android/content/Intent")?);
        body
    } else {
        Vec::new()
    };
    let setter = shim_symbol("__pengudroid_binder_set_sticky_broadcast")?;
    let setter: unsafe extern "C" fn(u32, u32, *const u8, usize, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    unsafe {
        setter(
            legacy,
            with_feature,
            action.as_ptr(),
            action.len(),
            body.as_ptr(),
            body.len(),
        )
    }
    .then_some(())
}

fn install_all_files_access_transactions(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(12)?;
    let appops_stub = env.find_class("com/android/internal/app/IAppOpsService$Stub")?;
    let activity_stub = env.find_class("android/app/IActivityManager$Stub")?;
    let appops = env.find_class("android/app/AppOpsManager")?;
    let constant = |class, name| {
        u32::try_from(env.static_int_field(class, env.static_field_id(class, name, "I")?)).ok()
    };
    let setter = shim_symbol("__pengudroid_binder_set_all_files_access_transactions")?;
    let setter: unsafe extern "C" fn(u32, u32, u32, u32, u32, u32, u32) -> bool =
        unsafe { std::mem::transmute(setter) };
    unsafe {
        setter(
            constant(appops, "OP_MANAGE_EXTERNAL_STORAGE")?,
            constant(appops_stub, "TRANSACTION_checkOperation")?,
            constant(appops_stub, "TRANSACTION_checkOperationRaw")?,
            constant(appops_stub, "TRANSACTION_checkOperationForDevice")?,
            constant(appops_stub, "TRANSACTION_checkOperationRawForDevice")?,
            constant(activity_stub, "TRANSACTION_checkPermission")?,
            constant(activity_stub, "TRANSACTION_checkPermissionForDevice")?,
        )
    }
    .then_some(())
}

/// Publish one primary, emulated storage volume for `IStorageManager.getVolumeList`.
///
/// Its directory is a real host directory under the app's data directory, so
/// Java's `File.mkdirs` and native `mkdir` both work on what
/// `getExternalFilesDir()` returns, without any path translation.
fn install_storage_volumes(env: &JniEnv, spec: &AppSpec<'_>) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let root = spec.data_dir.join("external_storage");
    std::fs::create_dir_all(&root).ok()?;
    *GUEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(spec.data_dir.to_path_buf());
    let root = root.display().to_string();
    let stub = env.find_class("android/os/storage/IStorageManager$Stub")?;
    let code = u32::try_from(env.static_int_field(
        stub,
        env.static_field_id(stub, "TRANSACTION_getVolumeList", "I")?,
    ))
    .ok()?;

    let file_class = env.find_class("java/io/File")?;
    let file_ctor = env.method_id(file_class, "<init>", "(Ljava/lang/String;)V")?;
    let path = env.new_object(
        file_class,
        file_ctor,
        &[JValue {
            l: env.new_string(&root),
        }],
    )?;
    let user_class = env.find_class("android/os/UserHandle")?;
    let user_of = env.static_method_id(user_class, "of", "(I)Landroid/os/UserHandle;")?;
    let owner = env.call_static_object(user_class, user_of, &[JValue { i: 0 }])?;
    let volume_class = env.find_class("android/os/storage/StorageVolume")?;
    let (id, description, state) = (
        env.new_string("emulated;0"),
        env.new_string("Internal shared storage"),
        env.new_string("mounted"),
    );
    let flag = |value: bool| JValue { z: value as u8 };
    // primary, removable, emulated, [externallyManaged,] allowMassStorage.
    let flags = [
        flag(true),
        flag(false),
        flag(true),
        flag(false),
        flag(false),
    ];
    let mut volume = None;
    for (signature, flag_count) in [
        ("(Ljava/lang/String;Ljava/io/File;Ljava/io/File;Ljava/lang/String;ZZZZZJLandroid/os/UserHandle;Ljava/util/UUID;Ljava/lang/String;Ljava/lang/String;)V", 5),
        ("(Ljava/lang/String;Ljava/io/File;Ljava/io/File;Ljava/lang/String;ZZZZJLandroid/os/UserHandle;Ljava/util/UUID;Ljava/lang/String;Ljava/lang/String;)V", 4),
    ] {
        let Some(ctor) = env.method_id(volume_class, "<init>", signature) else { env.exception_check(); continue };
        let mut args = vec![JValue { l: id }, JValue { l: path }, JValue { l: path }, JValue { l: description }];
        args.extend(if flag_count == 5 { flags.to_vec() } else { vec![flags[0], flags[1], flags[2], flags[4]] });
        args.extend([JValue { j: 0 }, JValue { l: owner }, JValue { l: std::ptr::null_mut() },
            JValue { l: std::ptr::null_mut() }, JValue { l: state }]);
        volume = env.new_object(volume_class, ctor, &args);
        if volume.is_some() { break; }
    }
    let volume = volume?;
    let array = env.new_object_array(1, volume_class, std::ptr::null_mut())?;
    env.set_object_array_element(array, 0, volume);
    let parcel_class = env.find_class("android/os/Parcel")?;
    let obtain = env.static_method_id(parcel_class, "obtain", "()Landroid/os/Parcel;")?;
    let parcel = env.call_static_object(parcel_class, obtain, &[])?;
    let write = env.method_id(
        parcel_class,
        "writeTypedArray",
        "([Landroid/os/Parcelable;I)V",
    )?;
    if !env.call_void(parcel, write, &[JValue { l: array }, JValue { i: 0 }]) {
        return None;
    }
    let marshall = env.method_id(parcel_class, "marshall", "()[B")?;
    let bytes = env.byte_array_copy(env.call_object(parcel, marshall, &[])?)?;
    let setter = shim_symbol("__pengudroid_binder_set_storage_volumes")?;
    let setter: unsafe extern "C" fn(u32, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    if !unsafe { setter(code, bytes.as_ptr(), bytes.len()) } {
        return None;
    }
    println!(
        "apphost: primary storage volume {root} (getVolumeList = {code}, {} bytes)",
        bytes.len()
    );
    Some(())
}

/// Publish the host's network as Android's active network.
///
/// With no `IConnectivityManager` answers, `getActiveNetworkInfo()` is null,
/// so Unity's `Application.internetReachability` reports `NotReachable` and
/// games refuse to connect even though sockets work (Genshin Impact: "No
/// network access, Code -9905" right after a successful login). The objects
/// are the framework's own, marshalled by its own Parcel code: one connected,
/// validated, unmetered Wi-Fi network. Returns whether the active network and
/// the separate `WifiInfo` compatibility reply were installed, respectively.
fn install_connectivity(env: &JniEnv) -> Option<(bool, bool)> {
    let _frame = env.local_frame(64)?;
    let stub = env.find_class("android/net/IConnectivityManager$Stub")?;
    let code = |name: &str| -> Option<u32> {
        let field = env.static_field_id(stub, &format!("TRANSACTION_{name}"), "I");
        if field.is_none() {
            env.exception_check();
        }
        u32::try_from(env.static_int_field(stub, field?)).ok()
    };
    let parcel_class = env.find_class("android/os/Parcel")?;
    let obtain = env.static_method_id(parcel_class, "obtain", "()Landroid/os/Parcel;")?;
    let write_int = env.method_id(parcel_class, "writeInt", "(I)V")?;
    let marshall = env.method_id(parcel_class, "marshall", "()[B")?;
    let parcelable = env.find_class("android/os/Parcelable")?;
    let write_to = env.method_id(parcelable, "writeToParcel", "(Landroid/os/Parcel;I)V")?;
    // `readTypedObject` on the proxy side: presence word, then the object.
    let typed = |object: JObject| -> Option<Vec<u8>> {
        let parcel = env.call_static_object(parcel_class, obtain, &[])?;
        env.call_void(parcel, write_int, &[JValue { i: 1 }]);
        if !env.call_void(object, write_to, &[JValue { l: parcel }, JValue { i: 0 }]) {
            return None;
        }
        env.byte_array_copy(env.call_object(parcel, marshall, &[])?)
    };

    // NetworkInfo(TYPE_WIFI, 0, "WIFI", ""), CONNECTED and available.
    let info_class = env.find_class("android/net/NetworkInfo")?;
    let info_ctor = env.method_id(
        info_class,
        "<init>",
        "(IILjava/lang/String;Ljava/lang/String;)V",
    )?;
    let info = env.new_object(
        info_class,
        info_ctor,
        &[
            JValue { i: 1 },
            JValue { i: 0 },
            JValue {
                l: env.new_string("WIFI"),
            },
            JValue {
                l: env.new_string(""),
            },
        ],
    )?;
    let state_class = env.find_class("android/net/NetworkInfo$DetailedState")?;
    let connected = env.static_object_field(
        state_class,
        env.static_field_id(
            state_class,
            "CONNECTED",
            "Landroid/net/NetworkInfo$DetailedState;",
        )?,
    );
    let set_state = env.method_id(
        info_class,
        "setDetailedState",
        "(Landroid/net/NetworkInfo$DetailedState;Ljava/lang/String;Ljava/lang/String;)V",
    )?;
    env.call_void(
        info,
        set_state,
        &[
            JValue { l: connected },
            JValue {
                l: std::ptr::null_mut(),
            },
            JValue {
                l: std::ptr::null_mut(),
            },
        ],
    );
    if let Some(set_available) = env.method_id(info_class, "setIsAvailable", "(Z)V") {
        env.call_void(info, set_available, &[JValue { z: 1 }]);
    }

    let network_class = env.find_class("android/net/Network")?;
    let network_ctor = env.method_id(network_class, "<init>", "(I)V")?;
    let network = env.new_object(network_class, network_ctor, &[JValue { i: 100 }])?;

    let caps_class = env.find_class("android/net/NetworkCapabilities")?;
    let caps = env.new_object(caps_class, env.method_id(caps_class, "<init>", "()V")?, &[])?;
    let add_transport = env.method_id(
        caps_class,
        "addTransportType",
        "(I)Landroid/net/NetworkCapabilities;",
    )?;
    let add_capability = env.method_id(
        caps_class,
        "addCapability",
        "(I)Landroid/net/NetworkCapabilities;",
    )?;
    env.call_object(caps, add_transport, &[JValue { i: 1 }]); // TRANSPORT_WIFI
                                                              // INTERNET, NOT_METERED, NOT_RESTRICTED, TRUSTED, NOT_VPN, VALIDATED,
                                                              // NOT_ROAMING, FOREGROUND, NOT_CONGESTED, NOT_SUSPENDED.
    for capability in [12, 11, 13, 14, 15, 16, 18, 19, 20, 21] {
        env.call_object(caps, add_capability, &[JValue { i: capability }]);
    }
    for (setter, kbps) in [
        ("setLinkUpstreamBandwidthKbps", 100_000),
        ("setLinkDownstreamBandwidthKbps", 100_000),
    ] {
        if let Some(m) = env.method_id(caps_class, setter, "(I)Landroid/net/NetworkCapabilities;") {
            env.call_object(caps, m, &[JValue { i: kbps }]);
        }
    }

    let link_class = env.find_class("android/net/LinkProperties")?;
    let link = env.new_object(link_class, env.method_id(link_class, "<init>", "()V")?, &[])?;
    if let Some(set_name) = env.method_id(link_class, "setInterfaceName", "(Ljava/lang/String;)V") {
        env.call_void(
            link,
            set_name,
            &[JValue {
                l: env.new_string("wlan0"),
            }],
        );
    }

    // `registerNetworkCallback`/`requestNetwork` keep the callback only when
    // the service hands back a NetworkRequest. Without one, the later
    // `unregisterNetworkCallback` throws "NetworkCallback was not registered"
    // (Chromium does this when the last WebView goes away: Genshin crashed
    // right after its login pages closed). New Messenger callbacks receive an
    // initial onAvailable; legacy monitor receivers are dispatched after
    // Activity.onResume through their LoadedApk ReceiverDispatcher.
    let request_builder = env.find_class("android/net/NetworkRequest$Builder")?;
    let builder = env.new_object(
        request_builder,
        env.method_id(request_builder, "<init>", "()V")?,
        &[],
    )?;
    if let Some(add) = env.method_id(
        request_builder,
        "addCapability",
        "(I)Landroid/net/NetworkRequest$Builder;",
    ) {
        env.call_object(builder, add, &[JValue { i: 12 }]);
    }
    let request = env.call_object(
        builder,
        env.method_id(request_builder, "build", "()Landroid/net/NetworkRequest;")?,
        &[],
    )?;
    let request_bytes = typed(request)?;

    // ConnectivityService sends an initial CALLBACK_AVAILABLE through the
    // Messenger registered by ConnectivityManager. Build a real Message and
    // Bundle with the framework so its private Parcel layout stays correct.
    let callback_message = (|| -> Option<Vec<u8>> {
        let message_class = env.find_class("android/os/Message")?;
        let message = env.call_static_object(
            message_class,
            env.static_method_id(message_class, "obtain", "()Landroid/os/Message;")?,
            &[],
        )?;
        let what = env.field_id(message_class, "what", "I")?;
        env.set_int_field(message, what, 2); // CALLBACK_AVAILABLE
        if let Some(arg1) = env.field_id(message_class, "arg1", "I") {
            env.set_int_field(message, arg1, 0); // not blocked
        }
        let (_, data) = new_instance(env, "android/os/Bundle")?;
        let bundle_class = env.find_class("android/os/Bundle")?;
        let put = env.method_id(
            bundle_class,
            "putParcelable",
            "(Ljava/lang/String;Landroid/os/Parcelable;)V",
        )?;
        for (key, value) in [
            ("NetworkRequest", request),
            ("Network", network),
            ("NetworkCapabilities", caps),
            ("LinkProperties", link),
        ] {
            env.call_void(
                data,
                put,
                &[
                    JValue {
                        l: env.new_string(key),
                    },
                    JValue { l: value },
                ],
            );
        }
        env.call_void(
            message,
            env.method_id(message_class, "setData", "(Landroid/os/Bundle;)V")?,
            &[JValue { l: data }],
        );
        typed(message)
    })();
    if let Some(bytes) = callback_message {
        let setter = shim_symbol("__pengudroid_binder_set_connectivity_callback")?;
        let setter: unsafe extern "C" fn(*const u8, usize) -> bool =
            unsafe { std::mem::transmute(setter) };
        if unsafe { setter(bytes.as_ptr(), bytes.len()) } {
            println!("apphost: initial NetworkCallback.onAvailable message installed");
        }
    }

    // The legacy receiver path is independent of NetworkCallback. Only
    // filters requesting this action receive the connectivity snapshot.
    let connectivity_broadcast = (|| {
        let action = "android.net.conn.CONNECTIVITY_CHANGE";
        let class = env.find_class("android/content/Intent")?;
        let ctor = env.method_id(class, "<init>", "(Ljava/lang/String;)V")?;
        let intent = env.new_object(class, ctor, &[JValue { l: env.new_string(action) }])?;
        publish_sticky_broadcast(env, action, Some(intent))
    })();
    if connectivity_broadcast.is_some() {
        println!("apphost: sticky CONNECTIVITY_CHANGE reply installed");
    }

    let info_bytes = typed(info)?;
    let network_bytes = typed(network)?;
    let caps_bytes = typed(caps)?;
    let link_bytes = typed(link)?;
    // `Network[]` from writeTypedArray: length, then one typed element.
    let all_networks = {
        let mut bytes = 1i32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&network_bytes);
        bytes
    };
    let setter = shim_symbol("__pengudroid_binder_set_reply")?;
    let setter: unsafe extern "C" fn(*const u8, usize, u32, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    // A disconnected WifiInfo is legal even when the guest has Internet via
    // its host. Return the framework default rather than null; do not expose
    // the host's network identifiers, addresses, or control over its radio.
    let wifi_info = (|| {
        let stub = env.find_class("android/net/wifi/IWifiManager$Stub")?;
        let field = env.static_field_id(stub, "TRANSACTION_getConnectionInfo", "I")?;
        let code = u32::try_from(env.static_int_field(stub, field)).ok()?;
        let (_, info) = new_instance(env, "android/net/wifi/WifiInfo")?;
        let reply = typed(info)?;
        let service = b"wifi";
        unsafe { setter(service.as_ptr(), service.len(), code, reply.as_ptr(), reply.len()) }
            .then_some(())
    })();
    if wifi_info.is_some() {
        println!("apphost: default WifiInfo reply installed");
    }

    let mut installed = Vec::new();
    for (name, body) in [
        ("getActiveNetworkInfo", &info_bytes),
        ("getActiveNetworkInfoForUid", &info_bytes),
        ("getNetworkInfo", &info_bytes),
        ("getNetworkInfoForUid", &info_bytes),
        ("getActiveNetwork", &network_bytes),
        ("getActiveNetworkForUid", &network_bytes),
        ("getNetworkCapabilities", &caps_bytes),
        ("getLinkProperties", &link_bytes),
        ("getActiveLinkProperties", &link_bytes),
        ("getAllNetworks", &all_networks),
        ("isActiveNetworkMetered", &0i32.to_le_bytes().to_vec()),
        ("requestNetwork", &request_bytes),
        ("listenForNetwork", &request_bytes),
        ("pendingRequestForNetwork", &request_bytes),
        ("pendingListenForNetwork", &request_bytes),
    ] {
        let Some(code) = code(name) else { continue };
        let service = b"connectivity";
        if unsafe {
            setter(
                service.as_ptr(),
                service.len(),
                code,
                body.as_ptr(),
                body.len(),
            )
        } {
            installed.push(name);
        }
    }
    println!(
        "apphost: active network published (Wi-Fi, validated): {}",
        installed.join(", ")
    );
    Some((!installed.is_empty(), wifi_info.is_some()))
}

/// Deliver the initial sticky CONNECTIVITY_CHANGE to registered receivers that
// explicitly expose `getExpectedAction()` (the monitor-receiver pattern used
// by PSB). LoadedApk retains the real ReceiverDispatcher objects, so this runs
// the ordinary BroadcastReceiver.onReceive on the main thread without a raw
// IIntentReceiver Binder roundtrip. The receiver itself queries the published
// ConnectivityManager state; no online/offline result is invented here.
fn deliver_connectivity_receivers(env: &JniEnv, loaded_apk: JObject) -> Option<usize> {
    let _frame = env.local_frame(128)?;
    let apk_class = env.find_class("android/app/LoadedApk")?;
    let receivers = env.object_field(
        loaded_apk,
        env.field_id(apk_class, "mReceivers", "Landroid/util/ArrayMap;")?,
    );
    if receivers.is_null() {
        return Some(0);
    }
    let map_class = env.find_class("android/util/ArrayMap")?;
    let size = env.method_id(map_class, "size", "()I")?;
    let value_at = env.method_id(map_class, "valueAt", "(I)Ljava/lang/Object;")?;
    let dispatcher_class = env.find_class("android/app/LoadedApk$ReceiverDispatcher")?;
    let receiver_field = env.field_id(
        dispatcher_class,
        "mReceiver",
        "Landroid/content/BroadcastReceiver;",
    )?;
    let context_field = env.field_id(dispatcher_class, "mContext", "Landroid/content/Context;")?;
    let (_, intent) = new_instance(env, "android/content/Intent")?;
    let intent_class = env.find_class("android/content/Intent")?;
    env.call_object(
        intent,
        env.method_id(
            intent_class,
            "setAction",
            "(Ljava/lang/String;)Landroid/content/Intent;",
        )?,
        &[JValue {
            l: env.new_string("android.net.conn.CONNECTIVITY_CHANGE"),
        }],
    )?;
    let receiver_base = env.find_class("android/content/BroadcastReceiver")?;
    let on_receive = env.method_id(
        receiver_base,
        "onReceive",
        "(Landroid/content/Context;Landroid/content/Intent;)V",
    )?;
    let mut delivered = 0usize;
    let outer_count = env.call_int(receivers, size, &[])?;
    for outer in 0..outer_count {
        let inner = env.call_object(receivers, value_at, &[JValue { i: outer }])?;
        if inner.is_null() {
            continue;
        }
        let inner_count = env.call_int(inner, size, &[])?;
        for index in 0..inner_count {
            let dispatcher = env.call_object(inner, value_at, &[JValue { i: index }])?;
            if dispatcher.is_null() {
                continue;
            }
            let receiver = env.object_field(dispatcher, receiver_field);
            if receiver.is_null() {
                continue;
            }
            let class = env.object_class(receiver)?;
            // Most BroadcastReceivers do not expose this monitor-specific
            // method. Skipping them avoids delivering an unrelated action.
            let Some(expected) =
                env.method_id_quiet(class, "getExpectedAction", "()Ljava/lang/String;")
            else {
                continue;
            };
            let action = env.call_object(receiver, expected, &[])?;
            if env.get_string(action).as_deref() != Some("android.net.conn.CONNECTIVITY_CHANGE") {
                continue;
            }
            let context = env.object_field(dispatcher, context_field);
            if context.is_null() {
                continue;
            }
            if !env.call_void(
                receiver,
                on_receive,
                &[JValue { l: context }, JValue { l: intent }],
            ) {
                env.describe_exception();
                return None;
            }
            delivered += 1;
        }
    }
    if delivered != 0 {
        println!(
            "apphost: delivered initial CONNECTIVITY_CHANGE to {delivered} registered receiver(s)"
        );
    }
    Some(delivered)
}

/// Hand a serialized reply to the binder broker.
fn install_reply(data: &[u8], symbol: &str) {
    // SAFETY: the shim is loaded in this process; the symbol takes a plain
    // pointer/length pair and copies the bytes.
    unsafe {
        let name = std::ffi::CString::new(symbol).ok();
        let Some(name) = name else { return };
        let sym = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
        if sym.is_null() {
            eprintln!("apphost: binder broker does not export {symbol}");
            return;
        }
        let install: unsafe extern "C" fn(*const u8, usize) = std::mem::transmute(sym);
        install(data.as_ptr(), data.len());
        println!(
            "apphost: installed a {} byte reply for {symbol}",
            data.len()
        );
    }
}

/// Run on a newly spawned native thread only. Local JNI handles are never
/// returned to the caller; detach after releasing worker frames, even on unwind.
pub(crate) fn with_attached_worker<T>(vm: usize, work: impl FnOnce(&JniEnv) -> Option<T>) -> Option<T> {
    struct Detach(*mut c_void);
    impl Drop for Detach {
        fn drop(&mut self) {
            // SAFETY: this thread attached to this VM below. Invocation
            // interface slot 5 is DetachCurrentThread on both ARM ABIs.
            unsafe {
                let table = *(self.0 as *const *const *const c_void);
                let detach: unsafe extern "C" fn(*mut c_void) -> i32 =
                    std::mem::transmute(*table.add(5));
                detach(self.0);
            }
        }
    }
    let vm = vm as *mut c_void;
    let env = attach_current_thread(vm)?;
    let _detach = Detach(vm);
    work(&env)
}

// Only global references cross the thread boundary. The owner remains on
// the main thread through publication and joins even on an earlier bind error.
struct SigningJob<'a> {
    env: &'a JniEnv,
    task: Option<crate::launcher::StartupJob<Option<[usize; 2]>>>,
    refs: Option<[usize; 2]>,
}

impl<'a> SigningJob<'a> {
    fn start(env: &'a JniEnv, spec: &AppSpec<'_>) -> Option<Self> {
        if !crate::launcher::parallel_startup() {
            return None;
        }
        let vm = env.get_java_vm()? as usize;
        let apk = spec.apk.to_path_buf();
        let sdk = spec.target_sdk;
        let task = crate::launcher::StartupJob::start("android.verify_app_signature", move || {
            with_attached_worker(vm, |worker| {
                let (info, signatures) = parse_apk_signing(worker, &apk, sdk)?;
                let info = worker.new_global_ref(info)?;
                let Some(signatures) = worker.new_global_ref(signatures) else {
                    worker.delete_global_ref(info);
                    return None;
                };
                Some([info as usize, signatures as usize])
            })
        })?;
        Some(Self { env, task: Some(task), refs: None })
    }

    fn result(&mut self) -> Option<(JObject, JObject)> {
        if let Some(task) = self.task.take() {
            self.refs = task.wait("android.wait_app_signature").flatten();
        }
        self.refs.map(|[info, sigs]| (info as JObject, sigs as JObject))
    }
}

impl Drop for SigningJob<'_> {
    fn drop(&mut self) {
        if let Some((info, signatures)) = self.result() {
            self.env.delete_global_ref(info);
            self.env.delete_global_ref(signatures);
        }
    }
}

/// Verify the real signing certificate chain with Android's own APK verifier.
/// No placeholder certificate is used when verification succeeds.
fn parse_apk_signing(env: &JniEnv, apk: &Path, target_sdk: i32) -> Option<(JObject, JObject)> {
    let input_class = env.find_class("android/content/pm/parsing/result/ParseTypeImpl")?;
    let input = env.call_static_object(
        input_class,
        env.static_method_id(
            input_class,
            "forDefaultParsing",
            "()Landroid/content/pm/parsing/result/ParseTypeImpl;",
        )?,
        &[],
    )?;
    let verifier = env.find_class("android/util/apk/ApkSignatureVerifier")?;
    let minimum = env.call_static_int(
        verifier,
        env.static_method_id(
            verifier,
            "getMinimumSignatureSchemeVersionForTargetSdk",
            "(I)I",
        )?,
        &[JValue { i: target_sdk }],
    )?;
    let result = env.call_static_object(
        verifier,
        env.static_method_id(
            verifier,
            "verify",
            "(Landroid/content/pm/parsing/result/ParseInput;Ljava/lang/String;I)Landroid/content/pm/parsing/result/ParseResult;",
        )?,
        &[
            JValue { l: input },
            JValue { l: env.new_string(&apk.display().to_string()) },
            JValue { i: minimum },
        ],
    )?;
    let result_class = env.find_class("android/content/pm/parsing/result/ParseResult")?;
    let is_error = env.method_id(result_class, "isError", "()Z")?;
    let error_message = env.method_id(result_class, "getErrorMessage", "()Ljava/lang/String;")?;
    if env.call_boolean(result, is_error, &[])? {
        let message = env.call_object(result, error_message, &[])?;
        eprintln!(
            "apphost: APK signature verification failed: {:?}",
            env.get_string(message)
        );
        // Never publish unverified certificates or placeholder signatures.
        return None;
    }
    let details = env.call_object(
        result,
        env.method_id(result_class, "getResult", "()Ljava/lang/Object;")?,
        &[],
    )?;
    let details_class = env.find_class("android/content/pm/SigningDetails")?;
    let signatures = env.call_object(
        details,
        env.method_id(
            details_class,
            "getSignatures",
            "()[Landroid/content/pm/Signature;",
        )?,
        &[],
    )?;
    if signatures.is_null() || env.array_length(signatures) == 0 {
        return None;
    }
    let scheme = env.call_int(
        details,
        env.method_id(details_class, "getSignatureSchemeVersion", "()I")?,
        &[],
    )?;
    let info_class = env.find_class("android/content/pm/SigningInfo")?;
    let info = env.new_object(
        info_class,
        env.method_id(
            info_class,
            "<init>",
            "(Landroid/content/pm/SigningDetails;)V",
        )?,
        &[JValue { l: details }],
    )?;
    println!(
        "apphost: verified {} embedded APK signing certificate(s), scheme {scheme}",
        env.array_length(signatures)
    );
    // GET_SIGNATURES predates key rotation and exposes the oldest signer
    // in the verified lineage. SigningInfo retains the complete history.
    let history = env.call_object(
        info,
        env.method_id(info_class, "getSigningCertificateHistory", "()[Landroid/content/pm/Signature;")?,
        &[],
    )?;
    let legacy = if env.array_length(history) > 1 {
        let first = env.array_get(history, 0);
        let class = env.find_class("android/content/pm/Signature")?;
        env.new_object_array(1, class, first)?
    } else {
        signatures
    };
    Some((info, legacy))
}

/// Answer the `IPackageManager` queries `handleBindApplication` makes.
///
/// `LoadedApk.initializeJavaContextClassLoader()` asks for the app's
/// `PackageInfo` and throws "is package not installed?" when it is null; a few
/// lines later `handleBindApplication` asks for the `ApplicationInfo` and
/// dereferences `metaData` on the result. There is no package manager here, so
/// both answers are built from the `ApplicationInfo` we already have.
fn install_package_manager_replies(
    env: &JniEnv,
    app_info: JObject,
    spec: &AppSpec<'_>,
    mut signing: Option<SigningJob<'_>>,
    archive: Option<&Archive>,
) -> bool {
    if install_service_info_replies(env, app_info, spec).is_none() {
        eprintln!("apphost: could not publish manifest ServiceInfo metadata");
    }
    if install_service_query_replies(env, app_info, spec).is_none() {
        eprintln!("apphost: could not publish manifest service intent filters");
    }
    for kind in [ViewReply::Scheme, ViewReply::BrowsableQuery] {
        if install_view_replies(env, app_info, spec, kind).is_none() {
            eprintln!("apphost: could not publish manifest activity VIEW replies ({kind:?})");
        }
    }
    let package = spec.package;
    let Some(pi_class) = env.find_class("android/content/pm/PackageInfo") else {
        eprintln!("apphost: PackageInfo not found");
        return false;
    };
    let pi = if let Some(parsed) = archive {
        parsed.package
    } else {
        let Some(ctor) = env.method_id(pi_class, "<init>", "()V") else {
            return false;
        };
        let Some(pi) = env.new_object(pi_class, ctor, &[]) else {
            eprintln!("apphost: cannot allocate PackageInfo");
            return false;
        };
        if let Some(id) = env.field_id(pi_class, "packageName", "Ljava/lang/String;") {
            env.set_object_field(pi, id, env.new_string(package));
        }
        if let Some(id) = env.field_id(
            pi_class,
            "applicationInfo",
            "Landroid/content/pm/ApplicationInfo;",
        ) {
            env.set_object_field(pi, id, app_info);
        }
        // The real manifest values, not a placeholder: apps compare `versionName`
        // against a server-advertised minimum and refuse to start when it is older.
        if let (Some(version), Some(id)) = (spec.version_name, env.field_id(pi_class, "versionName", "Ljava/lang/String;")) {
            env.set_object_field(pi, id, env.new_string(version));
        }
        if let Some(set) = env.method_id(pi_class, "setLongVersionCode", "(J)V") {
            env.call_void(pi, set, &[JValue { j: spec.long_version_code }]);
        }
        if let Some(names) = spec.split_names {
            if let Some(id) = env.field_id(pi_class, "splitNames", "[Ljava/lang/String;") {
                if let Some(arr) = env.string_array(names) {
                    env.set_object_field(pi, id, arr);
                }
            }
        }
        pi
    };
    // Never use signing fields supplied by an archive-only parse.
    let Some(legacy) = env.field_id(pi_class, "signatures", "[Landroid/content/pm/Signature;") else {
        return false;
    };
    let Some(modern) = env.field_id(pi_class, "signingInfo", "Landroid/content/pm/SigningInfo;") else {
        return false;
    };
    let result = match signing.as_mut() {
        Some(job) => job.result(),
        None => {
            let _span = crate::launcher::launch_span("android.verify_app_signature");
            parse_apk_signing(env, spec.apk, spec.target_sdk)
        }
    };
    let (signing, signatures) = result.unwrap_or((std::ptr::null_mut(), std::ptr::null_mut()));
    env.set_object_field(pi, legacy, signatures);
    env.set_object_field(pi, modern, signing);
    if package_query::publish(env, pi).is_none() {
        eprintln!("apphost: could not publish PackageManager query variants; check shim ABI");
        return false;
    }
    install_install_source_reply(env);
    if install_package_installer_transactions(env).is_none() {
        env.describe_exception();
        eprintln!("apphost: PackageInstaller session queries unavailable");
    } else if spec.package == "ru.vk.store" && install_rustore_export(env).is_none() {
        env.describe_exception();
        eprintln!("apphost: RuStore APK export unavailable; installer remains read-only");
    }
    true
}

fn install_rustore_export(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(20)?;
    let downloads = std::env::var("PENGUDROID_RUSTORE_DOWNLOADS").ok()?;
    let bridge = env.load_embedded_class(
        include_bytes!("../../../runtime/rustore/classes.dex"),
        "org.pengudroid.runtime.RuStoreExport",
    )?;
    let install = env.static_method_id(bridge, "install", "(Ljava/lang/String;)V")?;
    let path = env.new_string_utf16(&downloads)?;
    if !env.call_static_void(bridge, install, &[JValue { l: path }]) {
        return None;
    }
    println!("apphost: RuStore export-only installer enabled");
    Some(())
}

/// ApplicationPackageManager constructs PackageInstaller with a non-null
/// IPackageInstaller even when the caller only wants to inspect sessions.
fn install_package_installer_transactions(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(4)?;
    let manager = env.find_class("android/content/pm/IPackageManager$Stub")?;
    let installer = env.find_class("android/content/pm/IPackageInstaller$Stub")?;
    let code = |class, name| {
        u32::try_from(env.static_int_field(class, env.static_field_id(class, name, "I")?)).ok()
    };
    let setter = shim_symbol("__pengudroid_binder_set_package_installer_transactions")?;
    let setter: unsafe extern "C" fn(u32, u32, u32, u32, u32, u32, u32) -> bool =
        unsafe { std::mem::transmute(setter) };
    unsafe {
        setter(
            code(manager, "TRANSACTION_getPackageInstaller")?,
            code(installer, "TRANSACTION_getAllSessions")?,
            code(installer, "TRANSACTION_getMySessions")?,
            code(installer, "TRANSACTION_getStagedSessions")?,
            code(installer, "TRANSACTION_getSessionInfo")?,
            code(installer, "TRANSACTION_registerCallback")?,
            code(installer, "TRANSACTION_unregisterCallback")?,
        )
    }
    .then_some(())
}

/// Answer PackageManager.getInstallSourceInfo with the APK's hosted origin.
/// MAX queries this while OneMeApplication is being created; an absent package
/// reply otherwise becomes NameNotFoundException and aborts application bind.
fn install_install_source_reply(env: &JniEnv) -> Option<()> {
    let stub = env.find_class("android/content/pm/IPackageManager$Stub")?;
    let field = env.static_field_id(stub, "TRANSACTION_getInstallSourceInfo", "I")?;
    let code = u32::try_from(env.static_int_field(stub, field)).ok()?;
    let class = env.find_class("android/content/pm/InstallSourceInfo")?;
    let ctor = env.method_id(
        class,
        "<init>",
        "(Ljava/lang/String;Landroid/content/pm/SigningInfo;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;I)V",
    )?;
    let installer = env.new_string("pengudroid");
    let info = env.new_object(
        class,
        ctor,
        &[
            JValue {
                l: std::ptr::null_mut(),
            },
            JValue {
                l: std::ptr::null_mut(),
            },
            JValue {
                l: std::ptr::null_mut(),
            },
            JValue { l: installer },
            JValue {
                l: std::ptr::null_mut(),
            }, // updateOwnerPackageName
            JValue { i: 0 }, // PACKAGE_SOURCE_LOCAL_FILE
        ],
    )?;
    let body = marshal_object(env, info, "android/content/pm/InstallSourceInfo")?;
    let setter = shim_symbol("__pengudroid_binder_set_reply")?;
    let setter: unsafe extern "C" fn(*const u8, usize, u32, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    let service = b"package";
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
    println!("apphost: InstallSourceInfo reply installed (transaction {code})");
    Some(())
}

/// Firebase discovers its registrars through ComponentDiscoveryService's
/// ServiceInfo.metaData, before any service instance is actually started.
fn install_service_info_replies(env: &JniEnv, app_info: JObject, spec: &AppSpec<'_>) -> Option<()> {
    publish_service_info_replies(env, app_info, spec.package, spec.services)
}

fn publish_service_info_replies(
    env: &JniEnv,
    app_info: JObject,
    package: &str,
    services: &[crate::apk::Component],
) -> Option<()> {
    let stub = env.find_class("android/content/pm/IPackageManager$Stub")?;
    let field = env.static_field_id(stub, "TRANSACTION_getServiceInfo", "I")?;
    let code = u32::try_from(env.static_int_field(stub, field)).ok()?;
    let symbol = shim_symbol("__pengudroid_binder_set_service_entry_v2")?;
    let publish: unsafe extern "C" fn(u32, *const u8, usize, *const u8, usize, bool) =
        unsafe { std::mem::transmute(symbol) };
    for service in services {
        let _frame = env.local_frame(32)?;
        let info = manifest_service_info(env, app_info, package, service)?;
        let bytes = marshal_object(env, info, "android/content/pm/ServiceInfo")?;
        unsafe {
            publish(
                code,
                service.name.as_ptr(),
                service.name.len(),
                bytes.as_ptr(),
                bytes.len(),
                service.isolated_process,
            )
        };
    }
    println!(
        "apphost: published {} manifest ServiceInfo entries",
        services.len()
    );
    Some(())
}

fn manifest_service_info(
    env: &JniEnv,
    app_info: JObject,
    package: &str,
    service: &crate::apk::Component,
) -> Option<JObject> {
    let (class, info) = new_instance(env, "android/content/pm/ServiceInfo")?;
    let application = env.find_class("android/content/pm/ApplicationInfo")?;
    let field = env.field_id(application, "processName", "Ljava/lang/String;")?;
    let inherited = env.get_string_utf16(env.object_field(app_info, field));
    let process = service.process.as_deref().or(inherited.as_deref()).unwrap_or(package);
    for (name, value) in [("name", service.name.as_str()), ("packageName", package), ("processName", process)] {
        let field = env.field_id(class, name, "Ljava/lang/String;")?;
        env.set_object_field(info, field, env.new_string(value));
    }
    let field = env.field_id(class, "applicationInfo", "Landroid/content/pm/ApplicationInfo;")?;
    env.set_object_field(info, field, app_info);
    for (name, value) in [("enabled", service.enabled), ("exported", service.exported)] {
        env.set_boolean_field(info, env.field_id(class, name, "Z")?, value);
    }
    if service.isolated_process {
        let flag = env.static_field_id(class, "FLAG_ISOLATED_PROCESS", "I")?;
        env.set_int_field(info, env.field_id(class, "flags", "I")?, env.static_int_field(class, flag));
    }
    if let Some(bundle) = build_meta_bundle(env, &service.meta) {
        let field = env.field_id(class, "metaData", "Landroid/os/Bundle;")?;
        env.set_object_field(info, field, bundle);
    }
    Some(info)
}

/// Media3 and other clients discover their own services by manifest action.
/// Build real framework ResolveInfos; they are used only for the hosted package.
fn install_service_query_replies(env: &JniEnv, app_info: JObject, spec: &AppSpec<'_>) -> Option<()> {
    let mut by_action = std::collections::BTreeMap::<&str, Vec<_>>::new();
    for service in spec.services.iter().filter(|service| service.enabled) {
        for action in &service.service_actions {
            by_action.entry(action).or_default().push(service);
        }
    }
    if by_action.is_empty() {
        return Some(());
    }
    let _frame = env.local_frame(32)?;
    let stub = env.find_class("android/content/pm/IPackageManager$Stub")?;
    let field = env.static_field_id(stub, "TRANSACTION_queryIntentServices", "I")?;
    let code = u32::try_from(env.static_int_field(stub, field)).ok()?;
    let symbol = shim_symbol("__pengudroid_binder_set_service_query")?;
    let publish: unsafe extern "C" fn(u32, *const u8, usize, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(symbol) };
    let ri_class = env.find_class("android/content/pm/ResolveInfo")?;
    let ri_ctor = env.method_id(ri_class, "<init>", "()V")?;
    let ri_service = env.field_id(ri_class, "serviceInfo", "Landroid/content/pm/ServiceInfo;")?;
    let slice_class = env.find_class("android/content/pm/ParceledListSlice")?;
    let slice_ctor = env.method_id(slice_class, "<init>", "(Ljava/util/List;)V")?;
    let list_class = env.find_class("java/util/ArrayList")?;
    let list_ctor = env.method_id(list_class, "<init>", "()V")?;
    let add = env.method_id(list_class, "add", "(Ljava/lang/Object;)Z")?;
    for (action, services) in by_action {
        let _frame = env.local_frame(8)?;
        let list = env.new_object(list_class, list_ctor, &[])?;
        for service in services {
            let _frame = env.local_frame(24)?;
            let info = manifest_service_info(env, app_info, spec.package, service)?;
            let resolve = env.new_object(ri_class, ri_ctor, &[])?;
            env.set_object_field(resolve, ri_service, info);
            if env.call_boolean(list, add, &[JValue { l: resolve }]) != Some(true) {
                return None;
            }
        }
        let slice = env.new_object(slice_class, slice_ctor, &[JValue { l: list }])?;
        let bytes = marshal_object(env, slice, "android/content/pm/ParceledListSlice")?;
        if !unsafe { publish(code, action.as_ptr(), action.len(), bytes.as_ptr(), bytes.len()) } {
            return None;
        }
    }
    Some(())
}

#[derive(Clone, Copy, Debug)]
enum ViewReply {
    Scheme,
    BrowsableQuery,
}

/// Publish real ResolveInfos for unambiguous default VIEW handlers.
/// Multi-handler filters need Android's resolver/priority logic; do not guess.
fn install_view_replies(
    env: &JniEnv,
    app_info: JObject,
    spec: &AppSpec<'_>,
    kind: ViewReply,
) -> Option<()> {
    let mut handlers = std::collections::BTreeMap::<&str, Option<&crate::apk::Component>>::new();
    for activity in spec.activities.iter().filter(|activity| activity.enabled) {
        let targets = match kind {
            ViewReply::Scheme => &activity.default_view_schemes,
            ViewReply::BrowsableQuery => &activity.browsable_view_uris,
        };
        for target in targets {
            handlers
                .entry(target)
                .and_modify(|handler| {
                    if handler.is_some_and(|old| !std::ptr::eq(old, activity)) {
                        *handler = None;
                    }
                })
                .or_insert(Some(activity));
        }
    }
    if !handlers.values().any(Option::is_some) {
        return Some(());
    }
    let _frame = env.local_frame(32)?;
    let stub = env.find_class("android/content/pm/IPackageManager$Stub")?;
    let (transaction, symbol) = match kind {
        ViewReply::Scheme => (
            "TRANSACTION_resolveIntent",
            "__pengudroid_binder_set_view_scheme_reply",
        ),
        ViewReply::BrowsableQuery => (
            "TRANSACTION_queryIntentActivities",
            "__pengudroid_binder_set_browsable_query",
        ),
    };
    let field = env.static_field_id(stub, transaction, "I")?;
    let code = u32::try_from(env.static_int_field(stub, field)).ok()?;
    let symbol = shim_symbol(symbol)?;
    let publish: unsafe extern "C" fn(u32, *const u8, usize, *const u8, usize, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(symbol) };
    let mut count = 0;
    for (target, handler) in handlers {
        let Some(activity) = handler else { continue };
        let _frame = env.local_frame(24)?;
        let (class, info) = new_instance(env, "android/content/pm/ActivityInfo")?;
        for (field, value) in [
            ("name", activity.name.as_str()),
            ("packageName", spec.package),
            ("processName", activity.process.as_deref().unwrap_or(spec.process_name)),
        ] {
            let id = env.field_id(class, field, "Ljava/lang/String;")?;
            env.set_object_field(info, id, env.new_string(value));
        }
        let id = env.field_id(class, "applicationInfo", "Landroid/content/pm/ApplicationInfo;")?;
        env.set_object_field(info, id, app_info);
        env.set_boolean_field(info, env.field_id(class, "enabled", "Z")?, true);
        env.set_boolean_field(info, env.field_id(class, "exported", "Z")?, activity.exported);
        if let Some(theme) = activity.theme {
            env.set_int_field(info, env.field_id(class, "theme", "I")?, theme as i32);
        }
        let changes = env.field_id(class, "configChanges", "I")?;
        env.set_int_field(info, changes, activity.config_changes as i32);
        if let Some(orientation) = activity.screen_orientation {
            env.set_int_field(info, env.field_id(class, "screenOrientation", "I")?, orientation);
        }
        let (class, resolve) = new_instance(env, "android/content/pm/ResolveInfo")?;
        let id = env.field_id(class, "activityInfo", "Landroid/content/pm/ActivityInfo;")?;
        env.set_object_field(resolve, id, info);
        env.set_boolean_field(resolve, env.field_id(class, "isDefault", "Z")?, true);
        // IntentFilter.MATCH_CATEGORY_{SCHEME,HOST,PATH} | MATCH_ADJUSTMENT_NORMAL.
        let category = match kind {
            ViewReply::Scheme => 0x20_0000,
            ViewReply::BrowsableQuery => {
                let (_, authority_and_path) = target.split_once("://")?;
                if authority_and_path.contains('/') { 0x50_0000 } else { 0x30_0000 }
            }
        };
        env.set_int_field(resolve, env.field_id(class, "match", "I")?, category | 0x8000);
        let bytes = match kind {
            ViewReply::Scheme => marshal_object(env, resolve, "android/content/pm/ResolveInfo")?,
            ViewReply::BrowsableQuery => {
                let (list_class, list) = new_instance(env, "java/util/ArrayList")?;
                let add = env.method_id(list_class, "add", "(Ljava/lang/Object;)Z")?;
                if !env.call_boolean(list, add, &[JValue { l: resolve }])? {
                    return None;
                }
                let slice = env.find_class("android/content/pm/ParceledListSlice")?;
                let ctor = env.method_id(slice, "<init>", "(Ljava/util/List;)V")?;
                let result = env.new_object(slice, ctor, &[JValue { l: list }])?;
                marshal_object(env, result, "android/content/pm/ParceledListSlice")?
            }
        };
        if !unsafe {
            publish(
                code,
                target.as_ptr(),
                target.len(),
                activity.name.as_ptr(),
                activity.name.len(),
                bytes.as_ptr(),
                bytes.len(),
            )
        } {
            return None;
        }
        count += 1;
    }
    println!("apphost: published {count} manifest VIEW {kind:?} replies (transaction {code})");
    Some(())
}

/// Install the platform singletons `system_server` normally creates.
///
/// These framework initializers only *hold* their manager object;
/// `SystemServer` sets it once during boot and nothing creates it lazily. The
/// framework dereferences them unconditionally, so without this a
/// `MediaSession` cannot be constructed (NewPipe's `PlayerService.onCreate`
/// dies), `TelephonyManager.getITelephony` NPEs (ExoPlayer's
/// `DefaultBandwidthMeter` dies in `onStartCommand`), and NfcAdapter cannot
/// even query ServiceManager. The initializer does not create an NFC service:
/// if the Aurora bridge could not publish an adapter, getDefaultAdapter()
/// returns null as on an Android device without NFC.
fn install_platform_service_managers(env: &JniEnv) {
    install_platform_singleton(
        env,
        "android/media/MediaFrameworkPlatformInitializer",
        "android/media/MediaServiceManager",
        "setMediaServiceManager",
    );
    install_platform_singleton(
        env,
        "android/telephony/TelephonyFrameworkInitializer",
        "android/os/TelephonyServiceManager",
        "setTelephonyServiceManager",
    );
    install_platform_singleton(
        env,
        "android/nfc/NfcFrameworkInitializer",
        "android/nfc/NfcServiceManager",
        "setNfcServiceManager",
    );
}

fn install_platform_singleton(
    env: &JniEnv,
    initializer_name: &str,
    manager_name: &str,
    setter: &str,
) {
    let Some(initializer) = env.find_class(initializer_name) else {
        eprintln!("apphost: {initializer_name} not found");
        return;
    };
    let Some(manager_class) = env.find_class(manager_name) else {
        eprintln!("apphost: {manager_name} not found");
        return;
    };
    let Some(ctor) = env.method_id(manager_class, "<init>", "()V") else {
        eprintln!("apphost: {manager_name}() missing");
        return;
    };
    let Some(manager) = env.new_object(manager_class, ctor, &[]) else {
        eprintln!("apphost: new {manager_name}() threw");
        return;
    };
    let Some(set) = env.static_method_id(initializer, setter, &format!("(L{manager_name};)V"))
    else {
        eprintln!("apphost: {setter} not found");
        return;
    };
    if env.call_static_void(initializer, set, &[JValue { l: manager }]) {
        println!("apphost: installed {manager_name}");
    } else {
        eprintln!("apphost: {setter} threw");
    }
}

/// Install the replies the display stack needs.
///
/// `ContextImpl.getDisplayNoVerify()` asks `ResourcesManager` for the default
/// display, which goes through `DisplayManagerGlobal.getCompatibleDisplay` ->
/// `IDisplayManager.getDisplayInfo`. With no display service the reply is
/// empty, `getDisplayInfo` returns null and `Activity.setContentView` NPEs on
/// `Display.getDisplayId()`. The `DisplayInfo` is marshalled by the framework
/// itself so the layout matches this build.
fn install_display_replies(env: &JniEnv, enumerate_display: bool) {
    let Some(info_class) = env.find_class("android/view/DisplayInfo") else {
        eprintln!("apphost: DisplayInfo not found");
        return;
    };
    let Some((_, info)) = new_instance(env, "android/view/DisplayInfo") else {
        eprintln!("apphost: cannot allocate DisplayInfo");
        return;
    };
    let set_int = |field: &str, value: i32| {
        if let Some(id) = env.field_id(info_class, field, "I") {
            env.set_int_field(info, id, value);
        }
    };
    let set_str = |field: &str, value: &str| {
        if let Some(id) = env.field_id(info_class, field, "Ljava/lang/String;") {
            env.set_object_field(info, id, env.new_string(value));
        }
    };
    set_int("displayId", 0);
    set_str("name", "PenguDroid");
    set_str("uniqueId", "local:0");
    for field in [
        "appWidth",
        "appHeight",
        "logicalWidth",
        "logicalHeight",
        "largestNominalAppWidth",
        "largestNominalAppHeight",
        "smallestNominalAppWidth",
        "smallestNominalAppHeight",
    ] {
        set_int(
            field,
            if field.contains("Height") {
                surface_h()
            } else {
                surface_w()
            },
        );
    }
    // `DisplayInfo` has no `densityDpi` field in this build; the density is
    // derived from the logical size and the display metrics.
    // `Display.getRealMetrics()` reads `logicalDensityDpi`, and a zero there
    // makes `DisplayMetrics.density` zero — which turns
    // `ThreadedRenderer.setLightCenter`'s `zRatio` into Infinity and aborts the
    // first traversal with "lightZ must be a finite positive".
    set_int("logicalDensityDpi", density_dpi());
    // Display.STATE_ON = 2, Surface.ROTATION_0 = 0. For the Camera2 probe,
    // report the hosted display as virtual so HWUI uses Android's local SDR
    // overlay properties instead of asking for a physical HWC overlay table.
    set_int("state", 2);
    set_int("committedState", 2);
    set_int("type", if enumerate_display { 5 } else { 1 });
    set_int("rotation", 0);
    set_int("modeId", 1);
    // `DisplayInfo.getDefaultMode()` resolves `defaultModeId`, *not* `modeId`.
    // Leaving it at 0 makes `findMode(0)` throw "Unable to locate mode 0" the
    // first time an app asks `Display.getSupportedRefreshRates()` — which is
    // exactly what Roblox's lifecycle observer does on activity post-create.
    set_int("defaultModeId", 1);
    set_int("userPreferredModeId", 1);
    // `DisplayInfo.getDefaultMode()` reads
    // `supportedModes`; an empty array makes `findMode` throw
    // "Unable to locate mode 1".
    let mode = (|| -> Option<()> {
        let class = env.find_class("android/view/Display$Mode")?;
        // This constructor is present in the pinned API-37 framework source.
        let ctor = env.method_id(class, "<init>", "(IIIF)V")?;
        let mode = env.new_object(
            class,
            ctor,
            &[
                JValue { i: 1 },
                JValue { i: surface_w() },
                JValue { i: surface_h() },
                JValue { f: 60.0 },
            ],
        )?;
        let modes = env.new_object_array(1, class, std::ptr::null_mut())?;
        env.set_object_array_element(modes, 0, mode);
        let field = env.field_id(info_class, "supportedModes", "[Landroid/view/Display$Mode;")?;
        env.set_object_field(info, field, modes);
        Some(())
    })();
    if mode.is_none() {
        eprintln!("apphost: required Android 17 Display.Mode contract missing");
        return;
    }
    set_int("layerStack", 0);
    set_int("displayGroupId", 0);
    set_int("colorMode", 0);
    // Android 17 adds `DisplayInfo.frameRateVelocityMapping`.
    // `Display.getFrameRateVelocityMapping()` calls `List.isEmpty()` on it
    // unconditionally, so a null field turns every `View.updateDisplayListIfDirty`
    // during a fling into a NullPointerException that aborts the traversal. The
    // observed `List.isEmpty()` invoke-interface fixes the declared type as
    // `java.util.List`; an empty list is also the truthful answer for a synthetic
    // display with `hasArrSupport = false` and a fixed 60 Hz mode.
    let velocity = (|| -> Option<()> {
        let class = env.find_class("java/util/ArrayList")?;
        let ctor = env.method_id(class, "<init>", "()V")?;
        let list = env.new_object(class, ctor, &[])?;
        let field = env.field_id(info_class, "frameRateVelocityMapping", "Ljava/util/List;")?;
        env.set_object_field(info, field, list);
        Some(())
    })();
    if velocity.is_none() {
        eprintln!("apphost: required Android 17 DisplayInfo.frameRateVelocityMapping (java.util.List) contract missing");
        return;
    }

    if let Some(data) = marshal_object(env, info, "android/view/DisplayInfo") {
        install_reply(&data, "__pengudroid_binder_set_display_info");
        if install_wifi_display_status(env).is_none() {
            env.exception_clear();
            eprintln!("apphost: could not install IDisplayManager.getWifiDisplayStatus reply");
        }
        if enumerate_display && install_display_ids(env).is_none() {
            env.exception_clear();
            eprintln!("apphost: could not install IDisplayManager.getDisplayIds reply");
        }
    }
}

fn install_display_reply(env: &JniEnv, method: &str, body: &[u8]) -> Option<()> {
    let _frame = env.local_frame(8)?;
    let stub = env.find_class("android/hardware/display/IDisplayManager$Stub")?;
    let field = env.static_field_id(stub, &format!("TRANSACTION_{method}"), "I")?;
    let code = u32::try_from(env.static_int_field(stub, field)).ok()?;
    let setter = shim_symbol("__pengudroid_binder_set_reply")?;
    let setter: unsafe extern "C" fn(*const u8, usize, u32, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(setter) };
    let service = b"display";
    if !unsafe { setter(service.as_ptr(), service.len(), code, body.as_ptr(), body.len()) } {
        return None;
    }
    println!("apphost: installed IDisplayManager.{method} reply (transaction {code})");
    Some(())
}

/// MediaRouter reads the Wi-Fi display status even for local playback.
/// The framework's default status reports FEATURE_STATE_UNAVAILABLE and
/// an empty display list. A null result aborts MediaRouteButton construction.
fn install_wifi_display_status(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(16)?;
    let class = "android/hardware/display/WifiDisplayStatus";
    let (_, status) = new_instance(env, class)?;
    let mut body = 1u32.to_ne_bytes().to_vec(); // AIDL typed object present
    body.extend(marshal_object(env, status, class)?);
    install_display_reply(env, "getWifiDisplayStatus", &body)
}

/// The probe enumerates the same enabled default display as getDisplayInfo.
fn install_display_ids(env: &JniEnv) -> Option<()> {
    // Java AIDL int[]: element count followed by DEFAULT_DISPLAY (0).
    let body = [1i32.to_le_bytes(), 0i32.to_le_bytes()].concat();
    install_display_reply(env, "getDisplayIds", &body)
}

/// Install what the window session needs.
///
/// `ViewRootImpl.setView` calls `IWindowManager.openSession` and then
/// `IWindowSession.addToDisplayAsUser`. With no window manager the session is
/// null and `addView` throws "Adding window failed". The reply itself is built
/// in the shim (it carries a file descriptor, which `Parcel.marshall()` cannot
/// express); all the host has to supply is `InsetsState.SIZE`, because
/// `ViewRootImpl` passes an `InsetsSourceControl[SIZE]` as the
/// `out InsetsSourceControl[]` argument and the AIDL proxy insists on an exact
/// length match.
fn install_window_replies(env: &JniEnv) {
    surface_view::install();
    install_window_session_codes(env);
    install_window_relayout_result(env);
    install_resized_payload(env);
}

/// Semantic ids the shim uses for ``IWindowSession`` methods.
///
/// Keep in sync with the ``WS_*`` constants in
/// `crates/pengudroid-shim/src/binder.rs`.
const WINDOW_SESSION_METHODS: &[(&str, u32)] = &[
    ("addToDisplay", 1),
    ("addToDisplayAsUser", 2),
    ("remove", 3),
    ("relayout", 4),
    ("relayout2", 5),
    ("relayoutAsync", 6),
    ("relayoutAsync2", 7),
    ("outOfMemory", 8),
    ("setInsets", 9),
    ("finishDrawing", 10),
    ("onRectangleOnScreenRequested", 13),
    ("getWindowId", 14),
    ("pokeDrawLock", 15),
    ("updateTapExcludeRegion", 17),
    ("updateInputChannel", 18),
    ("clearTouchableRegion", 19),
    ("cancelDraw", 20),
    ("moveFocusToAdjacentWindow", 21),
    ("grantInputChannel", 22),
    ("updateRequestedVisibleTypes", 23),
];

/// Install the loaded framework's generated `IWindowSession$Stub` codes.
///
/// The numeric codes moved between releases (Android 17 inserted
/// `relayout2`/`relayoutAsync2` and dropped `prepareToReplaceWindows` and
/// `setInTouchMode`), so they are read from the class that will actually run
/// instead of being hard-coded. Missing contracts remain unregistered; the
/// shim never substitutes transaction numbers from another framework.
fn install_window_session_codes(env: &JniEnv) {
    let Some(stub) = env.find_class("android/view/IWindowSession$Stub") else {
        eprintln!("apphost: IWindowSession$Stub not found");
        return;
    };
    let mut pairs: Vec<u32> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for (name, id) in WINDOW_SESSION_METHODS {
        let field_name = format!("TRANSACTION_{name}");
        let Some(field) = env.static_field_id(stub, &field_name, "I") else {
            continue;
        };
        let code = env.static_int_field(stub, field);
        if code <= 0 {
            continue;
        }
        pairs.push(code as u32);
        pairs.push(*id);
        names.push(format!("{name}={code}"));
    }
    if pairs.is_empty() {
        eprintln!("apphost: no IWindowSession transaction codes found");
        return;
    }
    println!("apphost: IWindowSession codes [{}]", names.join(", "));
    let Some(f) = shim_symbol("__pengudroid_binder_set_window_session_codes") else {
        eprintln!("apphost: shim does not export the window session code setter");
        return;
    };
    let f: unsafe extern "C" fn(*const u32, usize) -> bool = unsafe { std::mem::transmute(f) };
    if unsafe { f(pairs.as_ptr(), pairs.len()) } {
        println!(
            "apphost: installed {} window session codes",
            pairs.len() / 2
        );
    } else {
        eprintln!("apphost: the shim rejected the window session code table");
    }
}

/// Install a marshalled Android 17 `WindowRelayoutResult`.
///
/// API 37 replaced the four separate `relayout`/`addToDisplay` out-parameters
/// with this one parcelable
/// (`core/java/android/view/WindowRelayoutResult.java`, pinned revision
/// `94b4c16`). Writing it by hand would hard-code five nested framework
/// layouts, so the host lets each object serialize itself and hands the bytes
/// over.
/// Persistent system-bar state returned by every window relayout. Manual
/// WindowInsets dispatch updates the current view immediately, but only this
/// InsetsState survives activity navigation and DecorView replacement.
fn build_window_insets_state(env: &JniEnv) -> Option<JObject> {
    let (state_class, state) = new_instance(env, "android/view/InsetsState")?;
    let rect_class = env.find_class("android/graphics/Rect")?;
    let rect_ctor = env.method_id(rect_class, "<init>", "(IIII)V")?;
    let display = env.new_object(
        rect_class,
        rect_ctor,
        &[
            JValue { i: 0 },
            JValue { i: 0 },
            JValue { i: surface_w() },
            JValue { i: surface_h() },
        ],
    )?;
    let set_display =
        env.method_id(state_class, "setDisplayFrame", "(Landroid/graphics/Rect;)V")?;
    if !env.call_void(state, set_display, &[JValue { l: display }]) {
        return None;
    }
    let get_source = env.method_id(
        state_class,
        "getOrCreateSource",
        "(II)Landroid/view/InsetsSource;",
    )?;
    let source_class = env.find_class("android/view/InsetsSource")?;
    let create_id = env.static_method_id(source_class, "createId", "(Ljava/lang/Object;II)I")?;
    let set_source_visible =
        env.method_id(source_class, "setVisible", "(Z)Landroid/view/InsetsSource;")?;
    let types = env.find_class("android/view/WindowInsets$Type")?;
    let status_type = env.call_static_int(
        types,
        env.static_method_id(types, "statusBars", "()I")?,
        &[],
    )?;
    let ime_type = env.call_static_int(types, env.static_method_id(types, "ime", "()I")?, &[])?;
    let cutout_type = env.call_static_int(types, env.static_method_id(types, "displayCutout", "()I")?, &[])?;
    let top = hosted_top_insets();
    let ime_height = ime_inset_height();
    for (kind, top, bottom, visible) in [
        (status_type, 0, top.max_status, top.status > 0),
        (cutout_type, 0, top.cutout, top.cutout > 0),
        (ime_type, surface_h() - ime_height, surface_h(), ime_height > 0),
    ] {
        let id = env.call_static_int(
            source_class,
            create_id,
            &[
                JValue {
                    l: std::ptr::null_mut(),
                },
                JValue { i: 0 },
                JValue { i: kind },
            ],
        )?;
        let source = env.call_object(state, get_source, &[JValue { i: id }, JValue { i: kind }])?;
        let frame = env.new_object(
            rect_class,
            rect_ctor,
            &[
                JValue { i: 0 },
                JValue { i: top },
                JValue { i: surface_w() },
                JValue { i: bottom },
            ],
        )?;
        let set_frame_rect = env.method_id(
            source_class,
            "setFrame",
            "(Landroid/graphics/Rect;)Landroid/view/InsetsSource;",
        )?;
        env.call_object(source, set_frame_rect, &[JValue { l: frame }])?;
        env.call_object(
            source,
            set_source_visible,
            &[JValue {
                z: u8::from(visible),
            }],
        )?;
    }
    Some(state)
}

fn build_window_relayout_result(env: &JniEnv, insets: JObject) -> Option<JObject> {
    let (class, result) = new_instance(env, "android/view/WindowRelayoutResult")?;
    let frames = build_client_window_frames(env)?;
    let field = env.field_id(class, "frames", "Landroid/window/ClientWindowFrames;")?;
    env.set_object_field(result, field, frames);
    let field = env.field_id(class, "insetsState", "Landroid/view/InsetsState;")?;
    env.set_object_field(result, field, insets);
    if std::env::var_os("PENGUDROID_QT_ROTATE").is_some() {
        let field = env.field_id(class, "mergedConfiguration", "Landroid/util/MergedConfiguration;")?;
        let merged = env.object_field(result, field);
        let merged_class = env.find_class("android/util/MergedConfiguration")?;
        let set = env.method_id(
            merged_class, "setGlobalConfiguration", "(Landroid/content/res/Configuration;)V",
        )?;
        let config = new_configuration(env)?;
        if merged.is_null() || !env.call_void(merged, set, &[JValue { l: config }]) {
            return None;
        }
        // A hosted task fills the guest viewport and is not embedded. Without
        // this Android 17 reuses the previous task bounds after a display move.
        let (info_class, info) = new_instance(env, "android/window/ActivityWindowInfo")?;
        let frames_class = env.find_class("android/window/ClientWindowFrames")?;
        let bounds = env.object_field(frames, env.field_id(
            frames_class, "displayFrame", "Landroid/graphics/Rect;",
        )?);
        let set_bounds = env.method_id(
            info_class, "set", "(ZLandroid/graphics/Rect;Landroid/graphics/Rect;)V",
        )?;
        if bounds.is_null() || !env.call_void(info, set_bounds, &[
            JValue { z: 0 }, JValue { l: bounds }, JValue { l: bounds },
        ]) {
            return None;
        }
        let field = env.field_id(class, "activityWindowInfo", "Landroid/window/ActivityWindowInfo;")?;
        env.set_object_field(result, field, info);
    }
    Some(result)
}

fn install_window_relayout_result(env: &JniEnv) {
    let _ = update_window_relayout_result(env, true);
}

fn update_window_relayout_result(env: &JniEnv, verbose: bool) -> Option<JObject> {
    let insets = build_window_insets_state(env)?;
    let Some(result) = build_window_relayout_result(env, insets) else {
        eprintln!("apphost: required Android 17 WindowRelayoutResult contract missing");
        return Some(insets);
    };
    let Some(bytes) = marshal_object(env, result, "android/view/WindowRelayoutResult") else {
        eprintln!("apphost: WindowRelayoutResult.marshall failed");
        return Some(insets);
    };
    if verbose {
        println!(
            "apphost: WindowRelayoutResult parcel ({} bytes), persistent top={}px ime={}px",
            bytes.len(),
            hosted_top_insets().height(),
            ime_inset_height()
        );
    }
    install_reply(&bytes, "__pengudroid_binder_set_window_relayout_result");
    Some(insets)
}

/// Build the `ClientWindowFrames` the window manager reports for a window.
fn build_client_window_frames(env: &JniEnv) -> Option<JObject> {
    let rect_class = env.find_class("android/graphics/Rect")?;
    let frames_class = env.find_class("android/window/ClientWindowFrames")?;
    let ctor = env.method_id(frames_class, "<init>", "()V")?;
    let frames = env.new_object(frames_class, ctor, &[])?;
    // `Rect(int left, int top, int right, int bottom)`.
    let rect_ctor = env.method_id(rect_class, "<init>", "(IIII)V")?;
    for name in ["frame", "displayFrame", "parentFrame", "attachedFrame"] {
        let f = env.field_id(frames_class, name, "Landroid/graphics/Rect;")?;
        let rect = env.new_object(
            rect_class,
            rect_ctor,
            &[
                JValue { i: 0 },
                JValue { i: 0 },
                JValue { i: surface_w() },
                JValue { i: surface_h() },
            ],
        )?;
        env.set_object_field(frames, f, rect);
    }
    if let Some(f) = env.field_id(frames_class, "compatScale", "F") {
        env.set_float_field(frames, f, 1.0);
    }
    Some(frames)
}

/// Android 17 IWindow.aidl: resized(WindowRelayoutResult, reportDraw,
/// forceLayout, displayId, syncWithBuffers, dragResizing). The framework owns
/// serialization of every nested parcelable; no earlier callback layout exists.
fn window_resized_payload(env: &JniEnv) -> Option<Vec<u8>> {
    let result = build_window_relayout_result(env, build_window_insets_state(env)?)?;
    let class = env.find_class("android/os/Parcel")?;
    let obtain = env.static_method_id(class, "obtain", "()Landroid/os/Parcel;")?;
    let parcel = env.call_static_object(class, obtain, &[])?;
    let recycle = env.method_id(class, "recycle", "()V")?;
    let bytes = (|| -> Option<Vec<u8>> {
        let typed = env.method_id(class, "writeTypedObject", "(Landroid/os/Parcelable;I)V")?;
        let boolean = env.method_id(class, "writeBoolean", "(Z)V")?;
        let integer = env.method_id(class, "writeInt", "(I)V")?;
        if !env.call_void(parcel, typed, &[JValue { l: result }, JValue { i: 0 }])
            || !env.call_void(parcel, boolean, &[JValue { z: 1 }]) // reportDraw
            || !env.call_void(parcel, boolean, &[JValue { z: 1 }]) // forceLayout
            || !env.call_void(parcel, integer, &[JValue { i: 0 }]) // default display
            || !env.call_void(parcel, boolean, &[JValue { z: 0 }]) // syncWithBuffers
            || !env.call_void(parcel, boolean, &[JValue { z: 0 }])
        {
            return None;
        } // dragResizing
        let marshall = env.method_id(class, "marshall", "()[B")?;
        let bytes = env.call_object(parcel, marshall, &[])?;
        env.byte_array_copy(bytes)
    })();
    env.call_void(parcel, recycle, &[]);
    bytes
}

/// Decode with the real API-37 CREATOR; a matching hand-written Rust parser
/// could otherwise conceal a shifted nested parcelable or callback argument.
fn probe_window_resized_payload(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let raw = window_resized_payload(env)?;
    let class = env.find_class("android/os/Parcel")?;
    let obtain = env.static_method_id(class, "obtain", "()Landroid/os/Parcel;")?;
    let parcel = env.call_static_object(class, obtain, &[])?;
    let recycle = env.method_id(class, "recycle", "()V")?;
    let result = (|| -> Option<()> {
        let bytes = env.new_byte_array(raw.len() as i32)?;
        env.set_byte_array_region(bytes, 0, &raw);
        let unmarshall = env.method_id(class, "unmarshall", "([BII)V")?;
        let reset = env.method_id(class, "setDataPosition", "(I)V")?;
        if !env.call_void(
            parcel,
            unmarshall,
            &[
                JValue { l: bytes },
                JValue { i: 0 },
                JValue {
                    i: raw.len() as i32,
                },
            ],
        ) || !env.call_void(parcel, reset, &[JValue { i: 0 }])
        {
            return None;
        }
        let result_class = env.find_class("android/view/WindowRelayoutResult")?;
        let creator_field =
            env.static_field_id(result_class, "CREATOR", "Landroid/os/Parcelable$Creator;")?;
        let creator = env.static_object_field(result_class, creator_field);
        let read = env.method_id(
            class,
            "readTypedObject",
            "(Landroid/os/Parcelable$Creator;)Ljava/lang/Object;",
        )?;
        let decoded = env.call_object(parcel, read, &[JValue { l: creator }])?;
        if decoded.is_null() {
            return None;
        }
        let boolean = env.method_id(class, "readBoolean", "()Z")?;
        let integer = env.method_id(class, "readInt", "()I")?;
        let remaining = env.method_id(class, "dataAvail", "()I")?;
        if !env.call_boolean(parcel, boolean, &[])?
            || !env.call_boolean(parcel, boolean, &[])?
            || env.call_int(parcel, integer, &[])? != 0
            || env.call_boolean(parcel, boolean, &[])?
            || env.call_boolean(parcel, boolean, &[])?
            || env.call_int(parcel, remaining, &[])? != 0
        {
            return None;
        }
        println!("window: API-37 resized parcel typed result and flags passed");
        Some(())
    })();
    env.call_void(parcel, recycle, &[]);
    result
}

fn install_resized_payload(env: &JniEnv) {
    match window_resized_payload(env) {
        Some(bytes) => {
            install_reply(&bytes, "__pengudroid_binder_set_resized_payload");
            println!(
                "apphost: Android 17 IWindow.resized payload ({} bytes)",
                bytes.len()
            );
        }
        None => eprintln!("apphost: required Android 17 IWindow.resized contract missing"),
    }
}

/// Resolve a symbol exported by the preloaded shim.
pub(super) fn shim_symbol(name: &str) -> Option<*mut std::ffi::c_void> {
    let c = std::ffi::CString::new(name).ok()?;
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c.as_ptr()) };
    if p.is_null() {
        eprintln!("apphost: shim symbol {name} not found");
        None
    } else {
        Some(p)
    }
}

/// Drive Maliit from the app's own `InputMethodManager` traffic.
///
/// With the broker answering `IInputMethodManager`, every focus change the
/// framework performs arrives as `startInputOrWindowGainedFocus`, carrying
/// the new `EditorInfo.inputType` and the window's `softInputMode`. Explicit
/// show/hide goes via `InsetsController` and `IWindowSession` on API 37.
static FRAMEWORK_IME_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn focus_wants_ime(input_type: i32, soft_input_mode: i32) -> bool {
    const STATE_MASK: i32 = 0x0f;
    const STATE_HIDDEN: i32 = 2;
    const STATE_ALWAYS_HIDDEN: i32 = 3;
    input_type > 0 && !matches!(soft_input_mode & STATE_MASK, STATE_HIDDEN | STATE_ALWAYS_HIDDEN)
}

/// The physical IME lives on the host. Mirror its visibility in the Android
/// controller as well as dispatching insets to the view: otherwise an app's
/// hide request is a no-op (PHASE_CLIENT_ALREADY_HIDDEN). Seed both masks so a
/// later app request is reported, without echoing this host update to Binder.
fn sync_ime_insets_controller(env: &JniEnv, root: JObject, visible: bool) -> Option<()> {
    const IME: i32 = 1 << 3; // WindowInsets.Type.ime()
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let get = env.method_id(root_class, "getInsetsController", "()Landroid/view/InsetsController;")?;
    let controller = env.call_object(root, get, &[])?;
    if controller.is_null() {
        return None;
    }
    let class = env.find_class("android/view/InsetsController")?;
    for name in ["mRequestedVisibleTypes", "mReportedRequestedVisibleTypes"] {
        let field = env.field_id(class, name, "I")?;
        let old = env.int_field(controller, field);
        let next = if visible { old | IME } else { old & !IME };
        if next != old {
            env.set_int_field(controller, field, next);
        }
    }
    Some(())
}

fn apply_framework_ime_state() {
    let Some(take) = shim_symbol("__pengudroid_binder_take_ime_event_v2") else { return };
    // SAFETY: the shim exports this exact signature.
    let take: unsafe extern "C" fn(*mut i32) -> i32 = unsafe { std::mem::transmute(take) };
    loop {
        let mut event = [0i32; 3];
        // SAFETY: `event` is three writable words.
        if unsafe { take(event.as_mut_ptr()) } != 0 {
            return;
        }
        let (wants_visible, reason) = match event {
            [0, input_type, soft_input_mode] => (
                focus_wants_ime(input_type, soft_input_mode),
                format!("input_type={input_type} soft_input_mode={soft_input_mode:#x}"),
            ),
            [1, visible, _] => (visible != 0, "requested insets visibility".into()),
            _ => continue,
        };
        // Once the framework drives the IME, our own focus poller must not fight it.
        FRAMEWORK_IME_ACTIVE.store(true, std::sync::atomic::Ordering::Release);
        let Some(symbol) = shim_symbol("pengudroid_set_ime_state") else {
            return;
        };
        // SAFETY: the shim exports this exact signature.
        let set_ime: unsafe extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(symbol) };
        let shown = unsafe { set_ime(i32::from(wants_visible)) } == 1;
        println!(
            "apphost: framework ime state {reason} -> {}{}",
            if wants_visible { "show" } else { "hide" },
            if shown { "" } else { " (unchanged)" }
        );
        note_ime_request(wants_visible);
    }
}

/// `PENGUDROID_DUMP_IME_AIDL=1`: print the AIDL transaction codes of the
/// input-method interfaces from the framework that is actually loaded, so
/// the broker can answer `IInputMethodManager` with the right codes.
fn dump_ime_aidl(env: &JniEnv) {
    let _frame = env.local_frame(64);
    let Some(class_class) = env.find_class("java/lang/Class") else {
        return;
    };
    let Some(get_fields) = env.method_id(class_class, "getFields", "()[Ljava/lang/reflect/Field;")
    else {
        return;
    };
    let Some(field_class) = env.find_class("java/lang/reflect/Field") else {
        return;
    };
    let get_name = env.method_id(field_class, "getName", "()Ljava/lang/String;");
    let get_int = env.method_id(field_class, "getInt", "(Ljava/lang/Object;)I");
    let get_type = env.method_id(field_class, "getType", "()Ljava/lang/Class;");
    let class_name = env.method_id(class_class, "getName", "()Ljava/lang/String;");
    let for_name = env.static_method_id(
        class_class,
        "forName",
        "(Ljava/lang/String;)Ljava/lang/Class;",
    );
    let get_declared = env.method_id(
        class_class,
        "getDeclaredFields",
        "()[Ljava/lang/reflect/Field;",
    );
    let _ = get_declared;
    for name in [
        "com.android.internal.view.IInputMethodManager$Stub$Proxy",
        "com.android.internal.inputmethod.IInputMethodClient$Stub$Proxy",
        "com.android.internal.inputmethod.IInputMethodSession$Stub$Proxy",
    ] {
        // `Class.forName` resolves through the boot class path, which is
        // where the framework's internal interfaces live.
        let class = for_name
            .and_then(|m| {
                env.call_static_object(class_class, m, &[JValue { l: env.new_string(name) }])
            })
            .filter(|c| !c.is_null())
            .map(|c| c as JClass);
        let Some(class) = class else {
            println!("ime-aidl: {name} not found");
            env.describe_exception();
            continue;
        };
        // `TRANSACTION_*` constants live as private static fields of the
        // generated proxy; read them through reflection.
        let Some(fields) = get_declared.and_then(|m| env.call_object(class, m, &[])) else {
            env.describe_exception();
            continue;
        };
        let mut rows = Vec::new();
        for i in 0..env.array_length(fields) {
            let field = env.object_array_element(fields, i);
            if field.is_null() {
                continue;
            }
            let Some(n) = get_name.and_then(|m| env.call_object(field, m, &[])) else {
                continue;
            };
            let Some(n) = env.get_string(n) else { continue };
            let Some(t) = get_type
                .and_then(|m| env.call_object(field, m, &[]))
                .and_then(|t| class_name.and_then(|m| env.call_object(t, m, &[])))
                .and_then(|t| env.get_string(t))
            else {
                continue;
            };
            if std::env::var_os("PENGUDROID_DUMP_IME_AIDL_VERBOSE").is_some() {
                println!("ime-aidl:   field {name}.{n} : {t}");
            }
            if n.starts_with("TRANSACTION_") {
                if let Some(v) = get_int.and_then(|m| env.call_int(field, m, &[JValue { l: class }])) {
                    rows.push((v, n));
                }
            } else if t == "int" {
                if let Some(v) = get_int.and_then(|m| env.call_int(field, m, &[JValue { l: class }])) {
                    println!("ime-aidl: {name} {n} = {v}");
                }
            }
        }
        rows.sort();
        println!("ime-aidl: {name} transactions ({}):", rows.len());
        for (v, n) in rows {
            println!("ime-aidl:   {v} {n}");
        }
    }
}

/// Fill `list` with a `ProviderInfo` for every `<provider>` in the manifest.
///
/// `ActivityThread.installContentProviders` walks this list and calls
/// `provider.attachInfo()` + `provider.onCreate()` for each entry, which is how
/// `androidx.startup.InitializationProvider` gets to run its initializers.
fn install_provider_list(env: &JniEnv, list: JObject, app_info: JObject, spec: &AppSpec<'_>, archive: Option<&Archive>) {
    if spec.providers.is_empty() {
        return;
    }
    let Some(list_class) = env.find_class("java/util/List") else {
        return;
    };
    let Some(add) = env.method_id(list_class, "add", "(Ljava/lang/Object;)Z") else {
        return;
    };
    let Some(pi_class) = env.find_class("android/content/pm/ProviderInfo") else {
        return;
    };
    let Some(app_field) = env.field_id(
        pi_class, "applicationInfo", "Landroid/content/pm/ApplicationInfo;",
    ) else {
        return;
    };
    let mut added = 0usize;
    for provider in spec.providers {
        let Some(_frame) = env.local_frame(32) else { return };
        let info = if let Some(parsed) = archive {
            let Some(info) = parsed.provider(env, &provider.name) else { continue };
            info
        } else {
            let Some((_, info)) = new_instance(env, "android/content/pm/ProviderInfo") else {
                continue;
            };
            if let Some(id) = env.field_id(pi_class, "name", "Ljava/lang/String;") {
                env.set_object_field(info, id, env.new_string(&provider.name));
            }
            if let Some(id) = env.field_id(pi_class, "packageName", "Ljava/lang/String;") {
                env.set_object_field(info, id, env.new_string(spec.package));
            }
            if let Some(authority) = &provider.authority {
                if let Some(id) = env.field_id(pi_class, "authority", "Ljava/lang/String;") {
                    env.set_object_field(info, id, env.new_string(authority));
                }
            }
            if let Some(id) = env.field_id(pi_class, "exported", "Z") {
                env.set_boolean_field(info, id, provider.exported);
            }
            if let Some(id) = env.field_id(pi_class, "enabled", "Z") {
                env.set_boolean_field(info, id, true);
            }
            if let Some(id) = env.field_id(pi_class, "initOrder", "I") {
                env.set_int_field(info, id, provider.init_order);
            }
            if let Some(id) = env.field_id(pi_class, "processName", "Ljava/lang/String;") {
                env.set_object_field(info, id, env.new_string(spec.process_name));
            }
            if let Some(id) = env.field_id(pi_class, "grantUriPermissions", "Z") {
                env.set_boolean_field(info, id, provider.grant_uri_permissions);
            }
            if let Some(bundle) = build_meta_bundle(env, &provider.meta) {
                if let Some(id) = env.field_id(pi_class, "metaData", "Landroid/os/Bundle;") {
                    env.set_object_field(info, id, bundle);
                }
            }
            info
        };
        // The archive may have produced a separate ApplicationInfo copy.
        env.set_object_field(info, app_field, app_info);
        // `androidx.startup.InitializationProvider.onCreate` asks the package
        // manager for its own `ProviderInfo` (IPM code 15) by ComponentName, so
        // publish the object under the class name. `FileProvider` instead calls
        // `resolveContentProvider(authority, GET_META_DATA)` (IPM code 41) and
        // reads `metaData["android.support.FILE_PROVIDER_PATHS"]` off the result,
        // so publish the same object under the authority too.
        if let Some(bytes) = marshal_object(env, info, "android/content/pm/ProviderInfo") {
            install_provider_entry(&provider.name, &bytes);
            let authority = env.field_id(pi_class, "authority", "Ljava/lang/String;")
                .and_then(|id| env.get_string_utf16(env.object_field(info, id)));
            if let Some(authorities) = authority {
                install_provider_authority(&provider.name, &authorities);
                for authority in authorities.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                    install_provider_entry(&format!("auth:{authority}"), &bytes);
                }
            }
        }
        if env.call_boolean(list, add, &[JValue { l: info }]) == Some(true) {
            added += 1;
        }
    }
    println!("apphost: queued {added} content providers for install");
}

/// Build a `Bundle` from a component's `<meta-data>`.
fn build_meta_bundle(env: &JniEnv, meta: &[(String, crate::apk::MetaValue)]) -> Option<JObject> {
    if meta.is_empty() {
        return None;
    }
    let (bundle_class, bundle) = new_instance(env, "android/os/Bundle")?;
    let put_string = env.method_id(
        bundle_class,
        "putString",
        "(Ljava/lang/String;Ljava/lang/String;)V",
    );
    let put_int = env.method_id(bundle_class, "putInt", "(Ljava/lang/String;I)V");
    let put_float = env.method_id(bundle_class, "putFloat", "(Ljava/lang/String;F)V");
    let put_bool = env.method_id(bundle_class, "putBoolean", "(Ljava/lang/String;Z)V");
    for (key, value) in meta {
        let k = env.new_string(key);
        match value {
            crate::apk::MetaValue::Str(s) => {
                if let Some(m) = put_string {
                    env.call_void(
                        bundle,
                        m,
                        &[
                            JValue { l: k },
                            JValue {
                                l: env.new_string(s),
                            },
                        ],
                    );
                }
            }
            crate::apk::MetaValue::Int(i) => {
                if let Some(m) = put_int {
                    env.call_void(bundle, m, &[JValue { l: k }, JValue { i: *i }]);
                }
            }
            crate::apk::MetaValue::FloatBits(bits) => {
                if let Some(m) = put_float {
                    env.call_void(bundle, m, &[JValue { l: k }, JValue { f: f32::from_bits(*bits) }]);
                }
            }
            crate::apk::MetaValue::Bool(b) => {
                if let Some(m) = put_bool {
                    env.call_void(bundle, m, &[JValue { l: k }, JValue { z: *b as u8 }]);
                }
            }
            // Unresolvable `android:value` reference: the id is all there is.
            crate::apk::MetaValue::Ref(r) | crate::apk::MetaValue::ValueRef(r) => {
                if let Some(m) = put_int {
                    env.call_void(bundle, m, &[JValue { l: k }, JValue { i: *r as i32 }]);
                }
            }
        }
    }
    Some(bundle)
}

/// Let `resolveContentProvider(authority)` find the entry published above.
fn install_provider_authority(name: &str, authority: &str) {
    let Some(f) = shim_symbol("__pengudroid_binder_set_provider_authority") else {
        return;
    };
    let f: unsafe extern "C" fn(*const u8, usize, *const u8, usize) -> bool =
        unsafe { std::mem::transmute(f) };
    unsafe {
        f(
            name.as_ptr(),
            name.len(),
            authority.as_ptr(),
            authority.len(),
        )
    };
}

/// Publish one marshalled `ProviderInfo` under its class name.
fn install_provider_entry(name: &str, bytes: &[u8]) {
    let Some(f) = shim_symbol("__pengudroid_binder_set_provider_entry") else {
        return;
    };
    let f: unsafe extern "C" fn(*const u8, usize, *const u8, usize) =
        unsafe { std::mem::transmute(f) };
    unsafe { f(name.as_ptr(), name.len(), bytes.as_ptr(), bytes.len()) };
}

/// Install the replies the `settings` provider needs.
///
/// `Activity.attach` reads `Settings.Global`, which resolves the `settings`
/// content provider through `IActivityManager.getContentProvider` and then
/// calls `IContentProvider.call`. There is no provider here, so the broker
/// answers with a `ProviderInfo` and a handle. Unknown scalar keys return
/// an empty `Bundle` so settings reads fall back to their defaults.
fn install_provider_replies(env: &JniEnv, app_info: JObject, package: &str, android_id: &str) {
    let Some(pi_class) = env.find_class("android/content/pm/ProviderInfo") else {
        eprintln!("apphost: ProviderInfo not found");
        return;
    };
    let Some((_, info)) = new_instance(env, "android/content/pm/ProviderInfo") else {
        return;
    };
    if let Some(id) = env.field_id(pi_class, "name", "Ljava/lang/String;") {
        env.set_object_field(info, id, env.new_string("SettingsProvider"));
    }
    if let Some(id) = env.field_id(pi_class, "authority", "Ljava/lang/String;") {
        env.set_object_field(info, id, env.new_string("settings"));
    }
    if let Some(id) = env.field_id(pi_class, "packageName", "Ljava/lang/String;") {
        env.set_object_field(info, id, env.new_string(package));
    }
    if let Some(id) = env.field_id(
        pi_class,
        "applicationInfo",
        "Landroid/content/pm/ApplicationInfo;",
    ) {
        env.set_object_field(info, id, app_info);
    }
    if let Some(data) = marshal_object(env, info, "android/content/pm/ProviderInfo") {
        install_reply(&data, "__pengudroid_binder_set_provider_info");
    }
    if let Some((_, bundle)) = new_instance(env, "android/os/Bundle") {
        // Scalar GET replies must not contain the map used by LIST_config.
        // An empty Bundle means an unknown scalar value; LIST_config is
        // separately reported unsupported (null Bundle) by the broker.
        if let Some(data) = marshal_object(env, bundle, "android/os/Bundle") {
            install_reply(&data, "__pengudroid_binder_set_empty_bundle");
        }
    }
    install_settings_replies(env, android_id);
}

/// Static settings shared across apps. Android ID belongs to one app's data directory.
const SETTINGS_VALUES: &[(&str, &str)] = &[
    ("device_name", "PenguDroid"),
    ("bluetooth_name", "PenguDroid"),
    ("adb_enabled", "0"),
    ("device_provisioned", "1"),
    ("user_setup_complete", "1"),
    // Ad SDKs (AppLovin/FBAudienceNetwork) read `Settings.Secure.getInt(
    // "limit_ad_tracking")`; a null value throws `SettingNotFoundException`
    // inside `parseIntSetting` and kills the collector thread.
    ("limit_ad_tracking", "0"),
];

/// Install one marshalled `Bundle` per `Settings` key.
///
/// `Settings.NameValueCache.getStringForUser` asks the provider with
/// `call("GET_secure", key, null)` and reads `reply.getString("value")`; the requested setting name selects
/// the installed reply, not the Bundle entry name.
fn install_settings_replies(env: &JniEnv, android_id: &str) {
    let identity = std::iter::once(("android_id", android_id));
    for (key, value) in identity.chain(SETTINGS_VALUES.iter().copied()) {
        let Some((bundle_class, bundle)) = new_instance(env, "android/os/Bundle") else {
            return;
        };
        let Some(put) = env.method_id(
            bundle_class,
            "putString",
            "(Ljava/lang/String;Ljava/lang/String;)V",
        ) else {
            return;
        };
        let k = env.new_string("value");
        let v = env.new_string(value);
        env.call_void(bundle, put, &[JValue { l: k }, JValue { l: v }]);
        let Some(data) = marshal_object(env, bundle, "android/os/Bundle") else {
            continue;
        };
        install_setting(key, &data);
    }
}

/// Hand one key's marshalled `Bundle` to the binder broker.
fn install_setting(key: &str, data: &[u8]) {
    // SAFETY: the shim is loaded in this process and copies both buffers.
    unsafe {
        let name = std::ffi::CString::new("__pengudroid_binder_set_setting").ok();
        let Some(name) = name else { return };
        let sym = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
        if sym.is_null() {
            eprintln!("apphost: binder broker does not export __pengudroid_binder_set_setting");
            return;
        }
        type Install = unsafe extern "C" fn(*const u8, usize, *const u8, usize);
        let install: Install = std::mem::transmute(sym);
        install(key.as_ptr(), key.len(), data.as_ptr(), data.len());
    }
}

/// Supply the framework's "no overrides" settings for the default device.
/// Older ActivityThread implementations read the settings directly, while
/// Android 17 looks up a nested Bundle keyed by the decimal device ID.
fn ensure_core_settings(env: &JniEnv, thread_class: JClass, thread: JObject) {
    let Some(field) = env.field_id(thread_class, "mCoreSettings", "Landroid/os/Bundle;") else {
        eprintln!("apphost: ActivityThread.mCoreSettings not found");
        return;
    };
    if !env.object_field(thread, field).is_null() {
        return;
    }
    let Some((bundle_class, bundle)) = new_instance(env, "android/os/Bundle") else {
        eprintln!("apphost: cannot allocate a Bundle for mCoreSettings");
        return;
    };
    let per_device = env.method_id_quiet(
        thread_class,
        "getCoreSettingsForDeviceLocked",
        "(I)Landroid/os/Bundle;",
    ).is_some();
    if per_device {
        let Some((_, settings)) = new_instance(env, "android/os/Bundle") else {
            return;
        };
        let Some(put) = env.method_id(
            bundle_class,
            "putBundle",
            "(Ljava/lang/String;Landroid/os/Bundle;)V",
        ) else {
            return;
        };
        // Context.DEVICE_ID_DEFAULT = 0 (not the Android user or display ID).
        let key = env.new_string("0");
        if !env.call_void(bundle, put, &[JValue { l: key }, JValue { l: settings }]) {
            return;
        }
    }
    env.set_object_field(thread, field, bundle);
    println!("apphost: seeded mCoreSettings (per-device={per_device})");
}

/// Find a `CompatibilityInfo` instance the framework already made.
///
/// `Resources` keeps one (`ResourcesImpl.mCompatibilityInfo`); searching the
/// system context is the least invasive way to get a real object without
/// constructing one.
fn system_compat_info(env: &JniEnv) -> Option<JObject> {
    // `ActivityThread.getSystemContext()` -> ContextImpl -> getResources()
    let thread_class = env.find_class("android/app/ActivityThread")?;
    let current = env.static_method_id(
        thread_class,
        "currentActivityThread",
        "()Landroid/app/ActivityThread;",
    )?;
    let thread = env.call_static_object(thread_class, current, &[])?;
    if thread.is_null() {
        return None;
    }
    let get_system_context = env.method_id(
        thread_class,
        "getSystemContext",
        "()Landroid/app/ContextImpl;",
    )?;
    let ctx = env.call_object(thread, get_system_context, &[])?;
    if ctx.is_null() {
        return None;
    }
    let ctx_class = env.find_class("android/app/ContextImpl")?;
    let get_resources = env.method_id(
        ctx_class,
        "getResources",
        "()Landroid/content/res/Resources;",
    )?;
    let res = env.call_object(ctx, get_resources, &[])?;
    if res.is_null() {
        return None;
    }
    let res_class = env.find_class("android/content/res/Resources")?;
    let method = env.method_id(
        res_class,
        "getCompatibilityInfo",
        "()Landroid/content/res/CompatibilityInfo;",
    )?;
    let compatibility = env.call_object(res, method, &[])?;
    (!compatibility.is_null()).then_some(compatibility)
}

/// Print what *Java* sees for a few system properties.
///
/// `Build.<clinit>` splits property values on `,`; Java drops trailing empty
/// strings, so `"".split(",")` is a zero-length array and indexing `[0]` throws.
pub fn print_java_props(env: &JniEnv) {
    let Some(class) = env.find_class("android/os/SystemProperties") else {
        eprintln!("--java-props: no SystemProperties");
        return;
    };
    let Some(get) = env.static_method_id(
        class,
        "get",
        "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
    ) else {
        eprintln!("--java-props: no SystemProperties.get");
        return;
    };
    let empty = env.new_string("");
    for name in [
        "ro.product.cpu.abilist",
        "ro.product.cpu.abilist32",
        "ro.product.cpu.abilist64",
        "ro.build.version.sdk",
        "ro.build.id",
    ] {
        let key = env.new_string(name);
        let v = env.call_static_object(class, get, &[JValue { l: key }, JValue { l: empty }]);
        match v {
            Some(x) if !x.is_null() => {
                let text = env.get_string(x).unwrap_or_default();
                println!("  {name} = {text:?}");
            }
            other => println!(
                "  {name} = <call failed: {:?}> (exception above, if any)",
                other.is_some()
            ),
        }
    }
}

/// `--dump-class <name>`: print a class's declared fields and methods.
///
/// ART reports `NoSuchFieldError` for names that exist in another release's
/// source; the authoritative answer is what this framework.jar actually has.
pub fn dump_class(env: &JniEnv, name: &str) {
    let descriptor = name.replace('.', "/");
    let class = match env.load_class(&descriptor) {
        Some(class) => Some(class),
        None => {
            // The system loader in the ART-only helper contains the APK but
            // has no boot-classpath parent. Framework classes remain available
            // through JNI FindClass, so clear the lookup error and try it.
            env.exception_clear();
            env.find_class(&descriptor)
        }
    };
    let Some(class) = class else {
        eprintln!("--dump-class: {name} not found");
        return;
    };
    let Some(class_cls) = env.find_class("java/lang/Class") else {
        return;
    };
    let (Some(get_name), Some(get_fields), Some(get_methods)) = (
        env.method_id(class_cls, "getName", "()Ljava/lang/String;"),
        env.method_id(
            class_cls,
            "getDeclaredFields",
            "()[Ljava/lang/reflect/Field;",
        ),
        env.method_id(
            class_cls,
            "getDeclaredMethods",
            "()[Ljava/lang/reflect/Method;",
        ),
    ) else {
        return;
    };
    let (Some(field_cls), Some(method_cls)) = (
        env.find_class("java/lang/reflect/Field"),
        env.find_class("java/lang/reflect/Method"),
    ) else {
        return;
    };
    let (Some(f_name), Some(f_type)) = (
        env.method_id(field_cls, "getName", "()Ljava/lang/String;"),
        env.method_id(field_cls, "getType", "()Ljava/lang/Class;"),
    ) else {
        return;
    };
    // Static fields carry the transaction codes (`QUERY_TRANSACTION`, ...), so
    // print their values too: the names alone do not tell you what to answer.
    let f_get = env.method_id(field_cls, "get", "(Ljava/lang/Object;)Ljava/lang/Object;");
    let f_mods = env.method_id(field_cls, "getModifiers", "()I");
    // AIDL `*_TRANSACTION` constants are package-private, so reflection needs
    // the access check turned off before `Field.get` will hand back a value.
    let f_accessible = env.method_id(field_cls, "setAccessible", "(Z)V");
    let Some(string_cls) = env.find_class("java/lang/String") else {
        return;
    };
    let Some(to_string) = env.method_id(string_cls, "toString", "()Ljava/lang/String;") else {
        return;
    };
    let Some(integer_cls) = env.find_class("java/lang/Integer") else {
        return;
    };
    let Some(int_value) = env.method_id(integer_cls, "intValue", "()I") else {
        return;
    };
    let Some(m_name) = env.method_id(method_cls, "getName", "()Ljava/lang/String;") else {
        return;
    };

    println!("--- fields of {name}");
    if let Some(fields) = env.call_object(class, get_fields, &[]) {
        for i in 0..env.array_length(fields) {
            let f = env.array_get(fields, i);
            if f.is_null() {
                continue;
            }
            let n = env
                .call_object(f, f_name, &[])
                .and_then(|s| env.get_string(s));
            let ty = env
                .call_object(f, f_type, &[])
                .and_then(|c| env.call_object(c, get_name, &[]))
                .and_then(|s| env.get_string(s));
            let mut value = String::new();
            let is_static = f_mods
                .and_then(|m| env.call_int(f, m, &[]))
                .is_some_and(|m| m & 0x0008 != 0);
            if is_static {
                if let Some(acc) = f_accessible {
                    env.call_void(f, acc, &[JValue { z: 1 }]);
                }
                if let Some(get) = f_get {
                    if let Some(v) = env.call_object(
                        f,
                        get,
                        &[JValue {
                            l: std::ptr::null_mut(),
                        }],
                    ) {
                        // Method ids are per-class, so pick the accessor that
                        // matches the field's declared type.
                        value = match ty.as_deref() {
                            Some("java.lang.String") => env
                                .call_object(v, to_string, &[])
                                .and_then(|s| env.get_string(s))
                                .unwrap_or_default(),
                            Some("int") | Some("short") | Some("byte") => env
                                .call_int(v, int_value, &[])
                                .map(|n| n.to_string())
                                .unwrap_or_default(),
                            _ => String::new(),
                        };
                    }
                }
            }
            println!(
                "  {} {}{}",
                ty.unwrap_or_default(),
                n.unwrap_or_default(),
                if value.is_empty() {
                    String::new()
                } else {
                    format!(" = {value}")
                }
            );
        }
    }

    println!("--- methods of {name}");
    // Parameter types, not just names: an AIDL parcel's field order *is* the
    // parameter order, so a reply that is "shifted by one word" is really a
    // question about this list.
    let get_params = env.method_id(method_cls, "getParameterTypes", "()[Ljava/lang/Class;");
    if let Some(methods) = env.call_object(class, get_methods, &[]) {
        for i in 0..env.array_length(methods) {
            let m = env.array_get(methods, i);
            if m.is_null() {
                continue;
            }
            if let Some(n) = env
                .call_object(m, m_name, &[])
                .and_then(|s| env.get_string(s))
            {
                let mut params = Vec::new();
                if let Some(get_params) = get_params {
                    if let Some(types) = env.call_object(m, get_params, &[]) {
                        for j in 0..env.array_length(types) {
                            let ty = env.array_get(types, j);
                            if ty.is_null() {
                                continue;
                            }
                            params.push(
                                env.call_object(ty, get_name, &[])
                                    .and_then(|s| env.get_string(s))
                                    .unwrap_or_default(),
                            );
                        }
                    }
                }
                println!("  {n}({})", params.join(", "));
            }
        }
    }

    // Constructors are not in `getDeclaredMethods`, and their signatures are
    // what a host-side builder needs (`Surface(long)` is the one that wraps a
    // native `Surface*`, for instance).
    println!("--- constructors of {name}");
    let ctors = env
        .method_id(
            class_cls,
            "getDeclaredConstructors",
            "()[Ljava/lang/reflect/Constructor;",
        )
        .and_then(|m| env.call_object(class, m, &[]));
    let params = env
        .find_class("java/lang/reflect/Constructor")
        .and_then(|c| env.method_id(c, "getParameterTypes", "()[Ljava/lang/Class;"));
    if let (Some(ctors), Some(params)) = (ctors, params) {
        for i in 0..env.array_length(ctors) {
            let c = env.array_get(ctors, i);
            if c.is_null() {
                continue;
            }
            let mut sig = String::from("(");
            if let Some(types) = env.call_object(c, params, &[]) {
                for j in 0..env.array_length(types) {
                    let t = env.array_get(types, j);
                    let n = env
                        .call_object(t, get_name, &[])
                        .and_then(|s| env.get_string(s))
                        .unwrap_or_default();
                    sig.push_str(&n);
                    sig.push(',');
                }
            }
            sig.push(')');
            println!("  <init>{sig}");
        }
    }
}

/// Resolve `ActivityThread.currentActivityThread()` in a VM that already ran
/// `ActivityThread.main` on another thread.
pub fn current_activity_thread(env: &JniEnv) -> Option<JObject> {
    let class: JClass = env.find_class("android/app/ActivityThread")?;
    let m: JMethodId = env.static_method_id(
        class,
        "currentActivityThread",
        "()Landroid/app/ActivityThread;",
    )?;
    let value = env.call_static_object(class, m, &[])?;
    (!value.is_null()).then_some(value)
}

/// Attach the current (host) thread to `vm`, returning its `JNIEnv*`.
pub fn attach_current_thread(vm: *mut c_void) -> Option<JniEnv> {
    if vm.is_null() {
        return None;
    }
    // JavaVM function table: DestroyJavaVM(3), AttachCurrentThread(4).
    let table = unsafe { *(vm as *const *const *const c_void) };
    if table.is_null() {
        return None;
    }
    let attach = unsafe { *table.add(4) };
    if attach.is_null() {
        return None;
    }
    type Attach = unsafe extern "C" fn(*mut c_void, *mut *mut c_void, *mut c_void) -> i32;
    let f: Attach = unsafe { std::mem::transmute(attach) };
    let mut env: *mut c_void = std::ptr::null_mut();
    let rc = unsafe { f(vm, &mut env, std::ptr::null_mut()) };
    if rc != 0 || env.is_null() {
        None
    } else {
        Some(JniEnv(env))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_live_root_with_the_same_renderer_skips_retirement_gc() {
        let owners = [(1, 21), (2, 22), (0, 0), (3, 0), (0, 25)];
        assert!(same_render_owner(2, 22, owners.into_iter()));
        assert!(!same_render_owner(2, 21, owners.into_iter()));
        assert!(!same_render_owner(3, 0, owners.into_iter()));
        assert!(!same_render_owner(0, 25, owners.into_iter()));
        assert!(!same_render_owner(2, 22, std::iter::empty()));
    }

    #[test]
    fn surface_view_recovery_does_not_replace_valid_or_app_owned_geometry() {
        assert!(should_recover_surface_view((0, 607), (-1, -1), false, true));
        assert!(!should_recover_surface_view((1080, 2460), (-1, -1), true, true));
        assert!(!should_recover_surface_view((1080, 2460), (-1, -1), false, true));
        assert!(!should_recover_surface_view((0, 607), (1920, 1080), false, true));
        assert!(!should_recover_surface_view((0, 607), (-1, -1), true, true));
        assert!(!should_recover_surface_view((0, 607), (-1, -1), false, false));
    }

    #[test]
    fn digital_id_uses_real_provider_in_qt_and_keeps_stub_as_fallback() {
        use std::ffi::OsStr;
        let max = "ru.oneme.app";
        assert!(digital_id_uses_stub(max, false, None));
        assert!(!digital_id_uses_stub(max, true, None));
        assert!(digital_id_uses_stub(max, true, Some(OsStr::new("0"))));
        assert!(!digital_id_uses_stub(max, false, Some(OsStr::new("1"))));
        assert!(!digital_id_uses_stub("org.example.other", false, None));
    }

    #[test]
    fn text_selection_accessories_take_touches_without_taking_keyboard_focus() {
        let flags = 0x41800208; // Selection handle and toolbar in Telegram.
        assert!(is_touchable_accessory(1002, flags));
        assert!(is_touchable_accessory(1000, flags));
        assert!(!is_touchable_accessory(1002, flags | 0x10)); // tooltip
        assert!(!is_touchable_accessory(1000, flags & !0x8)); // focusable popup
        assert!(!is_touchable_accessory(1, flags)); // activity
        let content = [20, 600, 700, 720]; // toolbar within a larger transparent window
        assert!(rect_contains(content, [100.0, 615.0]));
        assert!(!rect_contains(content, [100.0, 10.0]));
        assert!(!rect_contains(content, [100.0, 720.0]));
    }

    #[test]
    fn empty_frame_during_popup_relayout_uses_the_same_anchor_as_full_frame() {
        let display = [1080, 2460];
        assert_eq!(normalized_root_frame([0; 4], display), [0, 0, 1080, 2460]);
        let handle = anchored_popup_frame(display, [100, 105], [255, 1482], 0x0080_0033, false).unwrap();
        assert_eq!(normalized_root_frame(handle, display), [255, 1482, 1335, 3942]);
        assert!(rect_contains([0, 0, 100, 105], [270.0 - handle[0] as f32, 1520.0 - handle[1] as f32]));
    }

    #[test]
    fn centered_dialog_input_includes_the_decor_layout_inset() {
        let layout = [0, 132];
        let translation = [51, 599];
        let cancel_tap = [873, 1635];
        let axes = centered_application_dialog_axes(2, 0x11); // TYPE_APPLICATION, CENTER
        let local = [0, 1].map(|i| cancel_tap[i] - translation[i] - if axes[i] { layout[i] } else { 0 });
        assert_eq!(local, [822, 904]);
        assert!((0..997).contains(&local[1])); // Dialog height from the Telegram repro.
        assert_eq!(centered_application_dialog_axes(2, 0x31), [true, false]); // TOP|CENTER_HORIZONTAL
        assert_eq!(centered_application_dialog_axes(1000, 0x11), [false, false]); // anchored subwindow
        assert_eq!(centered_application_dialog_axes(1, 0x11), [false, false]); // activity
    }

    #[test]
    fn popup_offsets_follow_the_resolved_gravity_edge() {
        const TOP_LEFT: i32 = 0x33;
        const TOP_RIGHT: i32 = 0x35;
        const TOP_START: i32 = 0x0080_0033;
        const TOP_END: i32 = 0x0080_0035;
        let frame = |gravity, rtl| {
            anchored_popup_frame([1080, 2460], [656, 650], [33, 803], gravity, rtl)
        };
        let left = Some([33, 803, 1113, 3263]);
        let right = Some([391, 803, 1471, 3263]);
        assert_eq!(frame(TOP_END, false), right); // MAX profile → More
        assert_eq!(frame(TOP_END, true), left);
        assert_eq!(frame(TOP_START, false), left);
        assert_eq!(frame(TOP_START, true), right);
        assert_eq!(frame(TOP_LEFT, true), left);
        assert_eq!(frame(TOP_RIGHT, true), right);
        assert_eq!(frame(0x11, false), Some([245, 1708, 1325, 4168])); // CENTER plus offsets
    }

    #[test]
    fn popup_right_edge_handles_zero_and_out_of_bounds_offsets() {
        const TOP_END: i32 = 0x0080_0035;
        let frame = |size, offset| anchored_popup_frame([800, 600], size, offset, TOP_END, false);
        assert_eq!(frame([300, 240], [0, 0]), Some([500, 0, 1300, 600]));
        assert_eq!(frame([300, 240], [600, 900]), Some([0, 360, 800, 960]));
        assert_eq!(frame([300, 240], [-10, -5]), Some([500, 0, 1300, 600]));
        assert_eq!(frame([0, 0], [20, 200]), None);
        assert_eq!(frame([800, 600], [0, 0]), Some([0, 0, 800, 600]));
    }

    #[test]
    fn tooltip_offsets_follow_bottom_end_and_top_center() {
        let frame = |size, offset, gravity, rtl| {
            anchored_popup_frame([1080, 2460], size, offset, gravity, rtl)
        };
        const BOTTOM_END: i32 = 0x0080_0055;
        const TOP_CENTER: i32 = 0x31;
        // The MaxNext mic-button tooltip reports BOTTOM|END, x=17, y=106.
        assert_eq!(frame([472, 104], [17, 106], BOTTOM_END, false), Some([591, 2250, 1671, 4710]));
        assert_eq!(frame([472, 104], [17, 106], BOTTOM_END, true), Some([17, 2250, 1097, 4710]));
        assert_eq!(frame([472, 104], [17, 106], 0x55, true), Some([591, 2250, 1671, 4710]));
        assert_eq!(frame([472, 104], [-200, 300], TOP_CENTER, false), Some([104, 300, 1184, 2760]));
        assert_eq!(frame([0, 104], [-200, 300], TOP_CENTER, false), None);
        assert_eq!(frame([472, 0], [17, 106], BOTTOM_END, false), None);
        assert_eq!(frame([472, 104], [-30, -40], BOTTOM_END, false), Some([608, 2356, 1688, 4816]));
    }

    #[test]
    fn ime_focus_respects_hidden_window_modes_even_with_a_text_editor() {
        assert!(focus_wants_ime(2244609, 0x07));
        assert!(!focus_wants_ime(2244609, 0x02));
        assert!(!focus_wants_ime(2244609, 0x13));
        assert!(!focus_wants_ime(0, 0x05));
    }

    /// The dp fields must follow the pixel size and the density, not a stale
    /// constant.
    ///
    /// They were once the landscape 1280x720 values (487x274 dp) while the
    /// density was 420, which made a 720 px surface only 274 dp wide — narrower
    /// than a Material `AlertDialog`'s 280 dp minimum, so dialogs overflowed the
    /// window and lost their buttons.
    #[test]
    fn dp_fields_follow_the_surface_and_density() {
        let g = geometry();
        assert_eq!(surface_w(), g.width);
        assert_eq!(surface_h(), g.height);
        assert_eq!(density_dpi(), g.density_dpi);
        assert_eq!(surface_w_dp(), g.width_dp());
        assert_eq!(surface_h_dp(), g.height_dp());

        // `dp = px * 160 / dpi` must round-trip back to the pixel size.
        assert_eq!(surface_w_dp() * density_dpi() / 160, surface_w());
        assert_eq!(surface_h_dp() * density_dpi() / 160, surface_h());
    }

    /// The unset environment is the documented default phone surface.
    #[test]
    fn the_default_geometry_is_a_360x640_dp_phone() {
        if std::env::var_os("PENGUDROID_SURFACE_W").is_some() {
            return; // the harness pinned a window; the policy is tested in `geometry`
        }
        assert_eq!((surface_w(), surface_h(), density_dpi()), (720, 1280, 320));
        assert_eq!((surface_w_dp(), surface_h_dp()), (360, 640));
        assert!(surface_w_dp() >= crate::geometry::MIN_USABLE_DP);
    }

    #[test]
    fn top_safe_area_fallback_does_not_duplicate_app_insets() {
        // The host moved android.R.id.content to y=132, then MAX's own
        // WindowInsets listener moved its toolbar to y=264. Remove the host
        // addition rather than preserving a second 132-pixel reservation.
        assert_eq!(missing_top_safe_area(132, 132, 132, Some(264)), 0);
        // The same detection also prevents adding the fallback on a fresh
        // DecorView whose app content already starts below the status bar.
        assert_eq!(missing_top_safe_area(132, 0, 0, Some(132)), 0);
        // Apps whose first real child still starts at the content origin keep
        // the fallback, including when a previous host addition is reversed.
        assert_eq!(missing_top_safe_area(132, 0, 0, Some(0)), 132);
        assert_eq!(missing_top_safe_area(132, 132, 132, Some(132)), 132);
        assert_eq!(missing_top_safe_area(0, 132, 132, None), 0);
    }

    #[test]
    fn big_cores_come_from_the_fastest_arm_part_or_the_last_quarter() {
        let mt6877 = (0..8)
            .map(|cpu| {
                format!(
                    "processor\t: {cpu}\nCPU implementer\t: 0x41\nCPU part\t: {}\n",
                    if cpu >= 6 { "0xd41" } else { "0xd05" }
                )
            })
            .collect::<String>();
        assert_eq!(big_cores_from_cpuinfo(&mt6877), Some(vec![6, 7]));
        // X2 (0xd48), A710 (0xd47) and A510 (0xd46): the newest part is a
        // performance core, the A510 is not.
        let sd888 = (0..8)
            .map(|cpu| {
                format!(
                    "processor\t: {cpu}\nCPU implementer\t: 0x41\nCPU part\t: {}\n",
                    match cpu {
                        0 | 1 => "0xd46",
                        2..=4 => "0xd47",
                        _ => "0xd48",
                    }
                )
            })
            .collect::<String>();
        assert_eq!(big_cores_from_cpuinfo(&sd888), Some(vec![5, 6, 7]));
        // Only efficiency cores: the last quarter.
        let a55_only = "processor\t: 0\nCPU implementer\t: 0x41\nCPU part\t: 0xd05\nprocessor\t: 1\nCPU implementer\t: 0x41\nCPU part\t: 0xd05\nprocessor\t: 2\nCPU implementer\t: 0x41\nCPU part\t: 0xd05\nprocessor\t: 3\nCPU implementer\t: 0x41\nCPU part\t: 0xd05\n";
        // Nothing but efficiency cores: the scheduler keeps the whole chip.
        assert_eq!(big_cores_from_cpuinfo(&a55_only), None);
        let mt6762: String = (0..8)
            .map(|cpu| format!("processor\t: {cpu}\nCPU implementer\t: 0x41\nCPU part\t: 0xd03\n"))
            .collect();
        assert_eq!(big_cores_from_cpuinfo(&mt6762), None);
        // Only efficiency parts known: the last quarter.
        let a55_unknown = "processor\t: 0\nCPU implementer\t: 0x41\nCPU part\t: 0xd05\nprocessor\t: 1\nCPU implementer\t: 0x41\nCPU part\t: 0xd05\nprocessor\t: 2\nCPU implementer\t: 0x41\nCPU part\t: 0xd05\nprocessor\t: 3\nCPU implementer\t: 0x41\nCPU part\t: 0xfff\n";
        assert_eq!(big_cores_from_cpuinfo(&a55_unknown), Some(vec![3]));
        // No ARM parts (an x86 host, or a kernel without them): no guess.
        let unknown = "processor\t: 0\nprocessor\t: 1\nprocessor\t: 2\nprocessor\t: 3\n";
        assert_eq!(big_cores_from_cpuinfo(&unknown), None);
        assert_eq!(big_cores_from_cpuinfo(""), None);
    }

    #[test]
    fn big_core_lists_parse_ranges_and_singletons() {
        assert_eq!(parse_cpu_list("6,7"), vec![6, 7]);
        assert_eq!(parse_cpu_list("4-7"), vec![4, 5, 6, 7]);
        assert_eq!(parse_cpu_list("0, 6-7,x"), vec![0, 6, 7]);
        assert!(parse_cpu_list("").is_empty());
    }

    #[test]
    fn safe_area_policy_follows_the_window_inset_contract() {
        use SafeAreaPolicy::*;
        // Legacy and unknown windows keep the host reservation that stood in
        // for the framework before the flag could be read.
        assert_eq!(safe_area_policy(Some(true), false), HostFits);
        assert_eq!(safe_area_policy(None, false), HostFits);
        // An edge-to-edge window receives the real insets and pads itself.
        assert_eq!(safe_area_policy(Some(false), false), AppHandlesInsets);
        // Escape hatch for an app that opted into edge-to-edge but ignores
        // the keyboard.
        assert_eq!(safe_area_policy(Some(false), true), HostFits);
    }

    #[test]
    fn top_fallback_does_not_force_keyboard_resize() {
        use SafeAreaPolicy::*;
        let edge = Some(false);
        assert_eq!(safe_area_policies(edge, "top"), (HostFits, AppHandlesInsets));
        assert_eq!(safe_area_policies(edge, "1"), (HostFits, HostFits));
        assert_eq!(safe_area_policies(edge, ""), (AppHandlesInsets, AppHandlesInsets));
        assert_eq!(safe_area_policies(Some(true), "top"), (HostFits, HostFits));
    }

    #[test]
    fn hiding_status_bar_keeps_the_hardware_cutout_and_restores_the_original_inset() {
        for (height, cutout) in [(0, 0), (68, 0), (68, 40), (96, 96), (132, 0)] {
            let normal = HostedTopInsets::for_visibility(height, cutout, false);
            let fullscreen = HostedTopInsets::for_visibility(height, cutout, true);
            assert_eq!((normal.status, normal.height()), (height, height));
            assert_eq!((fullscreen.status, fullscreen.height()), (0, cutout));
            assert_eq!(normal.max_status, height);
            assert_eq!(fullscreen.max_status, height);
            assert_eq!(HostedTopInsets::for_visibility(height, cutout, false).height(), height);
        }
    }

    #[test]
    fn ime_geometry_uses_real_overlap_not_focus_or_a_fixed_screen_fraction() {
        assert_eq!(scaled_ime_height(0, 1200, 1200), 0);
        assert_eq!(scaled_ime_height(368, 1200, 1200), 368);
        assert_eq!(scaled_ime_height(461, 1230, 2460), 922);
        assert_eq!(scaled_ime_height(400, 0, 1200), 0);
        assert_eq!(scaled_ime_height(1500, 1200, 1200), 0);
    }

    #[test]
    fn bottom_safe_area_fallback_skips_apps_that_consumed_the_ime_inset() {
        // Maliit's 923-pixel panel on a 2460-pixel surface.
        // A legacy app leaves the content frame at the screen bottom: reserve
        // the whole panel, and release it again once the frame was shrunk.
        assert_eq!(missing_bottom_safe_area(2460, 1537, 923, false), 923);
        assert_eq!(missing_bottom_safe_area(1537, 1537, 923, false), 0);
        // MAX's Compose chat pads the keyboard itself and reports the IME
        // inset as consumed while android.R.id.content stays full height;
        // reserving the panel as well lifted its input field to y=614.
        assert_eq!(missing_bottom_safe_area(2460, 1537, 923, true), 0);
        // No keyboard: nothing to reserve, whatever the app consumed before.
        assert_eq!(missing_bottom_safe_area(2460, 2460, 0, false), 0);
        assert_eq!(missing_bottom_safe_area(2460, 2460, 0, true), 0);
    }

    /// The memory-pressure trigger consumes Linux's aggregate PSS in kB.
    #[test]
    fn memory_gc_parses_smaps_rollup_pss() {
        let smaps = "Rss:                1234 kB\nPss:                 567 kB\nPss_Anon:            500 kB\n";
        assert_eq!(parse_smaps_rollup_pss(smaps), Some(567 * 1024));
        assert_eq!(parse_smaps_rollup_pss("Rss: 1234 kB\n"), None);
        assert_eq!(parse_smaps_rollup_pss("Pss: invalid kB\n"), None);
    }

    /// A large window must reach the framework as a tablet, not as a phone laid
    /// out in a big frame.
    #[test]
    fn a_tablet_shaped_window_exports_tablet_dp() {
        let g = crate::geometry::Geometry::for_window(1024, 768, None);
        assert!(g.is_tablet());
        assert!(g.smallest_width_dp() >= crate::geometry::TABLET_MIN_DP);
    }

    /// The configuration must say which way up the surface is; a landscape
    /// game laid out with `ORIENTATION_PORTRAIT` picks the wrong resources.
    #[test]
    fn configuration_orientation_follows_the_surface() {
        assert_eq!(configuration_orientation(720, 1280), 1);
        assert_eq!(configuration_orientation(1280, 720), 2);
        assert_eq!(configuration_orientation(1920, 1080), 2);
    }
}
