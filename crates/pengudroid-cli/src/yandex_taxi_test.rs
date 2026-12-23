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

// Compatibility exception for the digest-verified Go 5.98.6 APK. Its
// SuperApp Back handler removes the last route and *then* calls finish().
// Refusing the Binder finish leaves a live activity with an empty view.
// Never alter the application stack or replace the app's callbacks.
pub(super) fn needs_back_dispatch() -> bool {
    READY.get() == Some(&true)
}

fn last_route(active: i32, saved: i32, owns_back: bool, side_page: bool) -> bool {
    active == 1 && saved == 0 && owns_back && !side_page
}

pub(super) fn before_back_dispatch(env: &JniEnv, root: JObject, event: JObject) {
    if !needs_back_dispatch() {
        return;
    }
    let Some(key) = env.object_class(event) else {
        return;
    };
    let Some(action) = env.method_id_quiet(key, "getAction", "()I") else {
        return;
    };
    if env.call_int(event, action, &[]) != Some(1) {
        // ACTION_UP
        return;
    }
    let Some(cancel) = env.method_id_quiet(key, "cancel", "()V") else {
        return;
    };
    if protect_last_route(env, root) == Some(true) {
        // Still dispatch the up event: KeyEvent.DispatcherState must stop
        // tracking it. Activity.onKeyUp won't pop a route on a cancelled up.
        if env.call_void(event, cancel, &[]) {
            println!("apphost: preserved the last SuperApp route");
        }
    }
}

fn protect_last_route(env: &JniEnv, root: JObject) -> Option<bool> {
    let field = |obj: JObject, name: &str, ty: &str| {
        if obj.is_null() {
            return None;
        }
        let id = env.field_id(env.object_class(obj)?, name, ty)?;
        Some(env.object_field(obj, id))
    };
    let call = |obj: JObject, name: &str, ty: &str| {
        if obj.is_null() {
            return None;
        }
        let id = env.method_id_quiet(env.object_class(obj)?, name, ty)?;
        env.call_object(obj, id, &[])
    };
    let size = |obj: JObject| {
        if obj.is_null() {
            return None;
        }
        let method = env.method_id_quiet(env.object_class(obj)?, "size", "()I")?;
        env.call_int(obj, method, &[])
    };

    // The view that tracked DOWN owns UP. Leave drawers, IME, dialogs,
    // WebViews and every other activity on the normal Android path.
    let decor = field(root, "mView", "Landroid/view/View;")?;
    let state = call(
        decor,
        "getKeyDispatcherState",
        "()Landroid/view/KeyEvent$DispatcherState;",
    )?;
    let activity = field(state, "mDownTarget", "Ljava/lang/Object;")?;
    if class_name_of(env, activity)? != "ru.yandex.taxi.activity.MainActivity" {
        return Some(false);
    }
    let delegate = call(activity, "getDelegate", "()Lx020;")?;
    if class_name_of(env, delegate)? != "d120" {
        return Some(false);
    }
    let component = field(delegate, "A", "Lbtg;")?;
    let navigator = call(component, "b", "()Lr2s0;")?;
    if class_name_of(env, navigator)? != "t2s0" {
        return Some(false);
    }
    let stack = field(navigator, "d", "Ll970;")?;
    let active = size(field(stack, "d", "Lph3;")?)?;
    let saved = size(field(stack, "e", "Lph3;")?)?;
    let router = call(stack, "d", "()Lji5;")?;
    if class_name_of(env, router)?
        != "com.yandex.go.mainscreen.superapp.impl.foundation.presentation.routing.e"
    {
        return Some(false);
    }
    let handler = field(router, "F", "Lqq4;")?;
    let fragments = call(
        router,
        "Dg",
        "()Lcom/yandex/go/mainscreen/superapp/impl/fragment/a;",
    )?;
    let tracker = field(fragments, "E", "Lru/yandex/taxi/activity/h;")?;
    let handlers = field(tracker, "a", "Ljava/util/Stack;")?;
    if handler.is_null() || size(handlers)? == 0 {
        return Some(false);
    }
    let top = call(handlers, "peek", "()Ljava/lang/Object;")?;
    let owns_back = env.is_same_object(handler, top) && class_name_of(env, handler)? == "o1z0";

    // Mirror only the non-destructive branches of o1z0.onBackPress. Let
    // the real handler navigate from a side page; offer the feed its own
    // scroll/collapse action once, without the destructive pop fallback.
    let screen = call(router, "Jg", "()Lf2z0;")?;
    let pager = field(screen, "T", "Lpa20;")?;
    let page = field(
        pager,
        "b",
        "Lcom/yandex/go/mainscreen/superapp/impl/foundation/presentation/sidepager/MainSidePager;",
    )?;
    let side_page = if page.is_null() {
        false
    } else {
        let on_side = env.method_id_quiet(env.object_class(page)?, "isOnSidePage", "()Z")?;
        env.call_boolean(page, on_side, &[])?
    };
    if !last_route(active, saved, owns_back, side_page) {
        return Some(false);
    }
    let feed = call(screen, "Dg", "()Lk720;")?;
    if !feed.is_null() {
        let intercept = env.method_id_quiet(env.object_class(feed)?, "Gg", "()Z")?;
        env.call_boolean(feed, intercept, &[])?;
    }
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_final_active_route_without_another_back_target_is_protected() {
        assert!(last_route(1, 0, true, false));
        assert!(!last_route(0, 0, true, false));
        assert!(!last_route(2, 0, true, false));
        assert!(!last_route(1, 1, true, false));
        assert!(!last_route(1, 0, false, false));
        assert!(!last_route(1, 0, true, true));
    }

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
