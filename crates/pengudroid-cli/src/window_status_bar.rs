//! Observe Android's requested status bar visibility on the main Looper.
//! Use the same application window order as input; GL frames do not indicate
//! whether a window asked for fullscreen.

use crate::jni::{JFieldId, JMethodId, JObject, JValue, JniEnv};

const FLAG_NOT_FOCUSABLE: i32 = 0x8;
const FLAG_FULLSCREEN: i32 = 0x400;
const SYSTEM_UI_FLAG_FULLSCREEN: i32 = 0x4;
const STATUS_BARS: i32 = 1; // WindowInsets.Type.statusBars()

fn controls_status_bar(kind: i32, flags: i32, visible: bool, alpha: f32) -> bool {
    // Attached panels and selection handles inherit their application's policy.
    // A separate focusable application dialog has its own policy.
    (1..=99).contains(&kind) && flags & FLAG_NOT_FOCUSABLE == 0 && visible && alpha > 0.0
}

fn requests_hidden(flags: i32, system_ui: i32, requested_types: Option<i32>) -> bool {
    flags & FLAG_FULLSCREEN != 0
        || system_ui & SYSTEM_UI_FLAG_FULLSCREEN != 0
        || requested_types.is_some_and(|types| types & STATUS_BARS == 0)
}

pub(super) struct Observer {
    // mRoots is retained by WindowManagerGlobal. This local reference belongs
    // to the outer JNI frame that owns the main Looper.
    roots: JObject,
    size: JMethodId,
    get: JMethodId,
    params: JFieldId,
    view: JFieldId,
    added: JFieldId,
    stopped: JFieldId,
    kind: JFieldId,
    flags: JFieldId,
    alpha: JFieldId,
    visibility: JMethodId,
    system_ui: JMethodId,
    window_system_ui: JMethodId,
    controller: Option<(JMethodId, JMethodId)>,
}

impl Observer {
    pub(super) fn new(env: &JniEnv) -> Option<Self> {
        std::env::var_os("PENGUDROID_QT_HOST")?;
        let global = env.find_class("android/view/WindowManagerGlobal")?;
        let get = env.static_method_id(
            global,
            "getInstance",
            "()Landroid/view/WindowManagerGlobal;",
        )?;
        let manager = env.call_static_object(global, get, &[])?;
        let roots = env.object_field(
            manager,
            env.field_id(global, "mRoots", "Ljava/util/ArrayList;")?,
        );
        if roots.is_null() {
            return None;
        }
        let list = env.find_class("java/util/ArrayList")?;
        let root = env.find_class("android/view/ViewRootImpl")?;
        let params = env.find_class("android/view/WindowManager$LayoutParams")?;
        let view = env.find_class("android/view/View")?;
        let controller = (|| {
            let class = env.find_class("android/view/InsetsController")?;
            Some((
                env.method_id(
                    root,
                    "getInsetsController",
                    "()Landroid/view/InsetsController;",
                )?,
                env.method_id(class, "getRequestedVisibleTypes", "()I")?,
            ))
        })();
        let observer = Self {
            roots,
            size: env.method_id(list, "size", "()I")?,
            get: env.method_id(list, "get", "(I)Ljava/lang/Object;")?,
            params: env.field_id(
                root,
                "mWindowAttributes",
                "Landroid/view/WindowManager$LayoutParams;",
            )?,
            view: env.field_id(root, "mView", "Landroid/view/View;")?,
            added: env.field_id(root, "mAdded", "Z")?,
            stopped: env.field_id(root, "mStopped", "Z")?,
            kind: env.field_id(params, "type", "I")?,
            flags: env.field_id(params, "flags", "I")?,
            alpha: env.field_id(params, "alpha", "F")?,
            visibility: env.method_id(view, "getVisibility", "()I")?,
            system_ui: env.method_id(view, "getSystemUiVisibility", "()I")?,
            window_system_ui: env.method_id(view, "getWindowSystemUiVisibility", "()I")?,
            controller,
        };
        super::power::start_publisher().then_some(observer)
    }

    pub(super) fn hidden(&self, env: &JniEnv) -> Option<bool> {
        let count = env.call_int(self.roots, self.size, &[])?;
        let order = super::window_scene::InputOrder::current(env, self.roots, count);
        let mut selected = None;
        for i in 0..count {
            let _frame = env.local_frame(12)?;
            let Some(root) = env.call_object(self.roots, self.get, &[JValue { i }]) else {
                continue;
            };
            if root.is_null()
                || !env.boolean_field(root, self.added)
                || env.boolean_field(root, self.stopped)
            {
                continue;
            }
            let params = env.object_field(root, self.params);
            let view = env.object_field(root, self.view);
            if params.is_null() || view.is_null() {
                continue;
            }
            let kind = env.int_field(params, self.kind);
            let flags = env.int_field(params, self.flags);
            let visible = env.call_int(view, self.visibility, &[]) == Some(0);
            if !controls_status_bar(
                kind,
                flags,
                visible,
                env.get_float_field(params, self.alpha),
            ) {
                continue;
            }
            let rank = order.rank(kind, i);
            if selected.is_some_and(|(best, _)| best >= rank) {
                continue;
            }
            let system_ui = env.call_int(view, self.system_ui, &[]).unwrap_or(0)
                | env.call_int(view, self.window_system_ui, &[]).unwrap_or(0);
            let requested_types = self.controller.and_then(|(get, types)| {
                let c = env.call_object(root, get, &[])?;
                if c.is_null() {
                    None
                } else {
                    env.call_int(c, types, &[])
                }
            });
            selected = Some((rank, requests_hidden(flags, system_ui, requested_types)));
        }
        Some(selected.is_some_and(|(_, hidden)| hidden))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_fullscreen_and_requested_insets_hide_only_for_the_status_bar() {
        assert!(requests_hidden(FLAG_FULLSCREEN, 0, Some(3)));
        assert!(requests_hidden(0, 7, Some(3))); // full screen + navigation + low profile
        assert!(requests_hidden(0, 0, Some(2))); // requested only the navigation bar
        assert!(!requests_hidden(0, 0x1000 | 0x400 | 0x2, Some(1))); // immersive/layout/nav
        assert!(!requests_hidden(0, 0, Some(3)));
        assert!(!requests_hidden(0, 0, None));
    }

    #[test]
    fn only_a_visible_focusable_application_window_controls_the_status_bar() {
        assert!(controls_status_bar(1, FLAG_FULLSCREEN, true, 1.0));
        assert!(controls_status_bar(2, 0, true, 1.0));
        assert!(!controls_status_bar(2, FLAG_NOT_FOCUSABLE, true, 1.0));
        assert!(!controls_status_bar(1, 0, false, 1.0));
        assert!(!controls_status_bar(1, 0, true, 0.0));
        assert!(!controls_status_bar(1000, 0, true, 1.0));
        assert!(!controls_status_bar(2011, 0, true, 1.0));
    }
}
