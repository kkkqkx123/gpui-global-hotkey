use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, ThreadId};

use anyhow::Result;
use cpui::{Action, Key, KeyCode, Shortcut, Ui, Waker};
use flume::{Receiver, Sender};
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use global_hotkey_core::{GlobalHotkeyBackend, HotKey, HotkeyBackend, HotkeyEvent};
use parking_lot::Mutex;

/// A boxed CPUI action trigger, run inside [`GlobalHotkey::pump`].
pub type ActionTrigger = Box<dyn for<'a> Fn(&mut Ui<'a>) + Send + Sync + 'static>;

/// A boxed hotkey callback, run inside [`GlobalHotkey::pump`].
pub type HotkeyCallback = Box<dyn for<'a> FnMut(&mut Ui<'a>, HotkeyEvent) + Send + 'static>;

/// Build a core [`HotKey`] from a CPUI [`Shortcut`].
///
/// Modifier mapping is `ctrl` to control, `alt` to alt, `shift` to shift, and
/// `cmd` to platform (Command on macOS, Super elsewhere). CPUI shortcuts have
/// no Super representation off Apple platforms — [`Shortcut::available`]
/// reports a `cmd` binding there as unavailable for in-app use — so a
/// Super-based system grab is built with [`HotKey::from_str`] (for example
/// `"super+g"`) directly instead of this helper. The same escape hatch covers
/// keys CPUI cannot name: validity against the OS grab table is checked later
/// at registration time, so unsupported keys surface as a registration error
/// rather than a conversion failure.
pub fn hotkey_from_cpui(shortcut: Shortcut) -> HotKey {
    let mut modifiers = global_hotkey_core::HotKeyModifiers::new();
    modifiers.control(shortcut.mods.ctrl);
    modifiers.alt(shortcut.mods.alt);
    modifiers.shift(shortcut.mods.shift);
    modifiers.platform(shortcut.mods.cmd);
    HotKey::from_parts(modifiers, cpui_key_name(shortcut.key))
}

/// The key name a [`Shortcut`] contributes to a system grab. The fallback name
/// never matches a grabbable key, so future keys still reach the registration
/// error path instead of grabbing an unintended key.
fn cpui_key_name(key: KeyCode) -> String {
    match key {
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Named(Key::Backspace) => "backspace".to_owned(),
        KeyCode::Named(Key::Delete) => "delete".to_owned(),
        KeyCode::Named(Key::Left | Key::WordLeft) => "left".to_owned(),
        KeyCode::Named(Key::Right | Key::WordRight) => "right".to_owned(),
        KeyCode::Named(Key::Up) => "up".to_owned(),
        KeyCode::Named(Key::Down) => "down".to_owned(),
        KeyCode::Named(Key::Home) => "home".to_owned(),
        KeyCode::Named(Key::End) => "end".to_owned(),
        KeyCode::Named(Key::Enter) => "enter".to_owned(),
        KeyCode::Named(Key::Tab) => "tab".to_owned(),
        KeyCode::Named(Key::Space) => "space".to_owned(),
        KeyCode::Named(Key::Escape) => "escape".to_owned(),
        KeyCode::Named(Key::PageUp) => "pageup".to_owned(),
        KeyCode::Named(Key::PageDown) => "pagedown".to_owned(),
        KeyCode::Named(Key::SelectAll) => "a".to_owned(),
        KeyCode::Named(Key::Copy) => "c".to_owned(),
        KeyCode::Named(Key::Cut) => "x".to_owned(),
        KeyCode::Named(Key::F1) => "f1".to_owned(),
        KeyCode::Named(Key::F2) => "f2".to_owned(),
        KeyCode::Named(Key::F3) => "f3".to_owned(),
        KeyCode::Named(Key::F4) => "f4".to_owned(),
        KeyCode::Named(Key::F5) => "f5".to_owned(),
        KeyCode::Named(Key::F6) => "f6".to_owned(),
        KeyCode::Named(Key::F7) => "f7".to_owned(),
        KeyCode::Named(Key::F8) => "f8".to_owned(),
        KeyCode::Named(Key::F9) => "f9".to_owned(),
        KeyCode::Named(Key::F10) => "f10".to_owned(),
        KeyCode::Named(Key::F11) => "f11".to_owned(),
        KeyCode::Named(Key::F12) => "f12".to_owned(),
        // `cpui::Key` is `#[non_exhaustive]`: future keys surface as a
        // registration error instead of a compile break here.
        KeyCode::Named(_) => "unknown".to_owned(),
    }
}

