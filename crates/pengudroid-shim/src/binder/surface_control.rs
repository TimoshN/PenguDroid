//! Identity of an Android SurfaceControl, independent of the current buffer.
//!
//! BufferQueue producers can be replaced during relayout while a transaction
//! still refers to the same layer. Do not use a buffer, a ViewRoot, or its size
//! as the layer's identity. This records creation/attachment; it does not yet
//! apply SurfaceFlinger transactions to the presenter.

use super::{
    after_interface_token, read_string16, u32_at, BINDER_TYPE_BINDER, BINDER_TYPE_HANDLE,
    NEXT_HANDLE,
};
use pengudroid_proto::SurfaceViewLayout;
use std::collections::{BTreeMap, HashMap};
use std::sync::{atomic::Ordering, LazyLock, Mutex};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum WindowToken {
    Handle(u32),
    Local { binder: u64, cookie: u64 },
}

fn token(data: &[u8], at: usize) -> Option<Option<WindowToken>> {
    let read_u64 = |at| Some(u64::from_ne_bytes(data.get(at..at + 8)?.try_into().ok()?));
    let stability = u32_at(data, at + 24)?;
    if !matches!(stability, 0 | 3 | 0xc | 0x3f) {
        return None;
    }
    let handle = read_u64(at + 8)?;
    let cookie = read_u64(at + 16)?;
    match u32_at(data, at)? {
        BINDER_TYPE_HANDLE if cookie == 0 => {
            Some(Some(WindowToken::Handle(u32::try_from(handle).ok()?)))
        }
        BINDER_TYPE_BINDER if handle == 0 && cookie == 0 => Some(None),
        BINDER_TYPE_BINDER if handle != 0 && cookie != 0 => Some(Some(WindowToken::Local {
            binder: handle,
            cookie,
        })),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layer {
    pub id: u32,
    pub parent: Option<u32>,
    pub flags: u32,
}

#[derive(Clone, Copy)]
struct Producer {
    control: u32,
    // A ViewRoot producer has no SurfaceView layout.
    layout: Option<SurfaceViewLayout>,
    // Explicit NDK producer request, independent of the Java view's bounds.
    buffer_size: Option<(u32, u32)>,
    // Final HWUI position, including ancestor transforms, independent
    // of the provisional destination captured during Java layout.
    render_rect: Option<[i32; 4]>,
}

#[derive(Default)]
struct Scene {
    by_id: BTreeMap<u32, Layer>,
    windows: HashMap<WindowToken, Layer>,
    surfaces: HashMap<usize, Producer>,
}

static SCENE: LazyLock<Mutex<Scene>> = LazyLock::new(Default::default);

impl Scene {
    fn producer_key(&self, window: usize) -> Option<usize> {
        if self.surfaces.contains_key(&window) {
            Some(window)
        } else {
            window.checked_sub(2 * std::mem::size_of::<usize>())
        }
    }

    fn producer(&self, window: usize) -> Option<Producer> {
        self.surfaces.get(&self.producer_key(window)?).copied()
    }

    fn allocate(&mut self, parent: Option<u32>, flags: u32) -> Layer {
        let id = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
        let layer = Layer { id, parent, flags };
        self.by_id.insert(id, layer);
        // Metadata is useful for tracing or later attaching a BLAST queue;
        // Binder identities themselves are never reused on eviction. Bound
        // retained creation records even if a guest never releases a layer.
        if self.by_id.len() > 8192 {
            self.by_id.pop_first();
        }
        layer
    }

    fn root(&mut self, window: WindowToken) -> Layer {
        if let Some(&known) = self.windows.get(&window) {
            return known;
        }
        if self.windows.len() >= 512 {
            // Fail open for drawing, but do not admit an unbounded token map.
            return self.allocate(None, 0);
        }
        let layer = self.allocate(None, 0);
        self.windows.insert(window, layer);
        layer
    }
}

pub(super) fn root(data: &[u8]) -> Layer {
    let window = after_interface_token(data, "android.view.IWindowSession")
        .and_then(|args| token(args, 0))
        .flatten();
    let mut scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    match window {
        Some(window) => scene.root(window),
        None => scene.allocate(None, 0),
    }
}

pub(super) fn remove_root(data: &[u8]) {
    if let Some(window) = after_interface_token(data, "android.view.IWindowSession")
        .and_then(|args| token(args, 0))
        .flatten()
    {
        SCENE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .windows
            .remove(&window);
    }
}

pub(super) fn create(data: &[u8]) -> Option<(Layer, String)> {
    let args = after_interface_token(data, "android.gui.ISurfaceComposerClient")?;
    // API 37 createSurface(@utf8InCpp String name, int flags,
    // @nullable IBinder parent, in LayerMetadata metadata). utf8InCpp is
    // still marshalled as String16. Never dereference a guest binder token.
    let (name, at) = read_string16(args, 0)?;
    let flags = u32_at(args, at)?;
    let parent = match token(args, at + 4)? {
        Some(WindowToken::Handle(parent)) => Some(parent),
        _ => None,
    };
    let layer = SCENE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .allocate(parent, flags);
    Some((layer, name.unwrap_or_default()))
}

pub(crate) fn lookup(id: u32) -> Option<Layer> {
    let scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    scene
        .by_id
        .get(&id)
        .copied()
        .or_else(|| scene.windows.values().find(|layer| layer.id == id).copied())
}

pub(crate) fn attach_surface(surface: usize, id: u32) {
    if surface != 0 && id != 0 {
        SCENE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .surfaces
            .insert(
                surface,
                Producer {
                    control: id,
                    layout: None,
                    buffer_size: None,
                    render_rect: None,
                },
            );
    }
}

pub(crate) fn detach_surface(surface: usize, id: u32) {
    let mut scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    if scene
        .surfaces
        .get(&surface)
        .is_some_and(|p| p.control == id)
    {
        scene.surfaces.remove(&surface);
    }
}

/// A tracked BLAST Surface is known by its producer, not by its dimensions.
/// EGL may pass the base ANativeWindow subobject instead of android::Surface.
#[no_mangle]
pub extern "C" fn __pengudroid_blast_surface_layer(window: usize) -> u32 {
    let scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    scene.producer(window).map_or(0, |p| p.control)
}

pub(crate) fn set_view_layout(surface: usize, layout: SurfaceViewLayout) {
    let mut scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(producer) = scene.surfaces.get_mut(&surface) {
        producer.layout = Some(layout);
    }
}

/// Called only after a successful ANativeWindow_setBuffersGeometry. The
/// dimensions apply to this producer only; (0,0) restores the default size.
pub(crate) fn set_buffer_geometry(window: usize, width: i32, height: i32) {
    let mut scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(key) = scene.producer_key(window) else { return };
    let Some(producer) = scene.surfaces.get_mut(&key) else { return };
    producer.buffer_size = (width > 0 && height > 0).then_some((width as u32, height as u32));
}

/// The EGL shim allocates its own FBO instead of dequeueing a GraphicBuffer.
/// Return the requested size as width:height (high:low), or zero for default.
#[no_mangle]
pub extern "C" fn __pengudroid_surface_view_buffer_size(window: usize, control: u32) -> u64 {
    let scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    scene.producer(window)
        .filter(|p| p.control == control && p.layout.is_some())
        .and_then(|p| p.buffer_size)
        .map_or(0, |(w,h)| (u64::from(w) << 32) | u64::from(h))
}

/// RenderThread callback. Coalesce to the latest rect; never wait for IPC
/// here. Late callbacks for a detached producer must not move its successor.
#[no_mangle]
pub extern "C" fn __pengudroid_report_surface_position(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    control: u32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
) {
    let rect = if right <= left || bottom <= top {
        [0; 4]
    } else {
        [left, top, right, bottom]
    };
    let mut scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    for producer in scene.surfaces.values_mut() {
        if producer.control == control {
            producer.render_rect = Some(rect);
        }
    }
}

pub(crate) fn video_rect(surface: usize, control: u32) -> Option<[i32; 4]> {
    let scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    let producer = scene.surfaces.get(&surface)?;
    if producer.control != control {
        return None;
    }
    producer.render_rect.or_else(|| producer.layout.map(|l| l.rect))
}

pub(crate) fn view_layout(window: usize) -> Option<(u32, SurfaceViewLayout)> {
    let scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    let producer = scene.producer(window)?;
    Some((producer.control, producer.layout?))
}

/// # Safety
/// `out` must point to a writable SurfaceViewLayout.
#[no_mangle]
pub unsafe extern "C" fn __pengudroid_surface_view_layout_v2(
    window: usize,
    out: *mut SurfaceViewLayout,
) -> u32 {
    let Some((control, layout)) = view_layout(window) else {
        return 0;
    };
    out.write(layout);
    control
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_matched_view_gets_order_and_replacement_drops_old_geometry() {
        let surface = 0x1234_5670;
        let window = surface + 2 * std::mem::size_of::<usize>();
        let layout = SurfaceViewLayout {
            sub_layer: -2,
            rect: [0, 270, 1080, 2190],
            window_root: 42,
        };
        let mut out = SurfaceViewLayout::default();
        attach_surface(surface, 51);
        assert_eq!(
            unsafe { __pengudroid_surface_view_layout_v2(window, &mut out) },
            0
        );
        set_view_layout(surface, layout);
        assert_eq!(
            unsafe { __pengudroid_surface_view_layout_v2(window, &mut out) },
            51
        );
        assert_eq!(layout, out);
        attach_surface(surface, 65);
        detach_surface(surface, 51);
        assert_eq!(__pengudroid_blast_surface_layer(window), 65);
        assert_eq!(
            unsafe { __pengudroid_surface_view_layout_v2(window, &mut out) },
            0
        );
        detach_surface(surface, 65);
        assert_eq!(__pengudroid_blast_surface_layer(window), 0);
    }

    #[test]
    fn surface_view_buffer_size_is_not_the_destination_or_the_next_producer() {
        let surface = 0x7123_4500;
        let window = surface + 2 * std::mem::size_of::<usize>();
        let layout = SurfaceViewLayout { rect: [0, 0, 2000, 1200], ..Default::default() };
        let size = __pengudroid_surface_view_buffer_size;
        attach_surface(surface, 501);
        set_buffer_geometry(window, 1800, 1080);
        assert_eq!(size(window, 501), 0); // not yet a SurfaceView
        set_view_layout(surface, layout);
        assert_eq!(size(window, 501), (1800u64 << 32) | 1080);
        assert_eq!(size(surface, 501), size(window, 501));
        assert_eq!(size(window, 502), 0);
        assert_eq!(view_layout(window), Some((501, layout)));
        set_buffer_geometry(window, 0, 0);
        assert_eq!(size(window, 501), 0);
        set_buffer_geometry(window, 900, 540);
        attach_surface(surface, 502);
        set_view_layout(surface, layout);
        assert_eq!(size(window, 501), 0);
        assert_eq!(size(window, 502), 0);
        detach_surface(surface, 502);
    }

    #[test]
    fn render_position_is_coalesced_and_scoped_to_the_live_control() {
        let surface = 0x3456_7800;
        let report = |control, y| __pengudroid_report_surface_position(
            std::ptr::null_mut(), std::ptr::null_mut(), control, 0, y, 1080, y + 1920
        );
        attach_surface(surface, 9001);
        let layout = SurfaceViewLayout { rect: [0, 270, 1080, 2190], ..Default::default() };
        set_view_layout(surface, layout);
        assert_eq!(video_rect(surface, 9001), Some(layout.rect));
        report(9001, 320);
        report(9001, 600);
        assert_eq!(video_rect(surface, 9001), Some([0, 600, 1080, 2520]));
        attach_surface(surface, 9002);
        set_view_layout(surface, layout);
        report(9001, 800);
        assert_eq!(video_rect(surface, 9001), None);
        assert_eq!(video_rect(surface, 9002), Some(layout.rect));
        detach_surface(surface, 9002);
    }

    #[test]
    fn distinct_layers_even_when_name_and_parent_would_match() {
        let mut scene = Scene::default();
        let one = scene.root(WindowToken::Handle(10));
        assert_eq!(scene.root(WindowToken::Handle(10)), one);
        let two = scene.root(WindowToken::Handle(11));
        assert_ne!(one.id, two.id);
        let left = scene.allocate(Some(one.id), 0x100);
        let right = scene.allocate(Some(one.id), 0x100);
        assert_ne!(left.id, right.id);
        assert_eq!(left.parent, Some(one.id));
        assert_eq!(right.parent, Some(one.id));
    }
}
