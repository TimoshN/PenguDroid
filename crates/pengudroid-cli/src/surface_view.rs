//! Capture SurfaceView metadata on the Android thread doing Surface.copyFrom.
//! An EGL render thread cannot safely walk the Java view hierarchy later.
use super::{shim_symbol, window_roots, JClass, JFieldId, JObject, JValue, JniEnv};
use crate::jni::JNativeMethod;
use pengudroid_proto::SurfaceViewLayout;
use std::sync::OnceLock;
use std::ffi::c_void;

type Lookup = unsafe extern "C" fn(*mut c_void, i64, u32, *mut SurfaceViewLayout) -> bool;

pub(super) fn install() {
    if std::env::var_os("PENGUDROID_QT_HOST").is_none() {
        return;
    }
    if let Some(setter) = shim_symbol("__pengudroid_set_surface_view_lookup_v3") {
        let setter: extern "C" fn(Lookup) = unsafe { std::mem::transmute(setter) };
        setter(lookup);
    }
}

// API 37. Read fields, not app-overridable ViewGroup accessors during layout.
struct Fields {
    group: JClass,
    children: JFieldId,
    count: JFieldId,
    surface_view: JClass,
    queue: JFieldId,
    native: JFieldId,
    sub_layer: JFieldId,
    screen: JFieldId,
    edges: [JFieldId; 4],
}

impl Fields {
    fn load(env: &JniEnv) -> Option<Self> {
        let group = env.find_class("android/view/ViewGroup")?;
        let surface_view = env.find_class("android/view/SurfaceView")?;
        let queue = env.find_class("android/graphics/BLASTBufferQueue")?;
        let rect = env.find_class("android/graphics/Rect")?;
        Some(Self {
            group,
            children: env.field_id(group, "mChildren", "[Landroid/view/View;")?,
            count: env.field_id(group, "mChildrenCount", "I")?,
            surface_view,
            queue: env.field_id(
                surface_view,
                "mBlastBufferQueue",
                "Landroid/graphics/BLASTBufferQueue;",
            )?,
            native: env.field_id(queue, "mNativeObject", "J")?,
            sub_layer: env.field_id(surface_view, "mSubLayer", "I")?,
            screen: env.field_id(surface_view, "mScreenRect", "Landroid/graphics/Rect;")?,
            edges: [
                env.field_id(rect, "left", "I")?,
                env.field_id(rect, "top", "I")?,
                env.field_id(rect, "right", "I")?,
                env.field_id(rect, "bottom", "I")?,
            ],
        })
    }

    fn visit<T>(
        &self,
        env: &JniEnv,
        view: JObject,
        depth: u32,
        visit: &mut impl FnMut(JObject, i64, [i32; 5]) -> Option<T>,
    ) -> Option<T> {
        if view.is_null() || depth >= 96 {
            return None;
        }
        if env.is_instance_of(view, self.surface_view) {
            let bbq = env.object_field(view, self.queue);
            let rect = env.object_field(view, self.screen);
            if bbq.is_null() || rect.is_null() {
                return None;
            }
            let [l, t, r, b] = self.edges.map(|edge| env.int_field(rect, edge));
            let layout = [env.int_field(view, self.sub_layer), l, t, r, b];
            return visit(view, env.long_field(bbq, self.native), layout);
        }
        if !env.is_instance_of(view, self.group) {
            return None;
        }
        let children = env.object_field(view, self.children);
        if children.is_null() {
            return None;
        }
        let count = env
            .int_field(view, self.count)
            .min(env.array_length(children));
        for index in 0..count {
            let _frame = env.local_frame(8)?;
            let child = env.array_get(children, index);
            if let Some(layout) = self.visit(env, child, depth + 1, visit) {
                return Some(layout);
            }
        }
        None
    }
}

