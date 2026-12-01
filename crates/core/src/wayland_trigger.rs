//! Conversion of [`HotKey`]s to the XDG shortcuts-spec trigger strings the
//! desktop portal understands.
//!
//! The format (see the freedesktop.org shortcuts specification) joins modifier
//! tokens `CTRL` / `ALT` / `SHIFT` / `LOGO` / `NUM` and one xkbcommon key name
//! with `+`, e.g. `CTRL+ALT+Return` or `ALT+LOGO+d`. This module is not
//! platform-gated so the conversion and its tests run on every target; the
//! D-Bus session that consumes the strings lives in `wayland.rs`.

use anyhow::Result;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};

/// Render a hotkey as the portal `preferred_trigger` string.
///
/// Errors on key codes that have no entry in the table below — the portal can
/// only grab keys expressible in the XDG shortcuts format, and registering an
/// unexpressible combination must fail loudly instead of binding nothing.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn trigger_from_hotkey(hotkey: &HotKey) -> Result<String> {
    let mut tokens = Vec::new();
    let mods = hotkey.mods;
    if mods.contains(Modifiers::CONTROL) {
        tokens.push("CTRL");
    }
    if mods.contains(Modifiers::ALT) {
        tokens.push("ALT");
    }
    if mods.contains(Modifiers::SHIFT) {
        tokens.push("SHIFT");
    }
    if mods.contains(Modifiers::META) {
        tokens.push("LOGO");
    }
    // Only the four tokens above are meaningful to portals; anything else
    // (ALT_GRAPH, NUM_LOCK, …) would silently produce a trigger the backend
    // cannot match.
    if mods - Modifiers::CONTROL - Modifiers::ALT - Modifiers::SHIFT - Modifiers::META
        != Modifiers::empty()
    {
        anyhow::bail!(
            "unsupported modifiers for a Wayland portal trigger: {mods:?} ({hotkey})"
        );
    }
    tokens.push(keysym_name(hotkey.key)?);
    Ok(tokens.join("+"))
}

/// Map a `keyboard-types` key code to its xkbcommon keysym name (the
/// `XKB_KEY_` prefix stripped, per the shortcuts specification).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn keysym_name(code: Code) -> Result<&'static str> {
    let name = match code {
        Code::KeyA => "a",
        Code::KeyB => "b",
        Code::KeyC => "c",
        Code::KeyD => "d",
        Code::KeyE => "e",
        Code::KeyF => "f",
        Code::KeyG => "g",
        Code::KeyH => "h",
        Code::KeyI => "i",
        Code::KeyJ => "j",
        Code::KeyK => "k",
        Code::KeyL => "l",
        Code::KeyM => "m",
        Code::KeyN => "n",
        Code::KeyO => "o",
        Code::KeyP => "p",
        Code::KeyQ => "q",
        Code::KeyR => "r",
        Code::KeyS => "s",
        Code::KeyT => "t",
        Code::KeyU => "u",
        Code::KeyV => "v",
        Code::KeyW => "w",
        Code::KeyX => "x",
        Code::KeyY => "y",
        Code::KeyZ => "z",
        Code::Digit0 => "0",
        Code::Digit1 => "1",
        Code::Digit2 => "2",
        Code::Digit3 => "3",
        Code::Digit4 => "4",
        Code::Digit5 => "5",
        Code::Digit6 => "6",
        Code::Digit7 => "7",
        Code::Digit8 => "8",
        Code::Digit9 => "9",
        Code::F1 => "F1",
        Code::F2 => "F2",
        Code::F3 => "F3",
        Code::F4 => "F4",
        Code::F5 => "F5",
        Code::F6 => "F6",
        Code::F7 => "F7",
        Code::F8 => "F8",
        Code::F9 => "F9",
        Code::F10 => "F10",
        Code::F11 => "F11",
        Code::F12 => "F12",
        Code::Enter => "Return",
        Code::Backspace => "BackSpace",
        Code::Delete => "Delete",
        Code::Escape => "Escape",
        Code::Space => "space",
        Code::Tab => "Tab",
        Code::ArrowLeft => "Left",
        Code::ArrowUp => "Up",
        Code::ArrowRight => "Right",
        Code::ArrowDown => "Down",
        Code::Home => "Home",
        Code::End => "End",
        Code::PageUp => "Page_Up",
        Code::PageDown => "Page_Down",
        Code::Insert => "Insert",
        Code::CapsLock => "Caps_Lock",
        Code::Minus => "minus",
        Code::Equal => "equal",
        Code::BracketLeft => "bracketleft",
        Code::BracketRight => "bracketright",
        Code::Semicolon => "semicolon",
        Code::Quote => "apostrophe",
        Code::Backquote => "grave",
        Code::Backslash => "backslash",
        Code::Comma => "comma",
        Code::Period => "period",
        Code::Slash => "slash",
        other => anyhow::bail!(
            "key {other:?} has no xkbcommon mapping; this combination cannot \
             be bound through the Wayland portal"
        ),
    };
    Ok(name)
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    fn hotkey(spec: &str) -> HotKey {
        HotKey::from_str(spec).unwrap()
    }

    #[test]
    fn letters_digits_and_modifiers_use_uppercase_tokens() {
        assert_eq!(trigger_from_hotkey(&hotkey("control+alt+KeyT")).unwrap(), "CTRL+ALT+t");
        assert_eq!(trigger_from_hotkey(&hotkey("meta+KeyL")).unwrap(), "LOGO+l");
        assert_eq!(
            trigger_from_hotkey(&hotkey("shift+control+KeyS")).unwrap(),
            "CTRL+SHIFT+s"
        );
        assert_eq!(trigger_from_hotkey(&hotkey("alt+Digit1")).unwrap(), "ALT+1");
    }

    #[test]
    fn named_keys_map_to_xkbcommon_names() {
        assert_eq!(trigger_from_hotkey(&hotkey("control+Enter")).unwrap(), "CTRL+Return");
        assert_eq!(trigger_from_hotkey(&hotkey("F5")).unwrap(), "F5");
        assert_eq!(trigger_from_hotkey(&hotkey("ArrowLeft")).unwrap(), "Left");
        assert_eq!(trigger_from_hotkey(&hotkey("control+PageUp")).unwrap(), "CTRL+Page_Up");
    }

    #[test]
    fn unsupported_keys_and_modifiers_are_rejected() {
        let error = trigger_from_hotkey(&hotkey("MediaPlay")).unwrap_err();
        assert!(error.to_string().contains("no xkbcommon mapping"));

        let error = trigger_from_hotkey(&HotKey::new(Some(Modifiers::ALT_GRAPH), Code::KeyQ))
            .unwrap_err();
        assert!(error.to_string().contains("unsupported modifiers"));
    }
}