/// A per-registration entry kept in the main-thread registry.
struct Registration {
    /// The `global-hotkey` representation, used for id and unregistration.
    ghk: global_hotkey::hotkey::HotKey,
    /// The framework-free hotkey, surfaced on the event.
    public: HotKey,
    /// An action triggered on `Pressed` (reaches `Ui::action` in the same frame).
    action: Option<ActionTrigger>,
    /// A callback invoked on `Pressed` (and `Released` when present).
    handler: Option<HotkeyCallback>,
    /// Whether the OS currently reports this hotkey as held.
    pressed: bool,
}

/// Messages delivered to the main thread through [`GlobalHotkey::pump`].
///
/// A single channel carries OS events and control requests: event delivery,
/// off-thread unregistration, and availability rechecks.
enum BridgeMsg {
    /// An OS hotkey event to dispatch.
    Event(GlobalHotKeyEvent),
    /// Unregister the hotkey with this id (the OS call runs on the main thread).
    Unregister(u32),
    /// Re-probe backend availability; on a flip to available, re-grab every
    /// still-tracked hotkey.
    Recheck,
}

/// The process-wide service backing every [`GlobalHotkey`] handle.
///
/// Because `global-hotkey`'s OS event handler is a process-global `OnceCell`,
/// this service is created at most once per process via
/// [`GlobalHotkeyService::get_or_init`]. All handles share its backend,
/// registry, and bridge channel. The service is intentionally resident for the
/// process lifetime: the upstream handler cannot be reset, so a torn-down
/// service cannot be re-created within the same process.
struct GlobalHotkeyService {
    /// The OS backend; `is_available()` reflects whether registration will work.
    backend: GlobalHotkeyBackend,
    /// Shared registry of all currently-registered hotkeys (across every
    /// [`GlobalHotkey`] handle in the process).
    registry: Arc<Mutex<HashMap<u32, Registration>>>,
    /// Receives bridge messages; drained by [`GlobalHotkey::pump`] on the main thread.
    bridge_rx: Receiver<BridgeMsg>,
    /// The sender side of the bridge channel; used when a registration is
    /// dropped off the creating thread.
    bridge_tx: Sender<BridgeMsg>,
    /// Throttles lazy availability reconciliation: one outstanding
    /// [`BridgeMsg::Recheck`] at a time.
    recheck_pending: Arc<AtomicBool>,
    /// Wakes the CPUI event loop when an OS event arrives between frames.
    waker: Arc<Mutex<Option<Waker>>>,
    /// Thread that created the backend; every OS call must run here.
    owner: ThreadId,
}

impl GlobalHotkeyService {
    /// Return the process-wide service, creating it on first call.
    fn get_or_init() -> Arc<Self> {
        static SERVICE: OnceLock<Arc<GlobalHotkeyService>> = OnceLock::new();
        SERVICE
            .get_or_init(|| Arc::new(GlobalHotkeyService::new()))
            .clone()
    }

    fn new() -> Self {
        let backend = GlobalHotkeyBackend::new();
        let available = backend.is_available();

        let (bridge_tx, bridge_rx) = flume::unbounded::<BridgeMsg>();
        let registry = Arc::new(Mutex::new(HashMap::new()));
        let waker: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));

        let event_tx = bridge_tx.clone();
        let wake_for_handler = Arc::clone(&waker);
        let forward: Arc<dyn Fn(u32, HotKeyState) + Send + Sync> =
            Arc::new(move |id, state: HotKeyState| {
                let _ = event_tx.send(BridgeMsg::Event(GlobalHotKeyEvent { id, state }));
                if let Some(waker) = wake_for_handler.lock().clone() {
                    waker.wake();
                }
            });
        if available {
            let handler = Arc::clone(&forward);
            GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
                handler(e.id, e.state);
            }));
        }
        backend.set_event_handler(forward);

        Self {
            backend,
            registry,
            bridge_rx,
            bridge_tx,
            recheck_pending: Arc::new(AtomicBool::new(false)),
            waker,
            owner: thread::current().id(),
        }
    }

    fn set_waker(&self, waker: Waker) {
        *self.waker.lock() = Some(waker);
    }

    fn unregister_now(&self, id: u32, ghk: global_hotkey::hotkey::HotKey) {
        self.registry.lock().remove(&id);
        let _ = self.backend.unregister_global(ghk);
    }
}

