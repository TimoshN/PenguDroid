//! Single-process startup adapter for the digest-pinned Aurora test RPM only.
//! Go's Application.onCreate chooses either the main or the :passport delegate.
//! We host both sets of providers but only execute Application.onCreate once.
//! Run the second delegate immediately after bind, before either activity
//! initializes Chromium: WebView.setDataDirectorySuffix is a startup-only API.

use super::{class_name_of, shim_symbol, JObject, JValue, JniEnv};
use std::sync::OnceLock;

const ROUTER: &str = "com.yandex.passport.internal.ui.router.GlobalRouterActivity";

static READY: OnceLock<bool> = OnceLock::new();

fn matches(package: &str, application: Option<&str>, verified: impl FnOnce() -> bool) -> bool {
    package == "ru.yandex.taxi"
        && application == Some("ru.yandex.taxi.YandexTaxiApplication")
        && verified()
}

pub(super) fn after_bind(env: &JniEnv, package: &str, application: Option<&str>) {
    if !matches(package, application, || {
        let Some(symbol) = shim_symbol("__pengudroid_yandex_taxi_5986_verified") else {
            return false;
        };
        // SAFETY: this marker is exported by the opt-in AArch64 shim.
        let verified: extern "C" fn() -> bool = unsafe { std::mem::transmute(symbol) };
        verified()
    }) {
        return;
    }
    // Never repeat partially completed Application initialization.
    READY.get_or_init(|| {
        let ok = start(env).is_some();
        eprintln!("apphost: Yandex Go :passport startup delegate completed={ok}");
        ok
    });
}

// A failed delegate would leave the main looper waiting on an uninitialized
// dependency for 60 s. Keep the existing screen instead. Other APKs and
// ordinary, non-test runtimes never enter the adapter.
pub(super) fn unavailable(package: &str, activity: &str) -> bool {
    package == "ru.yandex.taxi" && activity == ROUTER && READY.get() == Some(&false)
}

fn start(env: &JniEnv) -> Option<()> {
    let _frame = env.local_frame(32)?;
    let thread = env.find_class("android/app/ActivityThread")?;
    let current =
        env.static_method_id(thread, "currentApplication", "()Landroid/app/Application;")?;
    let app = env.call_static_object(thread, current, &[])?;
    if class_name_of(env, app)? != "ru.yandex.taxi.YandexTaxiApplication" {
        return None;
    }
    let call = |receiver: JObject, name: &str, sig: &str, args: &[JValue]| {
        let method = env.method_id_quiet(env.object_class(receiver)?, name, sig)?;
        env.call_object(receiver, method, args)
            .filter(|obj| !obj.is_null())
    };
    // Read the static state of the provider installed by this Application.
    // The system loader need not see the APK or define the same class.
    let loader = call(app, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?;
    let name = env.new_string("com.yandex.passport.internal.provider.InternalProvider");
    let provider = call(
        loader,
        "loadClass",
        "(Ljava/lang/String;)Ljava/lang/Class;",
        &[JValue { l: name }],
    )?;
    let installed = env.static_method_id(provider, "access$isInPassportProcess$cp", "()Z")?;
    if !env.call_static_boolean(provider, installed, &[])? {
        return None;
    }
    // Exact :passport branch of TaxiApplication.onCreate in Go 5.98.6.
    let factory = call(app, "passportAppComponentFactory", "()Lumb0;", &[])?;
    let component = call(
        factory,
        "l",
        "(Lru/yandex/taxi/TaxiApplication;)Lntg;",
        &[JValue { l: app }],
    )?;
    let startup = call(component, "a", "()Lew80;", &[])?;
    let run = env.method_id_quiet(env.object_class(startup)?, "a", "()V")?;
    env.call_void(startup, run, &[]).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_verified_package_and_application() {
        let app = Some("ru.yandex.taxi.YandexTaxiApplication");
        assert!(!matches("other", app, || panic!()));
        assert!(!matches("ru.yandex.taxi", None, || panic!()));
        assert!(!matches("ru.yandex.taxi", app, || false));
        assert!(matches("ru.yandex.taxi", app, || true));
        assert!(!unavailable("ru.yandex.taxi", ROUTER));
    }
}
