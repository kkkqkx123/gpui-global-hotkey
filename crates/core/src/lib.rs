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

mod backend;
mod event;
mod hotkey;
mod platform;

pub use backend::HotkeyBackend;
pub use event::{HotkeyEvent, HotkeyState};
pub use global_hotkey::hotkey::{Code, Modifiers};
pub use hotkey::{HotKey, HotKeyModifiers};
pub use platform::{GlobalHotkeyBackend, PlatformHotkeyBackend};
