//! Guest side of the Qt host's fallback menu for Android TextViews.
//! All view inspection and actions run on the Android main Looper.

use super::{current_keyboard_root, handle_clipboard_action, text_view_contains};
use crate::jni::{JClass, JObject, JValue, JniEnv};
use pengudroid_proto::{
    text_menu_flag, Message, Role, TEXT_MENU_COPY, TEXT_MENU_CUT, TEXT_MENU_PASTE, TEXT_MENU_PROBE,
    TEXT_MENU_SELECT_ALL,
};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Event {
    surface_id: u32,
    request: u32,
    action: u8,
    point: (f32, f32),
}

static EVENTS: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());

struct Target {
    surface_id: u32,
    request: u32,
    view: usize, // one global JNI ref, released when replaced, used or expired
    selection: (i32, i32),
    created: Instant,
}

// Only the Looper thread uses this. Avoid executable TLS here: on AArch64
// ART also reads slots at fixed offsets from the thread pointer.
static TARGET: Mutex<Option<Target>> = Mutex::new(None);

pub(super) fn enqueue(surface_id: u32, request: u32, action: u8, point: (f32, f32)) {
    let mut events = EVENTS.lock().unwrap();
    if events.len() < 16 {
        events.push_back(Event {
            surface_id,
            request,
            action,
            point,
        });
    }
}

pub(super) fn drain(env: &JniEnv) {
    {
        let mut slot = TARGET.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|t| t.created.elapsed() > Duration::from_secs(15))
        {
            env.delete_global_ref(slot.take().unwrap().view as JObject);
        }
    }
    loop {
        let Some(event) = EVENTS.lock().unwrap().pop_front() else {
            return;
        };
        let Some(_frame) = env.local_frame(64) else {
            return;
        };
        if event.action == TEXT_MENU_PROBE {
            let (actions, toolbar_window) = probe(env, &event).unwrap_or_default();
            // No text or clipboard contents cross this message.
            if let Ok(client) = crate::Client::connect() {
                let _ = client.set_request_timeout(Some(Duration::from_millis(250)));
                if client.handshake(Role::Shim).is_ok() {
                    let _ = client.request(&Message::TextMenuState {
                        surface_id: event.surface_id,
                        request: event.request,
                        actions,
                        toolbar_window,
                    });
                }
            }
        } else {
            let _ = perform(env, &event);
        }
    }
}

struct Editor {
    root: JObject,
    decor: JObject,
    view: JObject,
    text_view: JClass,
}

fn editor(env: &JniEnv) -> Option<Editor> {
    let root = current_keyboard_root(env)?;
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let view_class = env.find_class("android/view/View")?;
    let decor = env.object_field(
        root,
        env.field_id(root_class, "mView", "Landroid/view/View;")?,
    );
    if decor.is_null() {
        return None;
    }
    let focused = env.call_object(
        decor,
        env.method_id(view_class, "findFocus", "()Landroid/view/View;")?,
        &[],
    )?;
    let text_view = env.find_class("android/widget/TextView")?;
    env.is_instance_of(focused, text_view).then_some(Editor {
        root,
        decor,
        view: focused,
        text_view,
    })
}

impl Editor {
    fn allows(&self, env: &JniEnv, action: u8) -> bool {
        let method = match action {
            TEXT_MENU_COPY => "canCopy",
            TEXT_MENU_CUT => "canCut",
            TEXT_MENU_SELECT_ALL => "canSelectAllText",
            _ => return false,
        };
        // TextView's policy covers writable/read-only text and password fields.
        env.method_id(self.text_view, method, "()Z")
            .and_then(|id| env.call_boolean(self.view, id, &[]))
            == Some(true)
    }

    /// TextView decides editability; Qt checks whether the clipboard carries
    /// text. The actual paste uses the editor's InputConnection, as does IME
    /// paste, without depending on Android's ClipboardManager UI policy.
    fn offers(&self, env: &JniEnv, action: u8) -> bool {
        if action != TEXT_MENU_PASTE {
            return self.allows(env, action);
        }
        let query = |name| {
            env.method_id(self.text_view, name, "()Z")
                .and_then(|id| env.call_boolean(self.view, id, &[]))
                == Some(true)
        };
        query("isEnabled") && query("onCheckIsTextEditor")
    }

    fn selection(&self, env: &JniEnv) -> Option<(i32, i32)> {
        let read = |name| env.call_int(self.view, env.method_id(self.text_view, name, "()I")?, &[]);
        Some((read("getSelectionStart")?, read("getSelectionEnd")?))
    }

    fn context_action(&self, env: &JniEnv, name: &str) -> Option<()> {
        let ids = env.find_class("android/R$id")?;
        let id = env.static_int_field(ids, env.static_field_id(ids, name, "I")?);
        let method = env.method_id(self.text_view, "onTextContextMenuItem", "(I)Z")?;
        env.call_boolean(self.view, method, &[JValue { i: id }])?
            .then_some(())
    }
}

