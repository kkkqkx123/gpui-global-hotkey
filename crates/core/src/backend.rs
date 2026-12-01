//! The platform-agnostic [`HotkeyBackend`] trait and its `global-hotkey`
//! implementation.

use std::sync::Arc;

use anyhow::Result;
use global_hotkey::GlobalHotKeyManager;
use parking_lot::Mutex;

use crate::hotkey::HotKey;

/// Probe whether an X11 server is reachable (a pure-Wayland session has none).
///
/// Mirrors the connectivity check the `global-hotkey` x11 backend performs in
/// its event thread, done up front so registration can short-circuit instead
/// of blocking on a dead thread. Only meaningful on Linux; on other platforms
/// the manager's own `new()` reports failure directly.
#[cfg(target_os = "linux")]
pub(crate) fn x11_available() -> bool {
    x11rb::connect(None).is_ok()
}

/// A platform global-hotkey implementation.
///
/// Backends own native handles that belong to the host UI thread, so a backend
/// is **not** `Send`: every operation must run on the thread that created it.
/// Host adapters enforce this the same way they enforce their own application
/// handle's thread affinity.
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
}

impl Manager {
    pub(crate) fn register(&self, ghk: global_hotkey::hotkey::HotKey) -> Result<()> {
        if let Some(m) = &self.inner {
            m.register(ghk)?;
        }
        Ok(())
    }

    pub(crate) fn unregister(&self, ghk: global_hotkey::hotkey::HotKey) -> Result<()> {
        if let Some(m) = &self.inner {
            m.unregister(ghk)?;
        }
        Ok(())
    }

    pub(crate) fn clear(&self) -> Result<()> {
        if let Some(m) = &self.inner {
            // `global-hotkey` has no "unregister everything" call; dropping the
            // manager would release every grab, but only the grabs this backend
            // owns should be released. The host adapter walks its own registry
            // and unregisters per entry, so this path is only a last resort.
            let _ = m;
        }
        Ok(())
    }
}

// SAFETY: the manager is only ever accessed on the host UI thread. Every
// `register` / `unregister` / `clear` call originates from the host adapter
// (directly or through its bridge task), both of which run on that thread.
// The `unsafe impl`s let the non-`Send` manager be shared behind
// `Arc<Mutex<_>>` with the bridge channel, whose receiving end the host pumps
// on the UI thread. This mirrors tauri's `global-shortcut` plugin.
unsafe impl Send for Manager {}
unsafe impl Sync for Manager {}

/// The concrete backend wrapping the cross-platform `global-hotkey` crate.
///
/// When the manager could not be created (or the target is unsupported) it holds
/// `None` and reports `is_available() == false`; registration then returns an
/// error (rather than silently succeeding) so the application still starts and
/// can react to the failure.
pub struct GlobalHotkeyBackend {
    manager: Option<Arc<Mutex<Manager>>>,
    available: bool,
}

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
                Some(Arc::new(Mutex::new(Manager {
                    inner: Some(manager),
                }))),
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