/// Run on the main Looper after the new root has completed layout. A BLAST
/// queue can survive an axis swap, but the EGL producer and its destination
/// were created for the old axes. Give fullscreen views a normal surface
/// destruction/creation pair without restarting their Activity or touching
/// fixed-size video buffers.
pub(super) fn refresh_rotated(env: &JniEnv, width: i32, height: i32) -> Option<()> {
    let _frame = env.local_frame(64)?;
    let fields = Fields::load(env)?;
    let class = fields.surface_view;
    let stopped = env.field_id(class, "mWindowStopped", "Z")?;
    let created = env.field_id(class, "mSurfaceCreated", "Z")?;
    let requested = [
        env.field_id(class, "mRequestedWidth", "I")?,
        env.field_id(class, "mRequestedHeight", "I")?,
    ];
    let set = env.method_id(class, "setWindowStopped", "(Z)V")?;
    let root = env.find_class("android/view/ViewRootImpl")?;
    let decor = env.field_id(root, "mView", "Landroid/view/View;")?;
    let w = env.field_id(root, "mWidth", "I")?;
    let h = env.field_id(root, "mHeight", "I")?;
    let mut laid_out = false;
    for root in window_roots(env) {
        if (env.int_field(root, w), env.int_field(root, h)) != (width, height) {
            continue;
        }
        laid_out = true;
        fields.visit(env, env.object_field(root, decor), 0, &mut |view, id, rect| {
            if id != 0 && rect[1..] == [0, 0, width, height]
                && !env.boolean_field(view, stopped) && env.boolean_field(view, created)
                && requested.iter().all(|&f| env.int_field(view, f) <= 0)
            {
                println!("apphost: rotating fullscreen SurfaceView queue={id:#x} {width}x{height}");
                env.call_void(view, set, &[JValue { z: 1 }]);
                env.call_void(view, set, &[JValue { z: 0 }]);
            }
            None::<()>
        });
    }
    laid_out.then_some(())
}

/// Canvas transforms change HWUI's final destination without a layout pass.
/// Install lazily and use only a control ID in callbacks, never a native pointer.
fn watch_position(env: &JniEnv, view: JObject, control: u32) -> Option<()> {
    static WATCH: OnceLock<Option<(usize, usize, usize)>> = OnceLock::new();
    let _frame = env.local_frame(24)?;
    let &(class, method, field) = WATCH.get_or_init(|| {
        let report = shim_symbol("__pengudroid_report_surface_position")?;
        let class = env.load_embedded_class(
            include_bytes!("../../../runtime/surface/classes.dex"),
            "org.pengudroid.runtime.SurfacePosition",
        )?;
        if !env.register_natives(class, &[JNativeMethod::new(c"report", c"(IIIII)V", report)]) {
            return None;
        }
        let method = env.static_method_id(class, "watch", "(Landroid/graphics/RenderNode;I)V")?;
        let field = env.field_id(env.find_class("android/view/View")?, "mRenderNode", "Landroid/graphics/RenderNode;")?;
        Some((env.new_global_ref(class)? as usize, method as usize, field as usize))
    }).as_ref()?;
    let node = env.object_field(view, field as _);
    if !node.is_null() {
        env.call_static_void(class as _, method as _, &[JValue { l: node }, JValue { i: control as i32 }]);
    }
    Some(())
}

unsafe extern "C" fn lookup(raw: *mut c_void, queue: i64, control: u32, out: *mut SurfaceViewLayout) -> bool {
    let env = JniEnv(raw);
    let result = (|| {
        let _frame = env.local_frame(64)?;
        let fields = Fields::load(&env)?;
        let root = env.find_class("android/view/ViewRootImpl")?;
        let decor = env.field_id(root, "mView", "Landroid/view/View;")?;
        let params = env.field_id(root, "mWindowAttributes", "Landroid/view/WindowManager$LayoutParams;")?;
        let kind = env.field_id(env.find_class("android/view/WindowManager$LayoutParams")?, "type", "I")?;
        window_roots(&env).into_iter().find_map(|root| {
            let [sub_layer, x, y, right, bottom] =
                fields.visit(&env, env.object_field(root, decor), 0, &mut |view, id, layout| {
                    if id != queue {
                        return None;
                    }
                    if control != 0 {
                        let _ = watch_position(&env, view, control);
                        env.exception_clear();
                    }
                    Some(layout)
                })?;
            let attrs = env.object_field(root, params);
            // Match register_window_layers: a ViewRoot survives replacement
            // of both the native window and the daemon's popup surface.
            let window_root = if !attrs.is_null() && env.int_field(attrs, kind) > 1 {
                let system = env.find_class("java/lang/System")?;
                let hash = env.static_method_id(system, "identityHashCode", "(Ljava/lang/Object;)I")?;
                env.call_static_int(system, hash, &[JValue { l: root }])? as u32
            } else {
                0
            };
            Some(SurfaceViewLayout { sub_layer, rect: [x, y, right, bottom], window_root })
        })
    })();
    if !env.exception_check() {
        return false;
    }
    if let Some(layout) = result {
        out.write(layout);
        return true;
    }
    false
}