fn probe(env: &JniEnv, event: &Event) -> Option<(u8, u64)> {
    if let Some(old) = TARGET.lock().unwrap().take() {
        env.delete_global_ref(old.view as JObject);
    }
    let editor = editor(env)?;
    if text_view_contains(env, editor.root, editor.view, event.point.0, event.point.1) != Some(true)
    {
        return None;
    }
    let toolbar_window = native_toolbar_window(env, editor.decor).unwrap_or(0);
    let actions = (TEXT_MENU_COPY..=TEXT_MENU_SELECT_ALL)
        .filter(|&action| editor.offers(env, action))
        .fold(0, |mask, action| mask | text_menu_flag(action));
    if actions != 0 {
        let target = Target {
            surface_id: event.surface_id,
            request: event.request,
            selection: editor.selection(env)?,
            view: env.new_global_ref(editor.view)? as usize,
            created: Instant::now(),
        };
        *TARGET.lock().unwrap() = Some(target);
    }
    Some((actions, toolbar_window))
}

fn perform(env: &JniEnv, event: &Event) -> Option<()> {
    let target = TARGET.lock().unwrap().take()?;
    let result = (|| {
        let editor = editor(env)?;
        if target.surface_id != event.surface_id
            || target.request != event.request
            || !env.is_same_object(target.view as JObject, editor.view)
            || target.selection != editor.selection(env)?
            || !editor.offers(env, event.action)
        {
            return None;
        }
        match event.action {
            TEXT_MENU_COPY => handle_clipboard_action(env, editor.root, 0),
            TEXT_MENU_CUT => handle_clipboard_action(env, editor.root, 1),
            TEXT_MENU_PASTE => handle_clipboard_action(env, editor.root, 2),
            TEXT_MENU_SELECT_ALL => editor.context_action(env, "selectAll"),
            _ => None,
        }
    })();
    env.delete_global_ref(target.view as JObject);
    result
}

/// Resolve the actual floating-toolbar popup, not merely a non-null ActionMode
/// (Android may have selected text without being able to show its toolbar).
/// The daemon maps this native Surface to a Qt layer; Qt checks it has a frame.
fn native_toolbar_window(env: &JniEnv, decor: JObject) -> Option<u64> {
    let get = |object: JObject, class: JClass, name: &str, ty: &str| {
        let value = env.object_field(object, env.field_id(class, name, ty)?);
        (!value.is_null()).then_some(value)
    };
    let decor_class = env.find_class("com/android/internal/policy/DecorView")?;
    if !env.is_instance_of(decor, decor_class) {
        return None;
    }
    let controller = get(
        decor,
        decor_class,
        "mActionModeController",
        "Lcom/android/internal/policy/ActionModeController;",
    )?;
    let controller_class = env.find_class("com/android/internal/policy/ActionModeController")?;
    let toolbar = get(
        controller,
        controller_class,
        "mFloatingToolbar",
        "Lcom/android/internal/widget/floatingtoolbar/FloatingToolbar;",
    )?;
    let toolbar_class =
        env.find_class("com/android/internal/widget/floatingtoolbar/FloatingToolbar")?;
    if !env.call_boolean(
        toolbar,
        env.method_id(toolbar_class, "isShowing", "()Z")?,
        &[],
    )? {
        return None;
    }
    let popup = get(
        toolbar,
        toolbar_class,
        "mPopup",
        "Lcom/android/internal/widget/floatingtoolbar/FloatingToolbarPopup;",
    )?;
    let local_popup =
        env.find_class("com/android/internal/widget/floatingtoolbar/LocalFloatingToolbarPopup")?;
    if !env.is_instance_of(popup, local_popup) {
        return None;
    }
    let window = get(
        popup,
        local_popup,
        "mPopupWindow",
        "Landroid/widget/PopupWindow;",
    )?;
    let window_class = env.find_class("android/widget/PopupWindow")?;
    let window_decor = get(
        window,
        window_class,
        "mDecorView",
        "Landroid/widget/PopupWindow$PopupDecorView;",
    )?;
    let view_class = env.find_class("android/view/View")?;
    let root = env.call_object(
        window_decor,
        env.method_id(
            view_class,
            "getViewRootImpl",
            "()Landroid/view/ViewRootImpl;",
        )?,
        &[],
    )?;
    let root_class = env.find_class("android/view/ViewRootImpl")?;
    let surface = get(root, root_class, "mSurface", "Landroid/view/Surface;")?;
    let surface_class = env.find_class("android/view/Surface")?;
    Some(env.long_field(surface, env.field_id(surface_class, "mNativeObject", "J")?) as u64)
}
