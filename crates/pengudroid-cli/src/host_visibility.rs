//! Qt sends foreground eligibility independently of actual window exposure.
//! Only the Android main Looper may drive ActivityThread lifecycle callbacks.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

const HIDDEN: u8 = 0;
const EXPOSED: u8 = 1;
const ACTIVE: u8 = 2;

// Coalesce repeated exposure notifications, including STATUS + first frame.
// A legacy input shim supplies only `active`; active always implies visible.
static REQUESTED: AtomicU8 = AtomicU8::new(ACTIVE);
static APPLIED: AtomicU8 = AtomicU8::new(ACTIVE);

pub(super) fn request(active: bool, visible: bool) {
    let state = if active {
        ACTIVE
    } else if visible {
        EXPOSED
    } else {
        HIDDEN
    };
    REQUESTED.store(state, Ordering::Release);
}

pub(super) fn pending() -> bool {
    REQUESTED.load(Ordering::Acquire) != APPLIED.load(Ordering::Acquire)
}

pub(super) fn focused() -> bool {
    REQUESTED.load(Ordering::Acquire) == ACTIVE && APPLIED.load(Ordering::Acquire) == ACTIVE
}

pub(super) fn hidden() -> bool {
    APPLIED.load(Ordering::Acquire) == HIDDEN
}

pub(super) fn root_updates_ready(focused: bool, flags: &[&AtomicBool]) -> bool {
    focused && flags.iter().any(|flag| flag.load(Ordering::Acquire))
}

/// Upper bound, not a sleep: the queue notifies on arrival, including Show.
/// Keep a periodic check for battery updates even with no incoming events.
pub(super) fn input_wait_ms(hidden: bool, polling: bool) -> u32 {
    if hidden && !polling {
        500
    } else {
        2
    }
}

#[derive(Debug, PartialEq)]
enum Transition {
    FocusOnly,
    Stop,
    Restart,
}

fn transition(from: u8, to: u8) -> Transition {
    match (from == HIDDEN, to == HIDDEN) {
        (false, true) => Transition::Stop,
        (true, false) => Transition::Restart,
        _ => Transition::FocusOnly,
    }
}

pub(super) fn stop(env: &JniEnv, thread: JObject, class: JClass, record: JObject) -> bool {
    pause_activity(env, thread, class, record, false) && stop_activity(env, thread, class, record)
}

pub(super) fn sync(env: &JniEnv) {
    let to = REQUESTED.load(Ordering::Acquire);
    let from = APPLIED.load(Ordering::Acquire);
    if from == to {
        return;
    }
    let Some(_frame) = env.local_frame(128) else {
        return;
    };
    let action = transition(from, to);
    // Do not hold the stack mutex across Java callbacks. Binding a new task
    // and draining finish transactions also happen exclusively on this thread.
    let top = {
        let host = HOSTED_ACTIVITY.lock().unwrap_or_else(|e| e.into_inner());
        host.as_ref().and_then(|state| {
            let record = state.stack.last().filter(|r| !r.finished_in_create)?;
            Some((
                state.thread as JObject,
                state.thread_class as JClass,
                record.record as JObject,
            ))
        })
    };
    if to != ACTIVE {
        let _ = current_keyboard_root(env); // dispatch focus loss before stopping
    }
    let ok = match (top, &action) {
        (Some((thread, class, record)), Transition::Stop) => stop(env, thread, class, record),
        (Some((thread, class, record)), Transition::Restart) => {
            resume_existing_activity(env, thread, class, record)
        }
        _ => true,
    };
    APPLIED.store(to, Ordering::Release);
    if focused() {
        let _ = current_keyboard_root(env);
    }
    println!(
        "apphost: window lifecycle {action:?} visible={} active={} ok={ok}",
        to != HIDDEN,
        to == ACTIVE
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use Transition::*;

    #[test]
    fn unfocused_insets_do_not_wake_the_looper_or_get_lost() {
        let ime = AtomicBool::new(true);
        let layout = AtomicBool::new(false);
        let flags = [&layout, &ime];
        for _ in 0..50 {
            assert!(!root_updates_ready(false, &flags));
        }
        assert!(root_updates_ready(true, &flags));
        assert!(ime.swap(false, Ordering::AcqRel));
        assert!(!root_updates_ready(true, &flags));
        layout.store(true, Ordering::Release);
        assert!(!root_updates_ready(false, &flags));
        assert!(root_updates_ready(true, &flags));
    }

    #[test]
    fn only_a_hidden_event_driven_input_pump_can_park() {
        assert_eq!(input_wait_ms(false, false), 2);
        assert_eq!(input_wait_ms(false, true), 2);
        assert_eq!(input_wait_ms(true, true), 2);
        assert_eq!(input_wait_ms(true, false), 500);
    }

    #[test]
    fn lost_focus_is_not_a_hidden_window() {
        assert_eq!(transition(ACTIVE, EXPOSED), FocusOnly);
        assert_eq!(transition(EXPOSED, ACTIVE), FocusOnly);
    }

    #[test]
    fn stop_and_restart_only_cross_the_hidden_boundary() {
        for shown in [ACTIVE, EXPOSED] {
            assert_eq!(transition(shown, HIDDEN), Stop);
            assert_eq!(transition(HIDDEN, shown), Restart);
        }
        for state in [ACTIVE, EXPOSED, HIDDEN] {
            assert_eq!(transition(state, state), FocusOnly);
        }
    }
}
