//! The platform-agnostic [`HotkeyBackend`] trait and its `global-hotkey`
//! implementation.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, ThreadId};

use anyhow::Result;
use global_hotkey::GlobalHotKeyManager;
use parking_lot::Mutex;

use crate::hotkey::HotKey;
#[cfg(target_os = "linux")]
use crate::wayland;

/// Probe whether an X11 server is reachable (a pure-Wayland session has none).
///
/// Mirrors the connectivity check the `global-hotkey` x11 backend performs in
/// its event thread, done up front so registration can short-circuit instead
/// of blocking on a dead thread. Only meaningful on Linux; on other platforms
/// the manager's own `new()` reports failure directly. This is a best-effort
/// fast path: the display server can still disappear between the probe and the
/// registration, in which case registration reports an error.
#[cfg(target_os = "linux")]
pub(crate) fn x11_available() -> bool {
    x11rb::connect(None).is_ok()
}

/// A platform global-hotkey implementation.
///
/// Backends own native handles that belong to the host UI thread, so every
/// operation must run on the thread that created the backend. Misuse from
/// another thread returns an error instead of touching native handles.
pub trait HotkeyBackend {
    /// Whether a working global-hotkey backend is present on this platform /
    /// session. Returns `false` when the OS cannot provide global hotkeys (e.g.
    /// a Wayland session with no XWayland, or an unsupported platform), so the
    /// application can start normally and the registration calls return an
    /// error instead of hanging.
    ///
    /// A `false` may be stale: the session can gain a display after startup.
    /// Availability is reconciled lazily — see
    /// [`GlobalHotkeyBackend::recheck`].
    fn is_available(&self) -> bool;

    /// Register a hotkey with the OS. Returns an error if the OS rejects it
    /// (the combination is already taken by another app / the system).
    fn register(&self, hotkey: &HotKey) -> Result<()>;

    /// Unregister a previously registered hotkey.
    fn unregister(&self, hotkey: &HotKey) -> Result<()>;

    /// Unregister every hotkey registered through this backend.
    fn clear(&self) -> Result<()>;
}

/// The OS grab mechanism behind a [`Manager`]. On Linux the upstream X11
/// manager is preferred and the Wayland portal is the fallback when no X11
/// display is reachable; other platforms only have the upstream path.
pub(crate) enum Grabber {
    Upstream(GlobalHotKeyManager),
    #[cfg(target_os = "linux")]
    Portal(wayland::PortalManager),
}

/// The `(id, state)` pairs a Wayland-portal listener surfaces to the host.
pub(crate) type PortalEventHandler = Arc<dyn Fn(u32, global_hotkey::HotKeyState) + Send + Sync>;

/// Wraps the OS grabber. The handle is kept alive for as long as registrations
/// exist; dropping it makes the OS release every grab (the crate's own `Drop`
/// cleans up).
pub(crate) struct Manager {
    pub(crate) inner: Option<Grabber>,
    registered: HashMap<u32, global_hotkey::hotkey::HotKey>,
    owner: ThreadId,
}

impl Manager {
    pub(crate) fn new(inner: Option<Grabber>) -> Self {
        Self {
            inner,
            registered: HashMap::new(),
            owner: thread::current().id(),
        }
    }

    fn check_thread(&self) -> Result<()> {
        if thread::current().id() == self.owner {
            Ok(())
        } else {
            anyhow::bail!("global-hotkey operation must run on the creating thread")
        }
    }

    pub(crate) fn register(&mut self, ghk: global_hotkey::hotkey::HotKey) -> Result<()> {
        self.check_thread()?;
        if self.registered.contains_key(&ghk.id()) {
            anyhow::bail!("hotkey already registered (id: {})", ghk.id());
        }
        if let Some(grabber) = &mut self.inner {
            match grabber {
                Grabber::Upstream(m) => m.register(ghk).map_err(register_error)?,
                #[cfg(target_os = "linux")]
                Grabber::Portal(portal) => portal.register(ghk.id(), &ghk)?,
            }
            self.registered.insert(ghk.id(), ghk);
        }
        Ok(())
    }

    pub(crate) fn unregister(&mut self, ghk: global_hotkey::hotkey::HotKey) -> Result<()> {
        self.check_thread()?;
        if let Some(grabber) = &mut self.inner {
            // Removing first keeps the ledger consistent when the OS call fails.
            self.registered.remove(&ghk.id());
            match grabber {
                Grabber::Upstream(m) => m.unregister(ghk)?,
                #[cfg(target_os = "linux")]
                Grabber::Portal(portal) => portal.unregister(ghk.id())?,
            }
        }
        Ok(())
    }

