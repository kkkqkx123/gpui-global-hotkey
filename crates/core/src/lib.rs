//! Framework-free system-wide global hotkeys.
//!
//! [`HotKey`] describes a system shortcut grabbed by the OS before any window
//! ever sees it. [`HotkeyBackend`] wraps the cross-platform `global-hotkey`
//! crate, which ships Windows / macOS / Linux (X11) support plus a no-op
//! fallback, so this crate builds and runs on every target.
//!
//! This crate depends on no UI framework: any Rust program registers grabs
//! through [`HotkeyBackend`] and reads OS events out of the registry it owns.
//! Framework adapters live in sibling crates (for example
//! `global-hotkey-host-gpui`, which bridges OS events back to the GPUI main
//! thread and dispatches them as GPUI actions or callbacks).
//!
//! Availability is reconciled without resident listeners: a session that
//! cannot provide hotkeys at startup (a pure-Wayland one, say) may gain a
//! display later, so the backend re-probes lazily on availability queries and
//! registration attempts and rebuilds its manager when the display service
//! came back. Registration failures carry conflict attribution — the
//! system-reported details plus an occupancy hint — so a settings page can
//! attribute them using its existing registration queries instead of a new
//! error type. On Linux a pure-Wayland session (no XWayland) falls back to
//! the native Wayland path — the XDG desktop portal GlobalShortcuts
//! interface, whose dialogs and limits are described in
//! `docs/plan/global-hotkey-wayland-native-shortcuts.md`; the KDE private
//! global-accel bus and per-compositor extensions remain future work.

mod backend;
mod event;
mod hotkey;
#[cfg(target_os = "linux")]
mod wayland;
mod wayland_trigger;

pub use backend::{GlobalHotkeyBackend, HotkeyBackend, PlatformHotkeyBackend};
pub use event::{HotkeyEvent, HotkeyState, should_dispatch};
pub use global_hotkey::hotkey::{Code, Modifiers};
pub use hotkey::{HotKey, HotKeyModifiers};
