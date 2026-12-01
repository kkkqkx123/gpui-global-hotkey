//! The GPUI-side global-hotkey service: process-wide singleton, bridge task,
//! action dispatch and callback invocation.
//!
//! The OS grabs themselves live in [`global_hotkey_core`]; this module only
//! runs what touches application state, always on the GPUI main thread.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::thread::{self, ThreadId};

use anyhow::Result;
use flume::Sender;
use global_hotkey::GlobalHotKeyEvent;
use global_hotkey_core::{GlobalHotkeyBackend, HotKey, HotkeyBackend, HotkeyEvent};
use gpui::{Action, App, AsyncApp};
use parking_lot::Mutex;

/// A boxed GPUI action, dispatchable from the bridge task.
pub type AnyAction = Arc<dyn Action + Send + Sync + 'static>;

/// Build a core [`HotKey`] from a GPUI [`Keystroke`](gpui::Keystroke),
/// ignoring its `key_char` (only the key name and the modifiers matter for a
/// system grab).
pub fn hotkey_from_keystroke(keystroke: &gpui::Keystroke) -> HotKey {
    let mut modifiers = global_hotkey_core::HotKeyModifiers::new();
    modifiers.control(keystroke.modifiers.control);
    modifiers.alt(keystroke.modifiers.alt);
    modifiers.shift(keystroke.modifiers.shift);
    modifiers.platform(keystroke.modifiers.platform);
    HotKey::from_parts(modifiers, keystroke.key.to_string())
}

/// A per-registration entry kept in the main-thread registry.
struct Registration {
    /// The `global-hotkey` representation, used for id and unregistration.
    ghk: global_hotkey::hotkey::HotKey,
    /// The framework-free hotkey, surfaced on the event.
    public: HotKey,
    /// An action dispatched on `Pressed` (reaches `App::on_action` when unfocused).
    action: Option<AnyAction>,
    /// A callback invoked on `Pressed` (and `Released` when present).
    handler: Option<Box<dyn FnMut(&mut App, HotkeyEvent) + Send + 'static>>,
    /// Whether the OS currently reports this hotkey as held.
    pressed: bool,
}

/// Messages delivered to the bridge task on the GPUI main thread.
///
/// A single channel carries both OS events and control requests, so the bridge
/// loop needs no `flume::select!` (which would require flume's opt-in `select`
/// feature).
enum BridgeMsg {
    /// An OS hotkey event to dispatch.
    Event(GlobalHotKeyEvent),
    /// Unregister the hotkey with this id (the OS call runs on the main thread).
    Unregister(u32),
}

/// The process-wide service backing every [`GlobalHotkey`] handle.
///
/// Because `global-hotkey`'s OS event handler is a process-global `OnceCell`
/// (see [`GlobalHotKeyEvent::set_event_handler`]), this service is created at
/// most once per process via [`GlobalHotkeyService::get_or_init`]. All handles
/// share its backend, registry, and bridge task. The service is intentionally
/// resident for the process lifetime: the upstream handler cannot be reset, so a
/// torn-down service cannot be re-created within the same process (tauri's
/// `global-shortcut` plugin is likewise process-resident).
struct GlobalHotkeyService {
    /// The OS backend; `is_available()` reflects whether registration will work.
    backend: GlobalHotkeyBackend,
    /// Shared registry of all currently-registered hotkeys (across *every*
    /// [`GlobalHotkey`] handle in the process).
    registry: Arc<Mutex<HashMap<u32, Registration>>>,
    /// The sender side of the bridge channel; used when a registration is
    /// dropped off the creating thread.
    bridge_tx: Sender<BridgeMsg>,
    /// Thread that created the backend; every OS call must run here.
    owner: ThreadId,
}

impl GlobalHotkeyService {
    /// Return the process-wide service, creating it on first call.
    ///
    /// `cx` is required only for the very first call (to spawn the bridge task
    /// on the GPUI main thread); subsequent calls ignore it and return the
    /// already-created shared service.
    fn get_or_init(cx: &mut App) -> Arc<Self> {
        static SERVICE: OnceLock<Arc<GlobalHotkeyService>> = OnceLock::new();
        SERVICE
            .get_or_init(|| Arc::new(GlobalHotkeyService::new(cx)))
            .clone()
    }

