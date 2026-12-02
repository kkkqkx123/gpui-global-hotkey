//! Wayland-native global hotkeys through the XDG desktop portal.
//!
//! Implements the `org.freedesktop.portal.GlobalShortcuts` interface (version
//! 2) over D-Bus: a session is created lazily on the first registration, the
//! portal's `Activated` / `Deactivated` signals arrive on dedicated listener
//! threads and are surfaced as `(id, state)` pairs through the backend's event
//! handler. See `docs/plan/global-hotkey-wayland-native-shortcuts.md`.

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use global_hotkey::HotKeyState;
use zbus::blocking::MessageIterator;
use zbus::MatchRule;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::wayland_trigger::trigger_from_hotkey;

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const SESSION_IFACE: &str = "org.freedesktop.portal.Session";

/// `CreateSession` answers without user interaction; anything slower means the
/// portal is not healthy.
const CREATE_TIMEOUT: Duration = Duration::from_secs(5);
/// `BindShortcuts` may present a confirmation dialog the user has to read.
const BIND_TIMEOUT: Duration = Duration::from_secs(60);

/// The `(id, state)` pairs the listener threads surface to the backend.
pub(crate) type PortalEventHandler = Arc<dyn Fn(u32, HotKeyState) + Send + Sync>;

/// Whether the Wayland portal route can be attempted on this session: a session
/// bus that answers and a portal exposing the GlobalShortcuts interface.
pub(crate) fn available() -> bool {
    (|| -> Result<bool> {
        let conn = zbus::blocking::Connection::session()?;
        let proxy = portal_proxy(&conn)?;
        Ok(proxy.get_property::<u32>("version").is_ok())
    })()
    .unwrap_or(false)
}

/// Owns the portal session and the mirror of the grabs bound to it.
///
/// All D-Bus round-trips run synchronously on the caller (the backend's
/// creating thread); only the signal listeners run on their own thread — the
/// portal counterpart of the upstream crate's internal X11 event thread.
pub(crate) struct PortalManager {
    /// The live session; replaced on every rebind so the previous
    /// connection's listeners die with it.
    session: Option<Session>,
    /// Mirror of the core `Manager` ledger: id → trigger string (the
    /// `preferred_trigger` sent to the portal).
    bound: HashMap<u32, String>,
    event_handler: PortalEventHandler,
}

impl PortalManager {
    pub(crate) fn new(event_handler: PortalEventHandler) -> Self {
        Self {
            session: None,
            bound: HashMap::new(),
            event_handler,
        }
    }

    pub(crate) fn register(
        &mut self,
        id: u32,
        hotkey: &global_hotkey::hotkey::HotKey,
    ) -> Result<()> {
        let trigger = trigger_from_hotkey(hotkey)?;
        self.bound.insert(id, trigger);
        self.rebind()
    }

    pub(crate) fn unregister(&mut self, id: u32) -> Result<()> {
        self.bound.remove(&id);
        self.rebind()
    }

    pub(crate) fn clear(&mut self) -> Result<()> {
        self.bound.clear();
        // Dropping the session closes the connection and releases every grab.
        self.session = None;
        Ok(())
    }

    /// Bind the whole ledger to a fresh session: the portal allows exactly one
    /// `BindShortcuts` per session, so a ledger change is applied by closing
    /// the old session and rebinding the full set. Backends remember per-app
    /// grants, so rebinding already-allowed combinations does not re-prompt.
    fn rebind(&mut self) -> Result<()> {
        if self.bound.is_empty() {
            self.session = None;
            return Ok(());
        }

        let conn = zbus::blocking::Connection::session()?;
        let session_handle = create_session(&conn)?;
        bind_shortcuts(&conn, &session_handle, &self.bound)?;
        spawn_listeners(&conn, self.event_handler.clone());
        self.session = Some(Session {
            conn,
            handle: session_handle,
        });
        Ok(())
    }
}

struct Session {
    conn: zbus::blocking::Connection,
    handle: OwnedObjectPath,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Best effort: closing the session releases every grab; if the bus is
        // already gone, the grabs are gone with it.
        let proxy = zbus::blocking::Proxy::new(
            &self.conn,
            PORTAL_DEST,
            self.handle.clone(),
            SESSION_IFACE,
        );
        if let Ok(proxy) = proxy {
            let _ = proxy.call_noreply("Close", &());
        }
    }
}

fn portal_proxy(conn: &zbus::blocking::Connection) -> Result<zbus::blocking::Proxy<'_>> {
    zbus::blocking::Proxy::new(conn, PORTAL_DEST, PORTAL_PATH, PORTAL_IFACE)
        .context("portal proxy")
}

/// The wire identity of a registered hotkey: derived from its numeric id so
/// signals map back without a registry lookup.
fn shortcut_id(id: u32) -> String {
    format!("ghk-{id}")
}

fn parse_shortcut_id(id: &str) -> Option<u32> {
    id.strip_prefix("ghk-")?.parse().ok()
}