/// A handle to the system global-hotkey service.
///
/// Cheaply cloneable (`Arc`): every handle in the process shares the same
/// underlying service (one backend, one registry, one bridge channel). Create
/// it on the CPUI main thread and call [`GlobalHotkey::pump`] once per frame
/// at the top of `App::ui`. Registering a shortcut returns a
/// [`HotkeyRegistration`] whose lifetime is the registration — drop it to
/// unregister.
#[derive(Clone)]
pub struct GlobalHotkey {
    service: Arc<GlobalHotkeyService>,
}

impl GlobalHotkey {
    /// Obtain a handle to the process-wide global-hotkey service.
    ///
    /// The first call in the process creates the service and installs the OS
    /// event handler; later calls return a shared handle. Never blocks
    /// startup: if the OS cannot provide global hotkeys, the handle is still
    /// returned with [`GlobalHotkey::is_available`] reporting `false`, and
    /// every registration call returns an error instead of hanging. The
    /// supplied waker (usually `ui.waker()`) wakes the event loop when OS
    /// events arrive between frames; [`GlobalHotkey::pump`] refreshes it every
    /// frame.
    pub fn new(waker: Waker) -> Result<Self> {
        let service = GlobalHotkeyService::get_or_init();
        service.set_waker(waker);
        Ok(Self { service })
    }

    /// Refresh the stored event-loop waker, usually with `ui.waker()`.
    /// [`GlobalHotkey::pump`] already does this on every call, so most
    /// applications never call this directly.
    pub fn set_waker(&self, waker: Waker) {
        self.service.set_waker(waker);
    }

    /// Drain pending OS events and control requests on the calling thread and
    /// run their actions and callbacks with `ui`. Call once per CPUI frame at
    /// the top of `App::ui`; returns the number of hotkey events dispatched.
    /// The stored waker is refreshed from `ui` on every call.
    pub fn pump(&self, ui: &mut Ui) -> usize {
        self.service.set_waker(ui.waker());
        let mut dispatched = 0;
        loop {
            match self.service.bridge_rx.try_recv() {
                Ok(BridgeMsg::Event(e)) => {
                    if dispatch_event(&self.service.registry, ui, e) {
                        dispatched += 1;
                    }
                }
                Ok(BridgeMsg::Unregister(id)) => {
                    if let Some(entry) = self.service.registry.lock().remove(&id) {
                        let _ = self.service.backend.unregister_global(entry.ghk);
                    }
                }
                Ok(BridgeMsg::Recheck) => {
                    self.service.recheck_pending.store(false, Ordering::SeqCst);
                    if self.service.backend.recheck() {
                        let grabs: Vec<global_hotkey::hotkey::HotKey> = {
                            let registry = self.service.registry.lock();
                            registry.values().map(|r| r.ghk).collect()
                        };
                        for ghk in grabs {
                            let _ = self.service.backend.register_global(ghk);
                        }
                    }
                }
                Err(flume::TryRecvError::Empty) => break,
                Err(flume::TryRecvError::Disconnected) => break,
            }
        }
        dispatched
    }

    /// Whether a working global-hotkey backend exists on this platform / session.
    ///
    /// On Linux this reflects X11 connectivity; on Windows/macOS it reflects
    /// whether the manager could be created. When `false`, registration
    /// returns an error. A `false` here may be stale: the session can gain a
    /// display after startup. Querying schedules at most one pending recheck
    /// while unavailable (no resident listener thread), so later queries observe
    /// the flip and surviving hotkeys get re-grabbed on the next
    /// [`GlobalHotkey::pump`].
    pub fn is_available(&self) -> bool {
        let available = self.service.backend.is_available();
        if !available && !self.service.recheck_pending.swap(true, Ordering::SeqCst) {
            let _ = self.service.bridge_tx.send(BridgeMsg::Recheck);
        }
        available
    }

    /// Whether the given hotkey is already registered in this process.
    pub fn is_registered(&self, hotkey: &HotKey) -> bool {
        self.service
            .registry
            .lock()
            .values()
            .any(|r| &r.public == hotkey)
    }

