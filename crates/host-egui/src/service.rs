use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, ThreadId};

use anyhow::Result;
use flume::{Receiver, Sender};
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use global_hotkey_core::{GlobalHotkeyBackend, HotKey, HotkeyBackend, HotkeyEvent};
use parking_lot::Mutex;

/// Build a core [`HotKey`] from an egui key plus its modifiers.
///
/// The key name comes from [`egui::Key::name`]; keys egui cannot name, and
/// Super-based grabs without a dedicated Super modifier, are built with
/// [`HotKey::from_str`] directly instead of this helper. Validity against the OS
/// grab table is checked at registration time, so unsupported keys surface
/// as a registration error rather than a conversion failure.
pub fn hotkey_from_egui(modifiers: egui::Modifiers, key: egui::Key) -> HotKey {
    let mut core_modifiers = global_hotkey_core::HotKeyModifiers::new();
    core_modifiers.control(modifiers.ctrl);
    core_modifiers.alt(modifiers.alt);
    core_modifiers.shift(modifiers.shift);
    core_modifiers.platform(modifiers.mac_cmd || (cfg!(target_os = "macos") && modifiers.command));
    HotKey::from_parts(core_modifiers, key.name().to_lowercase())
}

/// A per-registration entry kept in the UI-thread registry.
struct Registration {
    /// The `global-hotkey` representation, used for id and unregistration.
    ghk: global_hotkey::hotkey::HotKey,
    /// The framework-free hotkey, surfaced on the event.
    public: HotKey,
    /// A callback invoked on `Pressed` (and `Released` when present).
    handler: Option<Box<dyn FnMut(HotkeyEvent) + Send + 'static>>,
    /// Whether the OS currently reports this hotkey as held.
    pressed: bool,
}

/// Messages delivered to the UI thread through [`GlobalHotkey::pump`].
///
/// A single channel carries OS events and control requests: event delivery,
/// off-thread unregistration, and availability rechecks.
enum BridgeMsg {
    /// An OS hotkey event to dispatch.
    Event(GlobalHotKeyEvent),
    /// Unregister the hotkey with this id (the OS call runs on the UI thread).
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
    /// Receives bridge messages; drained by [`GlobalHotkey::pump`] on the UI thread.
    bridge_rx: Receiver<BridgeMsg>,
    /// The sender side of the bridge channel; used when a registration is
    /// dropped off the creating thread.
    bridge_tx: Sender<BridgeMsg>,
    /// Throttles lazy availability reconciliation: one outstanding
    /// [`BridgeMsg::Recheck`] at a time.
    recheck_pending: Arc<AtomicBool>,
    /// Wakes the egui UI when an OS event arrives between frames.
    repaint: Arc<Mutex<Option<egui::Context>>>,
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
        let repaint: Arc<Mutex<Option<egui::Context>>> =
            Arc::new(Mutex::new(None));

