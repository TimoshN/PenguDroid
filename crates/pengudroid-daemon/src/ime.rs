//! Maliit input-method integration over its peer-to-peer D-Bus socket.
//!
//! The connection and input context live for the daemon lifetime. Text contents
//! are deliberately not logged: they can contain passwords or PIN codes.

use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use zbus::blocking::{connection::Builder as ConnectionBuilder, Proxy};
use zbus::zvariant::Value;

const SERVER_PATH: &str = "/com/meego/inputmethod/uiserver1";
const SERVER_INTERFACE: &str = "com.meego.inputmethod.uiserver1";
const CONTEXT_PATH: &str = "/com/meego/inputmethod/inputcontext";

pub enum ImeEvent {
    Commit(String),
    Preedit(String),
    Key { key: i32, text: String },
    FinishComposing,
}

/// What a text-input panel (an IME) must be able to do for the guest.
///
/// The daemon only ever speaks this contract: the Android side asks it to
/// show or hide the keyboard and it hands back whatever the user typed. *How*
/// the keyboard is produced is the backend's business — Maliit over D-Bus,
/// a Qt input method in the presentation host, or something else entirely.
/// Swapping the presentation layer must not touch the Android side.
pub trait ImeBackend: Send {
    /// Show (`true`) or hide (`false`) the on-screen keyboard.
    fn set_visible(&mut self, visible: bool) -> Result<(), String>;
    /// Whether the panel is currently shown, as far as the backend knows.
    fn is_visible(&self) -> bool;
    /// Take every input event produced since the last call.
    fn take_events(&mut self) -> Vec<ImeEvent>;
    /// The panel hid itself (the user dismissed it) and the guest's
    /// composing state must be reset.
    fn took_hide_initiative(&mut self) -> bool {
        false
    }
}

/// Translate the panel's events into the guest's input kinds.
///
/// Pure: no I/O, no backend state. Keeps the policy in one place so every
/// backend feeds the guest identically. Returns the events plus whether the
/// panel finished a composition on its own.
pub fn translate(events: Vec<ImeEvent>) -> (Vec<pengudroid_proto::InputKind>, bool) {
    use pengudroid_proto::InputKind;
    let mut out = Vec::new();
    let mut finish_composing = false;
    for event in events {
        match event {
            ImeEvent::Commit(text) => out.push(InputKind::CommitText { text }),
            ImeEvent::Preedit(text) => out.push(InputKind::PreeditText { text }),
            ImeEvent::FinishComposing => {
                out.push(InputKind::FinishComposing);
                finish_composing = true;
            }
            ImeEvent::Key { key, text } => {
                // Qt::Key codes arrive from a Qt-based panel; a different
                // backend maps its own keys onto the same codes before this.
                let clipboard = match key as u32 {
                    0x010000cf => Some(0), // Qt::Key_Copy
                    0x010000d0 => Some(1), // Qt::Key_Cut
                    0x010000e2 => Some(2), // Qt::Key_Paste
                    _ => None,
                };
                if let Some(action) = clipboard {
                    out.push(InputKind::ClipboardAction { action });
                    continue;
                }
                // Special keys take precedence even when Qt also supplies a
                // control character as text (e.g. "\b").
                let linux = match key as u32 {
                    0x01000000 => Some(1),               // Escape
                    0x01000001 => Some(15),              // Tab
                    0x01000003 => Some(14),              // Backspace
                    0x01000004 | 0x01000005 => Some(28), // Return/Enter
                    0x01000007 => Some(111),             // Delete
                    0x01000012 => Some(105),             // Left
                    0x01000013 => Some(103),             // Up
                    0x01000014 => Some(106),             // Right
                    0x01000015 => Some(108),             // Down
                    _ => None,
                };
                if let Some(keycode) = linux {
                    out.push(InputKind::Key { keycode, pressed: true });
                    out.push(InputKind::Key { keycode, pressed: false });
                } else if !text.is_empty() {
                    out.push(InputKind::CommitText { text });
                }
            }
        }
    }
    (out, finish_composing)
}

struct InputContext {
    hidden: Arc<AtomicBool>,
    events: std::sync::mpsc::Sender<ImeEvent>,
}

#[zbus::interface(name = "com.meego.inputmethod.inputcontext1")]
impl InputContext {
    #[zbus(name = "commitString")]
    fn commit_string(
        &self,
        string: String,
        replace_start: i32,
        replace_length: i32,
        cursor_pos: i32,
    ) {
        let _ = (replace_start, replace_length, cursor_pos);
        let _ = self.events.send(ImeEvent::Commit(string));
    }

    #[zbus(name = "updatePreedit")]
    fn update_preedit(
        &self,
        string: String,
        format_list: zbus::zvariant::OwnedValue,
        replace_start: i32,
        replace_length: i32,
        cursor_pos: i32,
    ) {
        let _ = (format_list, replace_start, replace_length, cursor_pos);
        let _ = self.events.send(ImeEvent::Preedit(string));
    }

    #[zbus(name = "keyEvent")]
    #[allow(clippy::too_many_arguments)]
    fn key_event(
        &self,
        event_type: i32,
        key: i32,
        modifiers: i32,
        text: String,
        auto_repeat: bool,
        count: i32,
        request_type: u8,
    ) {
        let _ = (modifiers, auto_repeat, count, request_type);
        if event_type == 6 {
            // QEvent::KeyPress; do not commit release twice.
            let _ = self.events.send(ImeEvent::Key { key, text });
        }
    }

    #[zbus(name = "imInitiatedHide")]
    fn im_initiated_hide(&self) {
        self.hidden.store(true, Ordering::Release);
        let _ = self.events.send(ImeEvent::FinishComposing);
    }

