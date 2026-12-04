//! GPUI host adapter for the framework-free global-hotkey core.
//!
//! System-wide **global hotkeys**: shortcuts that fire even when the app is in
//! the background or has no focused window. OS key events are bridged back to
//! the GPUI main thread and dispatched either as a GPUI [`Action`](gpui::Action)
//! or through a plain callback.
//!
//! The architecture mirrors `tray-host-gpui`: the framework-free
//! [`global_hotkey_core`] crate owns the hotkey model and the OS-level
//! registration, and a `flume` channel carries events across the thread
//! boundary to a bridge task that runs on the GPUI main thread (`cx.spawn` +
//! `AsyncApp::update` + `App::dispatch_action`). The native platform threads
//! only ever `send` events; all GPUI state access happens on the main thread.
//!
//! ## Process-wide singleton
//!
//! The OS-level event handler in `global-hotkey`
//! (`GlobalHotKeyEvent::set_event_handler`) is a process-global `OnceCell`:
//! it can be installed exactly once per process, and a second installation is
//! silently ignored. To avoid the silent event loss that a naive per-instance
//! design would suffer, this crate backs *every* [`GlobalHotkey`] handle with
//! a single process-wide [`GlobalHotkeyService`] (created on the first `new`
//! call and shared by all handles). The service is accordingly resident for
//! the lifetime of the process. Dropping a handle never tears the service down;
//! dropping a registration handle unregisters that hotkey, synchronously on the
//! creating thread and via the bridge channel otherwise.
//!
//! A single channel carries OS events and control requests: event delivery,
//! off-thread unregistration, and availability rechecks. Availability is
//! reconciled lazily without a resident listener. Querying availability schedules
//! at most one recheck while unavailable, and registering probes once
//! synchronously before failing, so a session that gains a display after startup
//! re-grabs still-tracked hotkeys. Use either the core or a single host family
//! per process; the OS handler installs once, so a second stack would miss
//! events. Releasing before exit is optional: drop registrations or call clear
//! only when grabs must go away early.
//!
//! Keys the GPUI keystroke type cannot name, and Super-based grabs on platforms
//! without a dedicated Super modifier, are built with `HotKey::from_str`
//! directly instead of the keystroke helper. Validity against the OS grab table
//! is checked at registration time, so unsupported keys surface as a
//! registration error rather than a conversion failure.
//!
//! ## GPUI flavors
//!
//! Select exactly one flavor: `gpui-kit` (default, GPUI Kit's `gpui-pre`
//! types) or `gpui-fast` (GPUI Fast). Disable default features when selecting
//! an alternative. The selected flavor must match the GPUI the host
//! application builds against, because every operation takes that flavor's
//! `gpui::App`.

#[cfg(all(feature = "gpui-kit", feature = "gpui-fast"))]
compile_error!(
    "features `gpui-kit` and `gpui-fast` are mutually exclusive; use default-features = false and select exactly one backend"
);
#[cfg(not(any(feature = "gpui-kit", feature = "gpui-fast")))]
compile_error!("enable exactly one of the `gpui-kit` or `gpui-fast` features");

// Both flavors arrive under a renamed dependency, so the selected one is
// aliased to `gpui` here.
#[cfg(all(feature = "gpui-kit", not(feature = "gpui-fast")))]
extern crate gpui_kit_backend as gpui;
#[cfg(all(feature = "gpui-fast", not(feature = "gpui-kit")))]
extern crate gpui_fast_backend as gpui;

mod service;

pub use global_hotkey_core::{
    Code, GlobalHotkeyBackend, HotKey, HotKeyModifiers, HotkeyBackend, HotkeyEvent, HotkeyState,
    Modifiers, PlatformHotkeyBackend,
};
pub use global_hotkey_core::hotkey;
pub use service::{GlobalHotkey, HotkeyRegistration, hotkey_from_keystroke};
