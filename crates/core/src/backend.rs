//! The platform-agnostic [`HotkeyBackend`] trait and its `global-hotkey`
//! implementation.

use std::collections::HashMap;
use std::sync::Arc;
use std::thread::{self, ThreadId};

use anyhow::Result;
use global_hotkey::GlobalHotKeyManager;
use parking_lot::Mutex;

use crate::hotkey::HotKey;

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
    fn is_available(&self) -> bool;

    /// Register a hotkey with the OS. Returns an error if the OS rejects it
    /// (the combination is already taken by another app / the system).
    fn register(&self, hotkey: &HotKey) -> Result<()>;

    /// Unregister a previously registered hotkey.
    fn unregister(&self, hotkey: &HotKey) -> Result<()>;

    /// Unregister every hotkey registered through this backend.
    fn clear(&self) -> Result<()>;
}

/// Wraps `global_hotkey::GlobalHotKeyManager`. The manager handle is kept alive
/// for as long as registrations exist; dropping it makes the OS release every
/// grab (the crate's own `Drop` cleans up).
pub(crate) struct Manager {
    pub(crate) inner: Option<GlobalHotKeyManager>,
    registered: HashMap<u32, global_hotkey::hotkey::HotKey>,
    owner: ThreadId,
}

impl Manager {
    pub(crate) fn new(inner: Option<GlobalHotKeyManager>) -> Self {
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
        if let Some(m) = &self.inner {
            m.register(ghk)?;
            self.registered.insert(ghk.id(), ghk);
        }
        Ok(())
    }

    pub(crate) fn unregister(&mut self, ghk: global_hotkey::hotkey::HotKey) -> Result<()> {
        self.check_thread()?;
        if let Some(m) = &self.inner {
            // Removing first keeps the ledger consistent when the OS call fails.
            self.registered.remove(&ghk.id());
            m.unregister(ghk)?;
        }
        Ok(())
    }

    pub(crate) fn clear(&mut self) -> Result<()> {
        self.check_thread()?;
        if let Some(m) = &self.inner {
            let owned: Vec<global_hotkey::hotkey::HotKey> =
                self.registered.values().copied().collect();
            self.registered.clear();
            for ghk in owned {
                m.unregister(ghk)?;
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

/// The concrete backend wrapping the cross-platform `global-hotkey` crate.
///
/// When the manager could not be created (or the target is unsupported) it holds
/// `None` and reports `is_available() == false`; registration then returns an
/// error (rather than silently succeeding) so the application still starts and
/// can react to the failure.
#[derive(Clone)]
pub struct GlobalHotkeyBackend {
    manager: Option<Arc<Mutex<Manager>>>,
    available: bool,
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
            Self::make_manager()
        } else {
            (None, false)
        };
        Self { manager, available }
    }

    /// Try to construct the `global-hotkey` manager; on failure report
    /// unavailable instead of failing, so the application still starts.
    fn make_manager() -> (Option<Arc<Mutex<Manager>>>, bool) {
        #[cfg(target_os = "linux")]
        if !x11_available() {
            return (None, false);
        }
        match GlobalHotKeyManager::new() {
            Ok(manager) => (
                Some(Arc::new(Mutex::new(Manager::new(Some(manager))))),
                true,
            ),
            Err(error) => {
                log::warn!("global-hotkey manager unavailable: {error}");
                (None, false)
            }
        }
    }

    /// Register a `global-hotkey` `HotKey` directly (no string round-trip).
    ///
    /// Returns an error when no backend is available (e.g. a Wayland session with
    /// no X11), so callers get a clear failure instead of a silent no-op — and
    /// never block on the underlying x11 thread, which would hang the caller.
    pub fn register_global(&self, ghk: global_hotkey::hotkey::HotKey) -> Result<()> {
        match &self.manager {
            Some(m) => m.lock().register(ghk),
            None => anyhow::bail!(
                "global-hotkey backend unavailable on this platform/session \
                 (no X11/Wayland backend)"
            ),
        }
    }

    /// Unregister a `global-hotkey` `HotKey` directly.
    pub fn unregister_global(&self, ghk: global_hotkey::hotkey::HotKey) -> Result<()> {
        if let Some(m) = &self.manager {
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
        self.available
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
        self.manager
            .as_ref()
            .map_or(Ok(()), |m| m.lock().clear())
    }
}