        let event_tx = bridge_tx.clone();
        let wake_for_handler = Arc::clone(&repaint);
        let forward: Arc<dyn Fn(u32, HotKeyState) + Send + Sync> =
            Arc::new(move |id, state: HotKeyState| {
                let _ = event_tx.send(BridgeMsg::Event(GlobalHotKeyEvent { id, state }));
                if let Some(ctx) = wake_for_handler.lock().as_ref() {
                    ctx.request_repaint();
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
            repaint,
            owner: thread::current().id(),
        }
    }

    fn set_repaint(&self, ctx: &egui::Context) {
        *self.repaint.lock() = Some(ctx.clone());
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
/// it on the egui UI thread and call [`GlobalHotkey::pump`] once per update.
/// Registering a shortcut returns a [`HotkeyRegistration`] whose lifetime is
/// the registration — drop it to unregister.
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
    /// supplied context wakes the UI when OS events arrive between frames; with
    /// several windows the most recently created handle wins.
    pub fn new(ctx: &egui::Context) -> Result<Self> {
        let service = GlobalHotkeyService::get_or_init();
        service.set_repaint(ctx);
        Ok(Self { service })
    }

    /// Drain pending OS events and control requests on the calling thread and
    /// run their callbacks. Call once per egui update; returns the number of
    /// hotkey events dispatched.
    pub fn pump(&self) -> usize {
        let mut dispatched = 0;
        loop {
            match self.service.bridge_rx.try_recv() {
                Ok(BridgeMsg::Event(e)) => {
                    if dispatch_event(&self.service.registry, e) {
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

    /// Whether a working global-hotkey backend exists on this platform/session.
    ///
    /// On Linux this reflects X11 connectivity; on Windows/macOS it reflects
    /// whether the manager could be created. When `false`, registration
    /// returns an error. A `false` here may be stale: the session can gain a
    /// display after startup. Querying schedules at most one pending recheck
    /// while unavailable (no resident listener thread), so later queries observe
    /// the flip and surviving hotkeys get re-grabbed on the next
    /// [`GlobalHotkey::pump`]..
    pub fn is_available(&self) -> bool {
        let available = self.service.backend.is_available();
        if !available && !self.service.recheck_pending.swap(true, Ordering::SeqCst) {
            let _ = self.service.bridge_tx.send(BridgeMsg::Recheck);
        }
        available
    }

    /// Whether the given hotkey is already registered in this process.
    pub fn is_registered(&self, hotkey: &HotKey) -> bool {
        self.service.registry.lock().values().any(|r| &r.public == hotkey)
    }

    /// The number of currently registered hotkeys.
    pub fn len(&self) -> usize {
        self.service.registry.lock().len()
    }

    /// Whether no hotkey is currently registered.
    pub fn is_empty(&self) -> bool {
        self.service.registry.lock().is_empty()
    }

    /// Register a global hotkey that invokes `f` on the egui UI thread inside
    /// [`GlobalHotkey::pump`].
    ///
    /// `f` receives the [`HotkeyEvent`]; use its state to react to presses
    /// and releases. Returns a [`HotkeyRegistration`]; drop it to unregister.
    pub fn on_hotkey<F>(&self, hotkey: HotKey, f: F) -> Result<HotkeyRegistration>
    where
        F: FnMut(HotkeyEvent) + Send + 'static,
    {
        self.register_internal(hotkey, Some(Box::new(f)))
    }

    /// Register a global hotkey with no callback (id reserved).
    pub fn register(&self, hotkey: HotKey) -> Result<HotkeyRegistration> {
        self.register_internal(hotkey, None)
    }

    fn register_internal(
        &self,
        public: HotKey,
        handler: Option<Box<dyn FnMut(HotkeyEvent) + Send + 'static>>,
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

        if self.service.registry.lock().values().any(|r| r.public == public) {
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
/// The registry lock is held only to copy the entry's handler out; user code
/// runs outside the lock, so a callback that re-enters the registry cannot
/// deadlock. Callbacks are swapped back into the registry afterwards so they
/// persist across multiple presses. Returns whether the event reached
/// application code.
fn dispatch_event(
    registry: &Arc<Mutex<HashMap<u32, Registration>>>,
    e: GlobalHotKeyEvent,
) -> bool {
    use global_hotkey_core::HotkeyState;

    let (public, handler) = {
        let mut registry = registry.lock();
        match registry.get_mut(&e.id) {
            Some(registration) => {
                if !global_hotkey_core::should_dispatch(registration.pressed, e.state) {
                    return false;
                }
                registration.pressed = matches!(e.state, HotkeyState::Pressed);
                (registration.public.clone(), registration.handler.take())
            }
            None => return false,
        }
    };

    let event = HotkeyEvent {
        hotkey: public,
        state: e.state,
    };

    if let Some(mut handler) = handler {
        handler(event);
        if let Some(registration) = registry.lock().get_mut(&e.id) {
            registration.handler = Some(handler);
        }
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_from_egui_maps_modifiers_and_key() {
        let modifiers = egui::Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        let hotkey = hotkey_from_egui(modifiers, egui::Key::G);
        assert!(hotkey.modifiers().has_control());
        assert!(hotkey.modifiers().has_shift());
        assert!(!hotkey.modifiers().has_alt());
        assert_eq!(hotkey.key(), "g");
    }

    #[test]
    fn hotkey_from_egui_maps_function_keys() {
        let hotkey = hotkey_from_egui(egui::Modifiers::default(), egui::Key::F1);
        assert_eq!(hotkey.key(), "f1");
    }

    #[test]
    fn should_dispatch_edges_still_hold() {
        use global_hotkey_core::HotkeyState;
        assert!(global_hotkey_core::should_dispatch(false, HotkeyState::Pressed));
        assert!(!global_hotkey_core::should_dispatch(true, HotkeyState::Pressed));
    }
}
