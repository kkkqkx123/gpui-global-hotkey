//! CPUI host adapter for the framework-free global-hotkey core.
//!
//! System-wide **global hotkeys**: shortcuts that fire even when the app is in
//! the background or has no focused window. OS key events are bridged back to
//! the CPUI main thread and delivered through plain callbacks or as CPUI
//! [`Action`](cpui::Action) triggers.
//!
//! The architecture mirrors `global-hotkey-host-egui`: the framework-free
//! [`global_hotkey_core`] crate owns the hotkey model and the OS-level
//! registration, and a `flume` channel carries events across the thread
//! boundary to [`GlobalHotkey::pump`], which the application calls once per
//! CPUI frame (at the top of `App::ui`). The native platform threads only
//! ever `send` events; all application callbacks run on the main thread inside
//! `pump`. A stored [`Waker`](cpui::Waker) wakes the event loop between
//! frames, so a hotkey pressed while idle still prompts a redraw.
//!
//! ## Process-wide singleton
//!
//! The OS-level event handler in `global-hotkey`
//! (`GlobalHotKeyEvent::set_event_handler`) is a process-global `OnceCell`:
//! it can be installed exactly once per process, and a second installation is
//! silently ignored. This crate backs every [`GlobalHotkey`] handle with a
//! single process-wide service (created on the first `new` call and shared by
//! all handles). The service is accordingly resident for the lifetime of the
//! process.

mod service;

pub use global_hotkey_core::{
    Code, GlobalHotkeyBackend, HotKey, HotKeyModifiers, HotkeyBackend, HotkeyEvent, HotkeyState,
    Modifiers, PlatformHotkeyBackend,
};
pub use service::{GlobalHotkey, HotkeyRegistration, hotkey_from_cpui};