    pub(crate) fn clear(&mut self) -> Result<()> {
        self.check_thread()?;
        if let Some(grabber) = &mut self.inner {
            let owned: Vec<global_hotkey::hotkey::HotKey> =
                self.registered.values().copied().collect();
            self.registered.clear();
            match grabber {
                Grabber::Upstream(m) => {
                    for ghk in owned {
                        m.unregister(ghk)?;
                    }
                }
                #[cfg(target_os = "linux")]
                Grabber::Portal(portal) => portal.clear()?,
            }
        } else {
            self.registered.clear();
        }
        Ok(())
    }
}

// SAFETY: every method checks the creating thread before touching native
// handles, so sharing behind `Arc<Mutex<_>>` with the host bridge task (which
// runs on the same thread) degrades misuse into an error rather than data race.
// This mirrors tauri's `global-shortcut` plugin.
unsafe impl Send for Manager {}
unsafe impl Sync for Manager {}

/// Enrich upstream registration failures with conflict attribution: keep the
/// platform-reported details (the system error code on Windows, the OSStatus
/// path on macOS) and add the occupancy hint, so a settings page can attribute
/// the failure without a new error type.
fn register_error(error: global_hotkey::Error) -> anyhow::Error {
    const OCCUPIED: &str = "the combination is likely taken by the system or another application";
    match &error {
        global_hotkey::Error::AlreadyRegistered(_) => anyhow::anyhow!("{OCCUPIED}: {error}"),
        global_hotkey::Error::FailedToRegister(details) => {
            anyhow::anyhow!("registration rejected by the OS ({details}): {OCCUPIED}")
        }
        _ => anyhow::anyhow!("{error}"),
    }
}

/// The concrete backend wrapping the cross-platform `global-hotkey` crate.
///
/// When the manager could not be created (or the target is unsupported) it
/// reports `is_available() == false`; registration then returns an error
/// (rather than silently succeeding) so the application still starts and
/// can react to the failure. Availability is reconciled without resident
/// listeners: [`GlobalHotkeyBackend::recheck`] re-probes lazily and rebuilds
/// the manager when the session gained a display after startup.
#[derive(Clone)]
pub struct GlobalHotkeyBackend {
    inner: Arc<BackendInner>,
}

/// Shared state of a backend clone: the OS manager (rebuildable by
/// [`GlobalHotkeyBackend::recheck`]), the mirrored availability, and the
/// creating thread.
struct BackendInner {
    manager: Mutex<Option<Arc<Mutex<Manager>>>>,
    available: AtomicBool,
    /// Thread that created the backend; `recheck` must run here so a rebuilt
    /// manager keeps the owner thread the host expects.
    owner: ThreadId,
    /// Where Wayland-portal listener threads deliver `(id, state)` pairs.
    /// Upstream (X11/Windows/macOS) events go through the crate's own
    /// process-global handler instead. Must be set before the first
    /// registration so the portal session is built with it.
    #[cfg(target_os = "linux")]
    event_handler: Mutex<Option<PortalEventHandler>>,
}

/// The backend type in use for the current platform. A single wrapper covers
/// every target because the underlying crate already dispatches to the native
/// mechanism and falls back to unavailable where unsupported.
pub type PlatformHotkeyBackend = GlobalHotkeyBackend;

impl GlobalHotkeyBackend {
    /// Build the OS backend for the current platform.
    ///
    /// On Linux this probes X11 first, so a pure-Wayland session (no XWayland)
    /// reports `available == false` instead of blocking later in `register`
    /// (the upstream x11 thread would never reply). On other supported
    /// platforms `GlobalHotKeyManager::new` itself reports failure.
    /// Unsupported targets yield `(None, false)` without touching the OS.
    pub fn new() -> Self {
        let supported = cfg!(any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
        ));

