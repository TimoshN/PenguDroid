//! Silica tablet viewport changes. Polling only publishes the latest size;
//! ViewRoot, configuration and SurfaceView callbacks belong to the main Looper.
use super::{
    build_window_insets_state, build_window_relayout_result, current_activity_thread, geometry,
    install_display_replies, new_configuration,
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
            let g = current.for_resize(width, height);
            // Ignore the initial echo and unsupported (clamped) dimensions.
            if g != current && (g.width as u32, g.height as u32) == (width, height) {
                let Some(_frame) = env.local_frame(128) else { return };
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
                // ActivityThread builds the activity callback from its current
                // process configuration, not the ViewRoot's frame. Publish the
                // new base before dispatchResized, just like a system_server
                // ConfigurationChangeItem preceding the window callbacks.
                if update_process_configuration(env).is_none() {
                    eprintln!("apphost: cannot update ActivityThread display configuration");
                }
                let roots = window_roots(env);
                for &root in &roots {
                    if dispatch_tablet_rotation(env, root).is_none() {
                        poke_relayout(env, root);
                    }
                    invalidate_view_tree(env, root);
                }
                println!(
                    "apphost: tablet resized to {width}x{height} ({}x{} dp), {} roots",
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

/// Silica publishes each axis separately during output handoff. Require two
/// consecutive 250 ms polls of the same item before resizing Android. Unlike
/// rotation, moving to a monitor need not exchange axes or change orientation.
/// The keyboard overlays the item (_resizeContent: false), so it is not a resize.
#[derive(Default)]
pub(super) struct Viewport {
    previous: Option<(u32, u32)>,
    published: Option<(u32, u32)>,
}

impl Viewport {
    pub(super) fn changed(&mut self, width: u32, height: u32) -> bool {
        let size = (width, height);
        if self.previous.replace(size) != Some(size)
            || self.published == Some(size)
            || width == 0
            || height == 0
        {
            return false;
        }
        self.published = Some(size);
        true
    }
}

#[test]
fn tablet_viewport_follows_settled_output_and_panel_changes() {
    let mut viewport = Viewport::default();
    let mut published = Vec::new();
    for (w, h) in [
        (2000, 1200), (2000, 1200), (2000, 1200),
        (2000, 2560), (1440, 2560), (1440, 1440), (2560, 1440),
        (2560, 1344), (2560, 1344), (2560, 1344),
        (2560, 1440), (2560, 1440),
        (0, 0), (0, 0), (2000, 1200), (2000, 1200),
        (1200, 1200), (1200, 2000), (1200, 2000),
    ] {
        if viewport.changed(w, h) {
            published.push((w, h));
        }
    }
    assert_eq!(published, [
        (2000, 1200), (2560, 1344), (2560, 1440), (2000, 1200), (1200, 2000),
    ]);
}

fn update_process_configuration(env: &JniEnv) -> Option<()> {
    let thread = current_activity_thread(env)?;
    let class = env.find_class("android/app/ActivityThread")?;
    let handle = env.method_id(
        class, "handleConfigurationChanged", "(Landroid/content/res/Configuration;I)V",
    )?;
    let config = new_configuration(env)?;
    env.call_void(thread, handle, &[
        JValue { l: config },
        JValue { i: 0 }, // Context.DEVICE_ID_DEFAULT
    ]).then_some(())
}

// Relayout and a full EGL redraw still reuse the cached bitmap of a
// fixed-size software layer. Invalidate descendants as well as the decor,
// once on the main Looper before drawing into the replacement viewport.
fn invalidate_view_tree(env: &JniEnv, root: JObject) -> Option<()> {
    let class = env.find_class("android/view/ViewRootImpl")?;
    let view = env.object_field(root, env.field_id(class, "mView", "Landroid/view/View;")?);
    if view.is_null() {
        return None;
    }
    let invalidate = env.method_id(class, "invalidateWorld", "(Landroid/view/View;)V")?;
    env.call_void(root, invalidate, &[JValue { l: view }]).then_some(())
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