/// Watch a portal `Request` object: the `Request::Response` object path is
/// deterministic — `/org/freedesktop/portal/desktop/request/<sender>/<token>`
/// with the sender's unique name stripped of `:` and its `.`s turned into `_`s.
fn watch_request(
    conn: &zbus::blocking::Connection,
    token: &str,
) -> Result<MessageIterator> {
    let sender = conn
        .unique_name()
        .ok_or_else(|| anyhow!("connection has no unique name"))?
        .trim_start_matches(':')
        .replace('.', "_");
    let path = OwnedObjectPath::try_from(format!(
        "/org/freedesktop/portal/desktop/request/{sender}/{token}"
    ))?;
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PORTAL_DEST)?
        .path(path)?
        .interface(REQUEST_IFACE)?
        .member("Response")?
        .build();
    MessageIterator::for_match_rule(rule, conn, Some(1)).context("watch portal request")
}

/// Wait for the `Response` of a portal request on a helper thread so the
/// caller can enforce a timeout instead of hanging the main thread while a
/// user reads a confirmation dialog.
fn wait_response(stream: MessageIterator, timeout: Duration) -> Result<(u32, HashMap<String, OwnedValue>)> {
    let (tx, rx) = mpsc::channel::<anyhow::Result<(u32, HashMap<String, OwnedValue>)>>();
    std::thread::spawn(move || {
        for message in stream {
            let reply = message
                .and_then(|m| m.body().deserialize::<(u32, HashMap<String, OwnedValue>)>())
                .map_err(anyhow::Error::from);
            let _ = tx.send(reply);
            break;
        }
    });
    rx.recv_timeout(timeout).map_err(|_| anyhow!("portal request timed out after {timeout:?}"))?
}

/// CreateSession → wait for `Request::Response` → session handle.
fn create_session(conn: &zbus::blocking::Connection) -> Result<OwnedObjectPath> {
    let token = format!("gpui_kit_{}", std::process::id());
    let stream = watch_request(conn, &token)?;

    let mut options: HashMap<&str, Value> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    options.insert("session_handle_token", Value::from(token.as_str()));

    let proxy = portal_proxy(conn)?;
    proxy
        .call_method("CreateSession", &(options))
        .context("CreateSession")?;
    let (response, results) = wait_response(stream, CREATE_TIMEOUT)?;
    if response != 0 {
        anyhow::bail!("portal refused CreateSession (response {response})");
    }
    let handle = results
        .get("session_handle")
        .and_then(|v| <&str>::try_from(v).ok().map(|s| s.to_owned()))
        .ok_or_else(|| anyhow!("portal returned no session_handle"))?;
    Ok(OwnedObjectPath::try_from(handle)?)
}

/// BindShortcuts: one shot per session — everything in the ledger at once.
fn bind_shortcuts(
    conn: &zbus::blocking::Connection,
    session_handle: &OwnedObjectPath,
    bound: &HashMap<u32, String>,
) -> Result<()> {
    let token = format!("gpui_kit_bind_{}", std::process::id());
    let stream = watch_request(conn, &token)?;

    let shortcuts: Vec<(String, HashMap<String, Value>)> = bound
        .iter()
        .map(|(id, trigger)| {
            (
                shortcut_id(*id),
                HashMap::from([
                    ("description".to_owned(), Value::from("gpui-kit global hotkey")),
                    ("preferred_trigger".to_owned(), Value::from(trigger.as_str())),
                ]),
            )
        })
        .collect();

    let mut options: HashMap<&str, Value> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));

    let proxy = portal_proxy(conn)?;
    proxy.call_method("BindShortcuts", &(session_handle, shortcuts, "", options))?;
    let (response, _results) = wait_response(stream, BIND_TIMEOUT)?;
    if response != 0 {
        anyhow::bail!("binding denied by the user (portal response {response})");
    }
    Ok(())
}

/// Start one listener per signal of interest; both die when the session's
/// connection is dropped (the match-rule iterators end with it).
fn spawn_listeners(conn: &zbus::blocking::Connection, handler: PortalEventHandler) {
    for (member, state) in [("Activated", HotKeyState::Pressed), ("Deactivated", HotKeyState::Released)] {
        let rule = match MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(PORTAL_DEST)
            .and_then(|b| b.path(PORTAL_PATH))
            .and_then(|b| b.interface(PORTAL_IFACE))
            .and_then(|b| b.member(member)) {
            Ok(rule) => rule.build(),
            Err(error) => {
                log::warn!("portal listener rule failed: {error}");
                continue;
            }
        };
        let Ok(stream) = MessageIterator::for_match_rule(rule, conn, Some(8)) else {
            continue;
        };
        let handler = handler.clone();
        std::thread::Builder::new()
            .name(format!("gpui-kit-portal-{member}"))
            .spawn(move || {
                for message in stream {
                    let Ok(message) = message else { break };
                    // (session_handle o, shortcut_id s, timestamp t, options a{sv})
                    let Ok((_, shortcut_id, _, _)) = message.body().deserialize::<(
                        OwnedObjectPath,
                        String,
                        u64,
                        HashMap<String, OwnedValue>,
                    )>()
                    else {
                        break;
                    };
                    if let Some(id) = parse_shortcut_id(&shortcut_id) {
                        handler(id, state);
                    }
                }
            })
            .expect("spawn portal listener");
    }
}
