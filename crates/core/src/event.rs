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
