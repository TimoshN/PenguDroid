//! Project WindowManagerGlobal's application windows into one bottom-to-top
//! snapshot. This is the hosted window policy, not the order of EGL swaps.
use crate::jni::{JClass, JFieldId, JMethodId, JObject, JniEnv};
use pengudroid_proto::{Message, WindowPlane, MAX_SCENE_WINDOWS};

#[derive(Clone, Copy)]
struct Window {
    root: u32,
    kind: i32,
    parent: Option<usize>,
    alpha: f32,
}

// Android 17 WindowManagerPolicy.getSubWindowLayerFromTypeLw.
fn sub_layer(kind: i32) -> i32 {
    match kind {
        1001 => -2,              // media
        1004 => -1,              // media overlay
        1000 | 1003 | 1006 => 1, // panel, attached dialog, caption
        1002 => 2,               // sub-panel
        1005 => 3,               // above sub-panel
        _ => 0,
    }
}

fn flatten(windows: &[Window]) -> Option<Vec<WindowPlane>> {
    if windows.is_empty() || windows.len() > MAX_SCENE_WINDOWS {
        return None;
    }
    let base = windows
        .iter()
        .rposition(|w| w.kind == 1 && w.alpha > 0.0)
        .or_else(|| windows.iter().rposition(|w| w.kind == 1))?;
    let mut children = vec![Vec::new(); windows.len()];
    let mut roots = vec![base];
    for (i, w) in windows.iter().enumerate() {
        if w.kind == 1 {
            continue;
        }
        if w.root == 0 || windows[..i].iter().any(|old| old.root == w.root) {
            return None;
        }
        if (1000..=1999).contains(&w.kind) {
            // An attached window can only refer to an already added root.
            let parent = w.parent.filter(|&p| p < i).unwrap_or(base);
            children[parent].push(i);
        } else {
            roots.push(i);
        }
    }
    for siblings in &mut children {
        // WindowState: new negative siblings go below existing peers;
        // new positive siblings go above them.
        siblings.sort_unstable_by_key(|&i| {
            let z = sub_layer(windows[i].kind);
            (z, if z < 0 { usize::MAX - i } else { i })
        });
    }

    fn visit(
        i: usize,
        inherited: f32,
        windows: &[Window],
        children: &[Vec<usize>],
        out: &mut Vec<WindowPlane>,
    ) {
        let w = windows[i];
        let alpha = inherited * w.alpha;
        let siblings = &children[i];
        let mid = siblings.partition_point(|&child| sub_layer(windows[child].kind) < 0);
        for &child in &siblings[..mid] {
            visit(child, alpha, windows, children, out);
        }
        out.push(WindowPlane {
            root: if w.kind == 1 { 0 } else { w.root },
            opacity: (alpha * 255.0).round() as u8,
        });
        for &child in &siblings[mid..] {
            visit(child, alpha, windows, children, out);
        }
    }

    let mut out = Vec::with_capacity(windows.len());
    for i in roots {
        visit(i, 1.0, windows, &children, &mut out);
    }
    // A subwindow of a stopped activity must not leak onto the current one.
    for (i, w) in windows.iter().enumerate() {
        if w.kind == 1 && i != base {
            for &child in &children[i] {
                visit(child, 0.0, windows, &children, &mut out);
            }
        }
    }
    Some(out)
}

// Both touch and keyboard use this order. A LayoutParams type is not a
// Z value: a new TYPE_APPLICATION dialog (2) covers a type 99 viewer.
#[derive(Clone, Default)]
pub(super) struct InputOrder {
    ranks: std::sync::Arc<[i32]>,
}

static INPUT: std::sync::Mutex<Option<(i32, InputOrder)>> = std::sync::Mutex::new(None);

fn generation(env: &JniEnv, roots: JObject) -> Option<i32> {
    let field = env.field_id(env.find_class("java/util/AbstractList")?, "modCount", "I")?;
    Some(env.int_field(roots, field))
}

impl InputOrder {
    fn new(windows: &[Window], planes: &[WindowPlane]) -> Self {
        let ranks = windows
            .iter()
            .map(|w| {
                let id = if w.kind == 1 { 0 } else { w.root };
                planes
                    .iter()
                    .position(|p| p.root == id)
                    .map_or(-1, |i| i as i32)
            })
            .collect();
        Self { ranks }
    }

    pub(super) fn current(env: &JniEnv, roots: JObject, count: i32) -> Self {
        if count > 1 {
            if let Some(version) = generation(env, roots) {
                let snapshot = INPUT.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((saved, order)) = snapshot.as_ref() {
                    if *saved == version && order.ranks.len() == count as usize {
                        return order.clone();
                    }
                }
            }
        }
        Self::default()
    }

    pub(super) fn rank(&self, kind: i32, index: i32) -> (i32, i32) {
        // Before the first snapshot (or while the roots are changing), use
        // insertion order among ordinary non-base application windows.
        let fallback = if (2..=99).contains(&kind) { 2 } else { kind };
        (
            self.ranks.get(index as usize).copied().unwrap_or(fallback),
            index,
        )
    }
}

/// The Looper can become idle immediately after removal. Don't let the
/// periodic geometry throttle swallow the final window membership change.
/// API 37 keeps one ArrayList for the lifetime of WindowManagerGlobal.
pub(super) struct Membership {
    roots: JObject,
    mod_count: JFieldId,
    last: Option<i32>,
}