    fn new(cx: &mut App) -> Self {
        // The backend probes the platform up front (on Linux: X11
        // connectivity), so a session without a working backend reports
        // `available == false` instead of blocking later in `register`.
        let backend = GlobalHotkeyBackend::new();
        let available = backend.is_available();

        let (bridge_tx, bridge_rx) = flume::unbounded::<BridgeMsg>();
        let registry = Arc::new(Mutex::new(HashMap::new()));

        // Install the OS event handler exactly once. `OnceLock` guarantees this
        // closure is created only on the first `new` call; the upstream
        // `OnceCell` would silently ignore any later attempt anyway.
        if available {
            let event_tx = bridge_tx.clone();
            GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
                let _ = event_tx.send(BridgeMsg::Event(e));
            }));
        }

        // Bridge task runs on the GPUI main thread. The returned `Task` handle
        // is intentionally dropped — dropping it does not cancel the spawned
        // future, so the loop runs for the process lifetime. Async receive
        // keeps the main thread responsive while idle.
        let app = cx.to_async();
        let registry_bridge = registry.clone();
        let backend_bridge = backend.clone();
        let app_bridge = app.clone();
        let _bridge_task = cx.spawn(move |_cx: &mut AsyncApp| {
            let app = app_bridge;
            async move {
                while let Ok(msg) = bridge_rx.recv_async().await {
                    match msg {
                        BridgeMsg::Event(e) => dispatch_event(&registry_bridge, &app, e),
                        BridgeMsg::Unregister(id) => {
                            if let Some(entry) = registry_bridge.lock().remove(&id) {
                                let _ = backend_bridge.unregister_global(entry.ghk);
                            }
                        }
                    }
                }
            }
        });

        Self {
            backend,
            registry,
            bridge_tx,
            owner: thread::current().id(),
        }
    }

    fn unregister_now(&self, id: u32, ghk: global_hotkey::hotkey::HotKey) {
        self.registry.lock().remove(&id);
        let _ = self.backend.unregister_global(ghk);
    }
}

/// A handle to the system global-hotkey service.
///
/// Cheaply cloneable (`Arc`): every handle in the process shares the same
/// underlying [`GlobalHotkeyService`] (one backend, one registry, one bridge
/// task). Create it inside `application().run(|cx| …)` and call its methods
/// there. Registering a shortcut returns a [`HotkeyRegistration`] whose lifetime
/// is the registration — drop it to unregister.
pub struct GlobalHotkey {
    service: Arc<GlobalHotkeyService>,
}

impl Clone for GlobalHotkey {
    fn clone(&self) -> Self {
        Self {
            service: self.service.clone(),
        }
    }
}

impl GlobalHotkey {
    /// Obtain a handle to the process-wide global-hotkey service.
    ///
    /// The first call in the process creates the service (installing the OS event
    /// handler and spawning the bridge task on the GPUI main thread); later calls
    /// return a shared handle. Never blocks startup: if the OS cannot provide
    /// global hotkeys (e.g. a Wayland session without XWayland, or an
    /// unsupported platform), the handle is still returned with
    /// [`GlobalHotkey::is_available`] reporting `false`, and every registration
    /// call returns an error instead of hanging.
    pub fn new(cx: &mut App) -> Result<Self> {
        Ok(Self {
            service: GlobalHotkeyService::get_or_init(cx),
        })
    }