    /// The number of currently registered hotkeys.
    pub fn len(&self) -> usize {
        self.service.registry.lock().len()
    }

    /// Whether no hotkey is currently registered.
    pub fn is_empty(&self) -> bool {
        self.service.registry.lock().is_empty()
    }

    /// Register a global hotkey that triggers a CPUI [`Action`](cpui::Action).
    ///
    /// When the OS reports `Pressed`, the action is triggered on the `Ui`
    /// passed to [`GlobalHotkey::pump`], so `ui.action(action)` reports it
    /// later in the same frame. Returns a [`HotkeyRegistration`] whose
    /// lifetime is the registration; drop it to unregister.
    pub fn on_hotkey<A>(&self, hotkey: HotKey, action: A) -> Result<HotkeyRegistration>
    where
        A: Action + Send + Sync + 'static,
    {
        let trigger: ActionTrigger = Box::new(move |ui: &mut Ui| {
            ui.trigger(action);
        });
        self.register_internal(hotkey, Some(trigger), None)
    }

    /// Register a global hotkey that invokes `f` on the CPUI main thread
    /// inside [`GlobalHotkey::pump`].
    ///
    /// `f` receives the `Ui` of the pumping frame and the [`HotkeyEvent`]; use
    /// `ev.state` to react to `Pressed` and/or `Released`. Returns a
    /// [`HotkeyRegistration`]; drop it to unregister.
    pub fn on_hotkey_with<F>(&self, hotkey: HotKey, f: F) -> Result<HotkeyRegistration>
    where
        F: for<'a> FnMut(&mut Ui<'a>, HotkeyEvent) + Send + 'static,
    {
        self.register_internal(hotkey, None, Some(Box::new(f)))
    }

    /// Register a global hotkey with no action or callback (id reserved).
    pub fn register(&self, hotkey: HotKey) -> Result<HotkeyRegistration> {
        self.register_internal(hotkey, None, None)
    }

    fn register_internal(
        &self,
        public: HotKey,
        action: Option<ActionTrigger>,
        handler: Option<HotkeyCallback>,
    ) -> Result<HotkeyRegistration> {
        // The session may have gained a display since the service was created,
        // so probe once synchronously before failing.
        if !self.service.backend.is_available() {
            self.service.backend.recheck();
        }
        // Report an unavailable backend as an error rather than letting the
        // underlying registration block on a dead thread.
        if !self.service.backend.is_available() {
            anyhow::bail!(
                "global-hotkey backend unavailable on this platform/session \
                 (no X11/Wayland backend, or the OS rejected the manager)"
            );
        }

        if self
            .service
            .registry
            .lock()
            .values()
            .any(|r| r.public == public)
        {
            anyhow::bail!("hotkey already registered: {public}");
        }
        let ghk = public.to_global_hotkey()?;
        self.service.backend.register_global(ghk)?;
        let id = ghk.id();
        self.service.registry.lock().insert(
            id,
            Registration {
                ghk,
                public,
                action,
                handler,
                pressed: false,
            },
        );
        Ok(HotkeyRegistration {
            id,
            ghk,
            service: self.service.clone(),
        })
    }

    /// Unregister every hotkey registered through this handle.
    pub fn clear(&self) {
        let _ = self.service.backend.clear();
        self.service.registry.lock().clear();
    }
}

/// A handle to one registered hotkey. Drop it to unregister. On the creating
/// thread the OS grab is released synchronously, so an immediate re-register
/// observes the release; off-thread drops forward to the next
/// [`GlobalHotkey::pump`].
pub struct HotkeyRegistration {
    id: u32,
    ghk: global_hotkey::hotkey::HotKey,
    service: Arc<GlobalHotkeyService>,
}

impl HotkeyRegistration {
    /// Explicitly unregister this hotkey. Equivalent to dropping the handle.
    pub fn unregister(self) {
        // `self` is moved in and dropped here; `Drop` releases the grab.
    }
}

impl Drop for HotkeyRegistration {
    fn drop(&mut self) {
        if thread::current().id() == self.service.owner {
            self.service.unregister_now(self.id, self.ghk);
        } else {
            let _ = self.service.bridge_tx.send(BridgeMsg::Unregister(self.id));
        }
    }
}