impl Membership {
    /// Called in the outer JNI frame that also owns the main Looper.
    pub(super) fn observe(env: &JniEnv) -> Option<Self> {
        std::env::var_os("PENGUDROID_QT_HOST")?;
        let class = env.find_class("android/view/WindowManagerGlobal")?;
        let get =
            env.static_method_id(class, "getInstance", "()Landroid/view/WindowManagerGlobal;")?;
        let wmg = env.call_static_object(class, get, &[])?;
        let roots = env.object_field(wmg, env.field_id(class, "mRoots", "Ljava/util/ArrayList;")?);
        if roots.is_null() {
            return None;
        }
        let mod_count = env.field_id(env.find_class("java/util/AbstractList")?, "modCount", "I")?;
        Some(Self {
            roots,
            mod_count,
            last: None,
        })
    }

    pub(super) fn changed(&mut self, env: &JniEnv) -> bool {
        let next = env.int_field(self.roots, self.mod_count);
        self.last.replace(next) != Some(next)
    }
}

/// All JNI handles are local to the same register_window_layers pass.
pub(super) struct Capture {
    activity: u32,
    get_token: JMethodId,
    token: JFieldId,
    alpha: JFieldId,
    tokens: Vec<JObject>,
    windows: Vec<Window>,
}

impl Capture {
    pub(super) fn new(env: &JniEnv, root: JClass, params: JClass) -> Option<Self> {
        let activity = std::env::var("PENGUDROID_SURFACE_ID").ok()?.parse().ok()?;
        Some(Self {
            activity,
            get_token: env.method_id(root, "getWindowToken", "()Landroid/os/IBinder;")?,
            token: env.field_id(params, "token", "Landroid/os/IBinder;")?,
            alpha: env.field_id(params, "alpha", "F")?,
            tokens: Vec::new(),
            windows: Vec::new(),
        })
    }

    pub(super) fn add(
        &mut self,
        env: &JniEnv,
        root: JObject,
        params: JObject,
        id: u32,
        kind: i32,
        visible: bool,
    ) {
        let parent = if (1000..=1999).contains(&kind) {
            let token = env.object_field(params, self.token);
            self.tokens.iter().position(|&old| {
                !token.is_null() && !old.is_null() && env.is_same_object(token, old)
            })
        } else {
            None
        };
        self.tokens.push(
            env.call_object(root, self.get_token, &[])
                .unwrap_or(std::ptr::null_mut()),
        );
        let alpha = env.get_float_field(params, self.alpha);
        self.windows.push(Window {
            root: id,
            kind,
            parent,
            alpha: if visible && alpha.is_finite() {
                alpha.clamp(0.0, 1.0)
            } else {
                0.0
            },
        });
    }

    pub(super) fn publish(self, env: &JniEnv, roots: JObject, send: impl FnOnce(Message) -> bool) {
        use std::sync::Mutex;
        static LAST: Mutex<Option<Message>> = Mutex::new(None);
        let Some(planes) = flatten(&self.windows) else {
            return;
        };
        // Only store integer positions, never JNI references from the Looper.
        if let Some(version) = generation(env, roots) {
            let order = InputOrder::new(&self.windows, &planes);
            *INPUT.lock().unwrap_or_else(|e| e.into_inner()) = Some((version, order));
        }
        let next = Message::WindowScene {
            surface_id: self.activity,
            planes,
        };
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_ref() != Some(&next) && send(next.clone()) {
            if std::env::var_os("PENGUDROID_TRACE_SURFACE_GRAPH").is_some() {
                eprintln!("apphost: {next:?}");
            }
            *last = Some(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(root: u32, kind: i32, parent: Option<usize>) -> Window {
        Window {
            root,
            kind,
            parent,
            alpha: 1.0,
        }
    }

    #[test]
    fn window_policy_places_media_below_owner_and_panels_above() {
        let planes = flatten(&[
            w(9, 1, None),
            w(1, 1002, Some(0)),
            w(2, 1000, Some(0)),
            w(3, 1004, Some(0)),
            w(4, 1001, Some(0)),
            w(5, 1001, Some(0)),
            w(6, 1000, Some(0)),
            w(7, 99, None),
            w(8, 1000, Some(7)),
        ])
        .unwrap();
        assert_eq!(
            planes.iter().map(|p| p.root).collect::<Vec<_>>(),
            [5, 4, 3, 0, 2, 6, 1, 7, 8]
        );
    }

    #[test]
    fn dialog_takes_input_over_viewer_and_its_attached_panel() {
        let windows = [
            w(1, 1, None),
            w(2, 99, None),
            w(3, 2, None),
            w(4, 1002, Some(1)),
        ];
        let order = InputOrder::new(&windows, &flatten(&windows).unwrap());
        assert!(order.rank(2, 2) > order.rank(99, 1));
        assert!(order.rank(2, 2) > order.rank(1002, 3));
        assert!(order.rank(1002, 3) > order.rank(99, 1));
        let pending = InputOrder::default();
        assert!(pending.rank(2, 2) > pending.rank(99, 1));
        assert!(pending.rank(99, 2) > pending.rank(2, 1));
    }

    #[test]
    fn attached_windows_inherit_opacity_and_visibility() {
        let mut group = [w(1, 1, None), w(2, 2, None), w(3, 1000, Some(1))];
        group[1].alpha = 0.5;
        group[2].alpha = 0.5;
        assert_eq!(flatten(&group).unwrap()[2].opacity, 64);
        group[1].alpha = 0.0;
        assert_eq!(flatten(&group).unwrap()[2].opacity, 0);
    }
}