    /// Whether a working global-hotkey backend exists on this platform / session.
    ///
    /// On Linux this reflects X11 connectivity (a pure Wayland session returns
    /// `false`); on Windows / macOS it reflects whether the manager could be
    /// created. When `false`, [`GlobalHotkey::on_hotkey`] / `register`
    /// return an error.
    pub fn is_available(&self) -> bool {
        self.service.backend.is_available()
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

    /// Register a global hotkey that dispatches a GPUI [`Action`](gpui::Action).
    ///
    /// When the app is unfocused, the action reaches the application-level
    /// [`App::on_action`](gpui::App::on_action) listener (commonly used to show
    /// or focus the main window). Returns a [`HotkeyRegistration`] whose lifetime
    /// is the registration; drop it to unregister.
    pub fn on_hotkey<A>(&self, hotkey: HotKey, action: A) -> Result<HotkeyRegistration>
    where
        A: Action + Send + Sync + 'static,
    {
        self.register_internal(hotkey, Some(Arc::new(action)), None)
    }

    /// Register a global hotkey that invokes `f` on the GPUI main thread.
    ///
    /// `f` receives the [`HotkeyEvent`]; use `ev.state` to react to `Pressed`
    /// and/or `Released`. Returns a [`HotkeyRegistration`]; drop it to unregister.
    pub fn on_hotkey_with<F>(&self, hotkey: HotKey, f: F) -> Result<HotkeyRegistration>
    where
        F: FnMut(&mut App, HotkeyEvent) + Send + 'static,
    {
        self.register_internal(hotkey, None, Some(Box::new(f)))
    }

    /// Register a global hotkey with no action or callback (id reserved, e.g. for
    /// later inspection).
    pub fn register(&self, hotkey: HotKey) -> Result<HotkeyRegistration> {
        self.register_internal(hotkey, None, None)
    }

    fn register_internal(
        &self,
        public: HotKey,
        action: Option<AnyAction>,
        handler: Option<Box<dyn FnMut(&mut App, HotkeyEvent) + Send + 'static>>,
    ) -> Result<HotkeyRegistration> {
        // Fast-fail before doing any work: if the backend cannot register (e.g.
        // a Wayland session with no X11), report it as an error rather than
        // letting the underlying `register` block on a dead thread.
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
        // The OS grab runs on the main thread (this method runs there).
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

impl Drop for GlobalHotkey {
    fn drop(&mut self) {
        // The service is process-resident: dropping a handle does not tear it
        // down (other handles may still depend on it, and the upstream event
        // handler cannot be reset). Registrations are owned by
        // [`HotkeyRegistration`], whose `Drop` still unregisters them
        // individually.
    }
}

/// A handle to one registered hotkey. Drop it to unregister. On the creating
/// thread the OS grab is released synchronously, so an immediate re-register
/// observes the release; off-thread drops forward to the bridge task.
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

/// Deliver an OS hotkey event on the GPUI main thread.
///
/// The registry lock is held only to copy the entry's action / handler out; user
/// code (action dispatch and callbacks) runs *outside* the lock, so a callback
/// that re-enters the registry cannot deadlock (the lesson tauri's plugin bakes
/// in). Callbacks are swapped back into the registry afterwards so they persist
/// across multiple presses.
fn dispatch_event(
    registry: &Arc<Mutex<HashMap<u32, Registration>>>,
    app: &AsyncApp,
    e: GlobalHotKeyEvent,
) {
    use global_hotkey_core::HotkeyState;

    let (action, public, handler) = {
        let mut registry = registry.lock();
        match registry.get_mut(&e.id) {
            Some(registration) => {
                if !global_hotkey_core::should_dispatch(registration.pressed, e.state) {
                    return;
                }
                registration.pressed = matches!(e.state, HotkeyState::Pressed);
                (
                    registration.action.clone(),
                    registration.public.clone(),
                    registration.handler.take(),
                )
            }
            None => return,
        }
    };

    let event = HotkeyEvent {
        hotkey: public,
        state: e.state,
    };

    match e.state {
        HotkeyState::Pressed => {
            if let Some(action) = action {
                let _ = app.update(|cx| cx.dispatch_action(&*action));
            }
            if let Some(mut handler) = handler {
                let _ = app.update(|cx| handler(cx, event));
                if let Some(registration) = registry.lock().get_mut(&e.id) {
                    registration.handler = Some(handler);
                }
            }
        }
        HotkeyState::Released => {
            if let Some(mut handler) = handler {
                let _ = app.update(|cx| handler(cx, event));
                if let Some(registration) = registry.lock().get_mut(&e.id) {
                    registration.handler = Some(handler);
                }
            }
        }
    }
}