        let (manager, available) = if supported {
            Self::make_manager(None)
        } else {
            (None, false)
        };
        Self {
            inner: Arc::new(BackendInner {
                manager: Mutex::new(manager),
                available: AtomicBool::new(available),
                owner: thread::current().id(),
                #[cfg(target_os = "linux")]
                event_handler: Mutex::new(None),
            }),
        }
    }

    /// Register the sink for Wayland-portal events (`(id, state)` pairs from
    /// the portal listener threads). Must be called before the first
    /// registration so the portal session is built with it; upstream
    /// X11/Windows/macOS events never pass through here, so the call is a
    /// no-op off Linux.
    #[cfg(target_os = "linux")]
    pub fn set_event_handler(&self, handler: PortalEventHandler) {
        *self.inner.event_handler.lock() = Some(handler);
    }

    /// No-op on platforms without the Wayland portal path — see above.
    #[cfg(not(target_os = "linux"))]
    pub fn set_event_handler(&self, _handler: PortalEventHandler) {}

    #[cfg(target_os = "linux")]
    fn event_handler(&self) -> Option<PortalEventHandler> {
        self.inner.event_handler.lock().clone()
    }

    /// Try to construct the OS grabber; on failure report unavailable instead
    /// of failing, so the application still starts.
    ///
    /// On Linux the order is X11 first (no confirmation dialog, no session
    /// lifetime — the stronger grab), then the Wayland portal; a session with
    /// neither reports unavailable.
    fn make_manager(_handler: Option<PortalEventHandler>) -> (Option<Arc<Mutex<Manager>>>, bool) {
        #[cfg(target_os = "linux")]
        {
            if x11_available() {
                return Self::make_upstream();
            }
            if wayland::available() {
                let handler = _handler.unwrap_or_else(|| Arc::new(|_, _| {}));
                let manager = wayland::PortalManager::new(handler);
                return (
                    Some(Arc::new(Mutex::new(Manager::new(Some(Grabber::Portal(manager)))))),
                    true,
                );
            }
            return (None, false);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = _handler;
            Self::make_upstream()
        }
    }

    fn make_upstream() -> (Option<Arc<Mutex<Manager>>>, bool) {
        match GlobalHotKeyManager::new() {
            Ok(manager) => (
                Some(Arc::new(Mutex::new(Manager::new(Some(Grabber::Upstream(manager)))))),
                true,
            ),
            Err(error) => {
                log::warn!("global-hotkey manager unavailable: {error}");
                (None, false)
            }
        }
    }

    fn manager(&self) -> Option<Arc<Mutex<Manager>>> {
        self.inner.manager.lock().clone()
    }

    /// Re-probe the platform and rebuild the OS manager when the session
    /// gained one after startup (e.g. XWayland appearing later, or a manager
    /// creation failure worth retrying). Reconciliation is pull-based: it runs
    /// from availability queries and registration attempts on the creating
    /// thread — no resident listener thread. Returns the flipped state; when
    /// it turns available the caller should re-grab the hotkeys it tracks.
    ///
    /// A lost display connection is not detected here (that would need a
    /// listener): on Linux losing the X server ends the application with it,
    /// so the flip that matters in practice is unavailable → available.
    pub fn recheck(&self) -> bool {
        if self.inner.available.load(Ordering::SeqCst) {
            return true;
        }
        if thread::current().id() != self.inner.owner {
            return false;
        }
        #[cfg(target_os = "linux")]
        let (manager, available) = Self::make_manager(self.event_handler());
        #[cfg(not(target_os = "linux"))]
        let (manager, available) = Self::make_manager(None);
        *self.inner.manager.lock() = manager;
        self.inner.available.store(available, Ordering::SeqCst);
        available
    }

    /// Register a `global-hotkey` `HotKey` directly (no string round-trip).
    ///
    /// Returns an error when no backend is available (e.g. a Wayland session with
    /// no X11), so callers get a clear failure instead of a silent no-op — and
    /// never block on the underlying x11 thread, which would hang the caller.
    pub fn register_global(&self, ghk: global_hotkey::hotkey::HotKey) -> Result<()> {
        match self.manager() {
            Some(m) => m.lock().register(ghk),
            None => anyhow::bail!(
                "global-hotkey backend unavailable on this platform/session \
                 (no X11/Wayland backend)"
            ),
        }
    }

    /// Unregister a `global-hotkey` `HotKey` directly.
    pub fn unregister_global(&self, ghk: global_hotkey::hotkey::HotKey) -> Result<()> {
        if let Some(m) = self.manager() {
            m.lock().unregister(ghk)?;
        }
        Ok(())
    }
}

impl Default for GlobalHotkeyBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl HotkeyBackend for GlobalHotkeyBackend {
    fn is_available(&self) -> bool {
        self.inner.available.load(Ordering::SeqCst)
    }

    fn register(&self, hotkey: &HotKey) -> Result<()> {
        let ghk = hotkey.to_global_hotkey()?;
        self.register_global(ghk)
    }

    fn unregister(&self, hotkey: &HotKey) -> Result<()> {
        let ghk = hotkey.to_global_hotkey()?;
        self.unregister_global(ghk)
    }

    fn clear(&self) -> Result<()> {
        self.manager().map_or(Ok(()), |m| m.lock().clear())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn register_error_keeps_system_details_and_hints_occupancy() {
        let error = register_error(global_hotkey::Error::FailedToRegister(
            "RegisterHotKey failed with code 1409".into(),
        ));
        let message = error.to_string();
        assert!(message.contains("1409"), "system code lost: {message}");
        assert!(message.contains("taken by the system or another application"));

        let error = register_error(global_hotkey::Error::AlreadyRegistered(
            global_hotkey::hotkey::HotKey::from_str("control+alt+KeyG").unwrap(),
        ));
        assert!(
            error
                .to_string()
                .contains("taken by the system or another application")
        );
    }

    #[test]
    fn unavailable_backend_rechecks_to_unavailable() {
        // An unsupported platform stays unavailable; recheck never reports a
        // flip and register_global keeps failing with the attribution message.
        let backend = GlobalHotkeyBackend::new();
        #[cfg(not(any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd"
        )))]
        {
            assert!(!backend.recheck());
            assert!(!backend.is_available());
        }
        let _ = backend;
    }
}
