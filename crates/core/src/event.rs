//! The [`HotkeyEvent`] delivered when the OS reports a grabbed hotkey.

/// The pressed / released state of a [`HotkeyEvent`](crate::HotkeyEvent).
///
/// Re-exported from the `global-hotkey` crate. On X11 both `Pressed` and
/// `Released` are delivered (the crate's x11 backend maps `KeyPress` and
/// `KeyRelease`), and this crate handles both.
pub use global_hotkey::HotKeyState as HotkeyState;

/// A global hotkey event, delivered after the OS reports the key combination.
/// Host adapters pump these on their UI thread.
///
/// `hotkey` is the [`HotKey`](crate::HotKey) that triggered (carried so callers
/// need not look it up), and `state` records whether it was pressed or released.
#[derive(Debug, Clone)]
pub struct HotkeyEvent {
    /// The hotkey that triggered this event.
    pub hotkey: crate::HotKey,
    /// Whether the hotkey was pressed or released.
    pub state: HotkeyState,
}

/// Whether an OS event on a tracked hotkey should reach application code.
///
/// The OS can repeat `Pressed` while a key is held and can deliver a `Released`
/// without a matching `Pressed` when tracking started mid-press. Hosts keep one
/// flag per registration and consult this rule before dispatching, so a hold
/// triggers once and a stray release stays silent.
pub fn should_dispatch(was_pressed: bool, state: HotkeyState) -> bool {
    match state {
        HotkeyState::Pressed => !was_pressed,
        HotkeyState::Released => was_pressed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn press_edge_dispatches_once() {
        assert!(should_dispatch(false, HotkeyState::Pressed));
        assert!(!should_dispatch(true, HotkeyState::Pressed));
    }

    #[test]
    fn release_only_after_press() {
        assert!(should_dispatch(true, HotkeyState::Released));
        assert!(!should_dispatch(false, HotkeyState::Released));
    }
}
