//! Silica tablet axis changes. Polling only publishes the latest size;
//! ViewRoot, configuration and SurfaceView callbacks belong to the main Looper.
use super::{
    build_window_insets_state, build_window_relayout_result, geometry, install_display_replies,
    install_resized_payload, install_window_relayout_result, poke_relayout, surface_view,
    window_roots, JObject, JValue, JniEnv,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static REQUESTED: AtomicU64 = AtomicU64::new(0);

pub(super) fn request(width: u32, height: u32) {
    REQUESTED.store((u64::from(width) << 32) | u64::from(height), Ordering::Release);
}

pub(super) fn pending() -> bool {
    REQUESTED.load(Ordering::Acquire) != 0
}

#[derive(Default)]
pub(super) struct Rotation {
    awaiting_layout: Option<(i32, i32, Instant)>,
}

impl Rotation {
    pub(super) fn sync(&mut self, env: &JniEnv) {
        if pending() {
            let size = REQUESTED.swap(0, Ordering::AcqRel);
            let (width, height) = ((size >> 32) as u32, size as u32);
            let current = geometry();
            // The page can emit width and height changes separately. Ignore
            // the initial echo, temporary squares and keyboard insets.
            if tablet_rotation(current, width, height) {
                let Some(_frame) = env.local_frame(128) else { return };
                let g = current.for_resize(width, height);
                for (key, value) in g.export() {
                    std::env::set_var(key, value);
                }
                // Binder replies are marshalled snapshots. Replace them
                // before notifying ViewRoot, including the new insets.
                install_display_replies(env, false);
                if let Some(class) = env.find_class("android/hardware/display/DisplayManagerGlobal") {
                    if let Some(m) = env.static_method_id(class, "invalidateLocalDisplayInfoCaches", "()V") {
                        env.call_static_void(class, m, &[]);
                    }
                }
                install_window_relayout_result(env);
                install_resized_payload(env);
                let roots = window_roots(env);
                for &root in &roots {
                    if dispatch_tablet_rotation(env, root).is_none() {
                        poke_relayout(env, root);
                    }
                }
                println!(
                    "apphost: tablet rotated to {width}x{height} ({}x{} dp), {} roots",
                    g.width_dp(), g.height_dp(), roots.len(),
                );
                self.awaiting_layout = Some((g.width, g.height, Instant::now() + Duration::from_secs(2)));
                return;
            }
        }
        if let Some((w, h, deadline)) = self.awaiting_layout {
            if Instant::now() >= deadline || surface_view::refresh_rotated(env, w, h).is_some() {
                self.awaiting_layout = None;
            }
        }
    }
}

fn tablet_rotation(g: crate::geometry::Geometry, width: u32, height: u32) -> bool {
    g.width != g.height && (width, height) == (g.height as u32, g.width as u32)
}

#[test]
fn tablet_rotation_ignores_initial_geometry_and_partial_updates() {
    let g = crate::geometry::Geometry::for_window(2000, 1200, Some(240));
    assert!(tablet_rotation(g, 1200, 2000));
    assert!(tablet_rotation(g.for_resize(1200, 2000), 2000, 1200));
    for size in [(2000, 1200), (1200, 1200), (2000, 2000), (2000, 720)] {
        assert!(!tablet_rotation(g, size.0, size.1));
    }
}

// Android 17 posts these callbacks to the root's own handler.
fn dispatch_tablet_rotation(env: &JniEnv, root: JObject) -> Option<()> {
    let class = env.find_class("android/view/ViewRootImpl")?;
    let result = build_window_relayout_result(env, build_window_insets_state(env)?)?;
    let resized = env.method_id(
        class, "dispatchResized", "(Landroid/view/WindowRelayoutResult;ZZIZZ)V",
    )?;
    let new_surface = env.method_id(class, "dispatchGetNewSurface", "()V")?;
    if !env.call_void(root, resized, &[
        JValue { l: result }, JValue { z: 1 }, JValue { z: 1 },
        JValue { i: 0 }, JValue { z: 0 }, JValue { z: 0 },
    ]) {
        return None;
    }
    env.call_void(root, new_surface, &[]).then_some(())
}