    #[zbus(name = "activationLostEvent")]
    fn activation_lost_event(&self) {
        self.hidden.store(true, Ordering::Release);
        let _ = self.events.send(ImeEvent::FinishComposing);
    }
}

pub struct Maliit {
    proxy: Proxy<'static>,
    visible: bool,
    hidden: Arc<AtomicBool>,
    events: std::sync::mpsc::Receiver<ImeEvent>,
}

impl ImeBackend for Maliit {
    fn set_visible(&mut self, visible: bool) -> Result<(), String> {
        Maliit::set_visible(self, visible)
    }

    fn is_visible(&self) -> bool {
        self.visible
    }

    fn take_events(&mut self) -> Vec<ImeEvent> {
        self.drain_events()
    }

    fn took_hide_initiative(&mut self) -> bool {
        self.hidden.swap(false, Ordering::AcqRel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengudroid_proto::InputKind;

    #[test]
    fn commit_and_preedit_pass_through() {
        let (out, finish) = translate(vec![
            ImeEvent::Commit("a".into()),
            ImeEvent::Preedit("b".into()),
        ]);
        assert!(!finish);
        assert_eq!(
            out,
            vec![
                InputKind::CommitText { text: "a".into() },
                InputKind::PreeditText { text: "b".into() }
            ]
        );
    }

    #[test]
    fn finish_composing_flags_deactivation() {
        let (out, finish) = translate(vec![ImeEvent::FinishComposing]);
        assert!(finish);
        assert_eq!(out, vec![InputKind::FinishComposing]);
    }

    #[test]
    fn special_keys_become_linux_key_pairs() {
        // Qt::Key_Backspace with the "\b" text Qt also sends.
        let (out, _) = translate(vec![ImeEvent::Key {
            key: 0x01000003,
            text: "\u{8}".into(),
        }]);
        assert_eq!(
            out,
            vec![
                InputKind::Key { keycode: 14, pressed: true },
                InputKind::Key { keycode: 14, pressed: false },
            ]
        );
    }

    #[test]
    fn plain_text_keys_commit_as_text() {
        let (out, _) = translate(vec![ImeEvent::Key {
            key: 0x41,
            text: "a".into(),
        }]);
        assert_eq!(out, vec![InputKind::CommitText { text: "a".into() }]);
    }

    #[test]
    fn clipboard_shortcuts_become_actions() {
        let (out, _) = translate(vec![ImeEvent::Key {
            key: 0x010000e2,
            text: String::new(),
        }]);
        assert_eq!(out, vec![InputKind::ClipboardAction { action: 2 }]);
    }
}

impl Maliit {
    pub fn connect() -> Result<Self, String> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is unset")?;
        let address = format!(
            "unix:path={}/maliit-server/dbus-socket",
            std::path::PathBuf::from(runtime).display(),
        );
        let hidden = Arc::new(AtomicBool::new(false));
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let connection = ConnectionBuilder::address(address.as_str())
            .map_err(|e| format!("invalid Maliit address: {e}"))?
            .p2p()
            .serve_at(
                CONTEXT_PATH,
                InputContext {
                    hidden: Arc::clone(&hidden),
                    events: event_tx,
                },
            )
            .map_err(|e| format!("cannot register Maliit input context: {e}"))?
            .build()
            .map_err(|e| format!("cannot connect to Maliit: {e}"))?;
        let proxy = Proxy::new(
            &connection,
            "org.maliit.server",
            SERVER_PATH,
            SERVER_INTERFACE,
        )
        .map_err(|e| format!("cannot create Maliit proxy: {e}"))?;
        Ok(Self {
            proxy,
            visible: false,
            hidden,
            events: event_rx,
        })
    }

    pub fn drain_events(&self) -> Vec<ImeEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            events.push(event);
        }
        events
    }

    /// Whether the panel hid itself since the last `set_visible(true)`.
    pub fn took_hide_initiative(&self) -> bool {
        self.hidden.load(Ordering::Acquire)
    }

    pub fn set_visible(&mut self, visible: bool) -> Result<(), String> {
        if visible == self.visible && !(visible && self.hidden.swap(false, Ordering::AcqRel)) {
            return Ok(());
        }
        if visible {
            let _: () = self
                .proxy
                .call("activateContext", &())
                .map_err(|e| format!("activateContext: {e}"))?;
            self.send_orientation(0)?;
            let mut state = HashMap::new();
            state.insert("focusState", Value::from(true));
            state.insert("contentType", Value::from(0i32));
            state.insert("predictionEnabled", Value::from(false));
            state.insert("correctionEnabled", Value::from(false));
            let _: () = self
                .proxy
                .call("updateWidgetInformation", &(state, true))
                .map_err(|e| format!("updateWidgetInformation: {e}"))?;
            let _: () = self
                .proxy
                .call("showInputMethod", &())
                .map_err(|e| format!("showInputMethod: {e}"))?;
            self.send_orientation(0)?;
        } else {
            let _: () = self
                .proxy
                .call("hideInputMethod", &())
                .map_err(|e| format!("hideInputMethod: {e}"))?;
        }
        self.visible = visible;
        self.hidden.store(false, Ordering::Release);
        Ok(())
    }

    fn send_orientation(&self, angle: i32) -> Result<(), String> {
        let _: () = self
            .proxy
            .call("appOrientationAboutToChange", &(angle,))
            .map_err(|e| format!("appOrientationAboutToChange: {e}"))?;
        let _: () = self
            .proxy
            .call("appOrientationChanged", &(angle,))
            .map_err(|e| format!("appOrientationChanged: {e}"))?;
        Ok(())
    }
}