/// Deliver an OS hotkey event on the calling thread.
///
/// The registry lock is held only to copy the entry's action / handler out;
/// user code (action triggers and callbacks) runs outside the lock, so a
/// callback that re-enters the registry cannot deadlock. Callbacks are swapped
/// back into the registry afterwards so they persist across multiple presses.
/// Returns whether the event reached application code.
fn dispatch_event(
    registry: &Arc<Mutex<HashMap<u32, Registration>>>,
    ui: &mut Ui,
    e: GlobalHotKeyEvent,
) -> bool {
    let (public, action, handler) = {
        let mut registry = registry.lock();
        match registry.get_mut(&e.id) {
            Some(registration) => {
                if !global_hotkey_core::should_dispatch(registration.pressed, e.state) {
                    return false;
                }
                registration.pressed = matches!(e.state, HotKeyState::Pressed);
                (
                    registration.public.clone(),
                    registration.action.take(),
                    registration.handler.take(),
                )
            }
            None => return false,
        }
    };

    let event = HotkeyEvent {
        hotkey: public,
        state: e.state,
    };

    let mut reached = false;
    match e.state {
        HotKeyState::Pressed => {
            if let Some(action) = &action {
                action(&mut *ui);
                reached = true;
            }
            if let Some(mut handler) = handler {
                handler(&mut *ui, event);
                reached = true;
                if let Some(registration) = registry.lock().get_mut(&e.id) {
                    registration.action = action;
                    registration.handler = Some(handler);
                }
                return reached;
            }
            if let Some(registration) = registry.lock().get_mut(&e.id) {
                registration.action = action;
            }
        }
        HotKeyState::Released => {
            if let Some(mut handler) = handler {
                handler(&mut *ui, event);
                reached = true;
                if let Some(registration) = registry.lock().get_mut(&e.id) {
                    registration.action = action;
                    registration.handler = Some(handler);
                }
                return reached;
            }
            if let Some(registration) = registry.lock().get_mut(&e.id) {
                registration.action = action;
                registration.handler = handler;
            }
        }
    }
    reached
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_from_cpui_maps_modifiers_and_key() {
        let shortcut = Shortcut::parse("ctrl-shift-t").unwrap();
        let hotkey = hotkey_from_cpui(shortcut);
        assert!(hotkey.modifiers().has_control());
        assert!(hotkey.modifiers().has_shift());
        assert!(!hotkey.modifiers().has_alt());
        assert!(!hotkey.modifiers().has_platform());
        assert_eq!(hotkey.key(), "t");
    }

    #[test]
    fn hotkey_from_cpui_maps_command_to_platform() {
        let shortcut = Shortcut::parse("mod-g").unwrap();
        let hotkey = hotkey_from_cpui(shortcut);
        if cfg!(target_os = "macos") {
            assert!(hotkey.modifiers().has_platform());
        } else {
            // `mod` is control off Apple platforms, so no platform flag here;
            // an explicit `cmd` binding still maps to the Super grab.
            assert!(!hotkey.modifiers().has_platform());
        }

        let mut mods = cpui::Mods::default();
        mods.cmd = true;
        let hotkey = hotkey_from_cpui(Shortcut {
            mods,
            key: KeyCode::Char('g'),
        });
        assert!(hotkey.modifiers().has_platform());
    }

    #[test]
    fn hotkey_from_cpui_maps_function_keys() {
        let shortcut = Shortcut::parse("f1").unwrap();
        let hotkey = hotkey_from_cpui(shortcut);
        assert_eq!(hotkey.key(), "f1");
    }

    #[test]
    fn hotkey_from_cpui_maps_named_keys() {
        let shortcut = Shortcut::parse("ctrl-space").unwrap();
        assert_eq!(hotkey_from_cpui(shortcut).key(), "space");
        let shortcut = Shortcut::parse("alt-left").unwrap();
        assert_eq!(hotkey_from_cpui(shortcut).key(), "left");
    }

    #[test]
    fn should_dispatch_edges_still_hold() {
        use global_hotkey_core::HotkeyState;
        assert!(global_hotkey_core::should_dispatch(
            false,
            HotkeyState::Pressed
        ));
        assert!(!global_hotkey_core::should_dispatch(
            true,
            HotkeyState::Pressed
        ));
    }
}
