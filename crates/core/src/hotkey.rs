//! The public [`HotKey`] type: a system-wide global-shortcut description,
//! independent of any UI framework.
//!
//! [`HotKey`] describes a shortcut grabbed by the OS before any window ever
//! sees it. It converts to the `global-hotkey` crate's `HotKey` on
//! registration (see [`HotKey::to_global_hotkey`]). Host adapters translate
//! their framework's keystroke type into [`HotKeyModifiers`] plus a key name.
//!
//! Build one with [`HotKey::from_str`] (e.g. `"ctrl+shift+space"`) or the
//! [`hotkey!`] macro.

use std::str::FromStr;

/// Modifier keys for a global shortcut, independent of any UI framework.
///
/// `platform` is the Command key on macOS and the Super/Win key elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct HotKeyModifiers {
    control: bool,
    alt: bool,
    shift: bool,
    platform: bool,
}

impl HotKeyModifiers {
    /// No modifiers held.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the control modifier is held.
    pub fn has_control(&self) -> bool {
        self.control
    }

    /// Whether the alt (option) modifier is held.
    pub fn has_alt(&self) -> bool {
        self.alt
    }

    /// Whether the shift modifier is held.
    pub fn has_shift(&self) -> bool {
        self.shift
    }

    /// Whether the platform modifier (Command on macOS, Super elsewhere) is
    /// held.
    pub fn has_platform(&self) -> bool {
        self.platform
    }

    /// Set the control modifier.
    pub fn control(&mut self, held: bool) {
        self.control = held;
    }

    /// Set the alt (option) modifier.
    pub fn alt(&mut self, held: bool) {
        self.alt = held;
    }

    /// Set the shift modifier.
    pub fn shift(&mut self, held: bool) {
        self.shift = held;
    }

    /// Set the platform modifier.
    pub fn platform(&mut self, held: bool) {
        self.platform = held;
    }
}

/// A global keyboard shortcut, independent of any UI framework's keystroke.
///
/// `modifiers` uses [`HotKeyModifiers`] (where `platform` is Command on macOS
/// and the Super/Win key elsewhere). `key` is the key name (`"a"`, `"f1"`,
/// `"space"`, `"left"`, …).
///
/// Build one with [`HotKey::from_str`] (e.g. `"ctrl+shift+space"`) or the
/// [`hotkey!`] macro.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HotKey {
    modifiers: HotKeyModifiers,
    key: String,
}

impl HotKey {
    /// Build a hotkey from its modifiers and key.
    pub fn from_parts(modifiers: HotKeyModifiers, key: impl Into<String>) -> Self {
        Self {
            modifiers,
            key: key.into(),
        }
    }

    /// The modifier keys.
    pub fn modifiers(&self) -> HotKeyModifiers {
        self.modifiers
    }

    /// The (non-modifier) key, in framework-native key naming.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Whether any modifier is held.
    pub fn has_modifiers(&self) -> bool {
        self.modifiers.has_control()
            || self.modifiers.has_alt()
            || self.modifiers.has_shift()
            || self.modifiers.has_platform()
    }

    /// Whether this hotkey is a bare key with no modifiers.
    pub fn is_key_only(&self) -> bool {
        !self.has_modifiers()
    }

    /// Format as a lowercase accelerator for config files and comparisons.
    pub fn to_lowercase_string(&self) -> String {
        self.to_string().to_lowercase()
    }

    /// Parse a shortcut accelerator such as `"ctrl+shift+space"` or
    /// `"cmdorctrl+g"`. Modifiers must precede the single main key.
    ///
    /// Supported modifier tokens: `control`/`ctrl`, `alt`/`option`, `shift`,
    /// explicit platform (`platform`/`meta`/`cmd`/`command`/`super`/`win`) and
    /// the cross-platform alias (`cmdorctrl`/`commandorcontrol` and siblings).
    /// The alias lands on the platform modifier on macOS and on control
    /// elsewhere, matching the underlying shortcut convention.
    pub fn from_str(s: &str) -> anyhow::Result<Self> {
        let mut modifiers = HotKeyModifiers::new();
        let mut key: Option<String> = None;

        for raw in s.split('+') {
            let token = raw.trim();
            if token.is_empty() {
                continue;
            }
            if key.is_some() {
                anyhow::bail!(
                    "invalid hotkey {s:?}: modifiers must come before the single main key"
                );
            }
            match token.to_ascii_lowercase().as_str() {
                "control" | "ctrl" => modifiers.control(true),
                "alt" | "option" => modifiers.alt(true),
                "shift" => modifiers.shift(true),
                "platform" | "meta" | "cmd" | "command" | "super" | "win" | "windows" => {
                    modifiers.platform(true)
                }
                "cmdorctrl" | "commandorcontrol" | "commandorctrl" | "cmdorcontrol" => {
                    if cfg!(target_os = "macos") {
                        modifiers.platform(true);
                    } else {
                        modifiers.control(true);
                    }
                }
                other => key = Some(other.to_string()),
            }
        }

        let key = key.ok_or_else(|| anyhow::anyhow!("invalid hotkey {s:?}: missing main key"))?;
        Ok(HotKey {
            modifiers,
            key,
        })
    }

    /// Convert this hotkey into the `global-hotkey` crate's `HotKey`.
    ///
    /// Modifiers are built directly; the key table itself is reused by
    /// parsing the single key through the underlying parser, so `KeyA` /
    /// `ArrowLeft` / `Space` / `F1` aliases keep working without duplicating
    /// the table here.
    pub fn to_global_hotkey(&self) -> anyhow::Result<global_hotkey::hotkey::HotKey> {
        use global_hotkey::hotkey::Modifiers;

        let mut mods = Modifiers::empty();
        if self.modifiers.has_shift() {
            mods.insert(Modifiers::SHIFT);
        }
        if self.modifiers.has_control() {
            mods.insert(Modifiers::CONTROL);
        }
        if self.modifiers.has_alt() {
            mods.insert(Modifiers::ALT);
        }
        if self.modifiers.has_platform() {
            mods.insert(Modifiers::META);
        }
        let probe = global_hotkey::hotkey::HotKey::from_str(&self.key)
            .map_err(|e| anyhow::anyhow!("invalid hotkey {:?}: {e}", self.key))?;
        Ok(global_hotkey::hotkey::HotKey::new(Some(mods), probe.key))
    }
}

impl FromStr for HotKey {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        HotKey::from_str(s)
    }
}

impl std::fmt::Display for HotKey {
    /// Render an accelerator string suitable for a menu, e.g. `"Ctrl+Shift+Space"`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut wrote = false;
        if self.modifiers.has_control() {
            write!(f, "Ctrl")?;
            wrote = true;
        }
        if self.modifiers.has_alt() {
            if wrote {
                write!(f, "+")?;
            }
            write!(f, "Alt")?;
            wrote = true;
        }
        if self.modifiers.has_shift() {
            if wrote {
                write!(f, "+")?;
            }
            write!(f, "Shift")?;
            wrote = true;
        }
        if self.modifiers.has_platform() {
            if wrote {
                write!(f, "+")?;
            }
            if cfg!(target_os = "macos") {
                write!(f, "Cmd")?;
            } else {
                write!(f, "Super")?;
            }
            wrote = true;
        }
        if wrote {
            write!(f, "+")?;
        }
        write!(f, "{}", self.key)
    }
}

/// Construct a [`HotKey`] from modifier flags and a key literal.
///
/// ```ignore
/// use global_hotkey_core::hotkey;
/// let h = hotkey!(control | alt => "g");
/// ```
///
/// Modifier identifiers are the lower-case [`HotKeyModifiers`] setters
/// (`control`, `alt`, `shift`, `platform`); the key is a string literal.
#[macro_export]
macro_rules! hotkey {
    ($($modifier:ident)|+ => $key:literal) => {{
        let mut __modifiers = $crate::hotkey::HotKeyModifiers::new();
        $(__modifiers.$modifier(true);)+
        $crate::hotkey::HotKey::from_parts(__modifiers, $key)
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_modifiers_before_key() {
        let hotkey = HotKey::from_str("ctrl+alt+g").unwrap();
        assert!(hotkey.modifiers().has_control());
        assert!(hotkey.modifiers().has_alt());
        assert!(!hotkey.modifiers().has_shift());
        assert_eq!(hotkey.key(), "g");
    }

    #[test]
    fn parse_rejects_missing_key() {
        assert!(HotKey::from_str("ctrl+shift").is_err());
    }

    #[test]
    fn parse_rejects_key_before_modifiers() {
        assert!(HotKey::from_str("g+ctrl").is_err());
    }

    #[test]
    fn display_renders_menu_accelerator() {
        let hotkey = HotKey::from_str("ctrl+shift+space").unwrap();
        assert_eq!(hotkey.to_string(), "Ctrl+Shift+space");
    }

    #[test]
    fn display_renders_platform_per_os() {
        let hotkey = HotKey::from_str("platform+g").unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(hotkey.to_string(), "Cmd+g");
        } else {
            assert_eq!(hotkey.to_string(), "Super+g");
        }
    }

    #[test]
    fn parse_cmdorctrl_lands_per_os() {
        let hotkey = HotKey::from_str("cmdorctrl+g").unwrap();
        if cfg!(target_os = "macos") {
            assert!(hotkey.modifiers().has_platform());
            assert!(!hotkey.modifiers().has_control());
        } else {
            assert!(hotkey.modifiers().has_control());
            assert!(!hotkey.modifiers().has_platform());
        }
    }

    #[test]
    fn macro_builds_hotkey() {
        let hotkey = hotkey!(control | alt => "g");
        assert!(hotkey.modifiers().has_control());
        assert!(hotkey.modifiers().has_alt());
        assert_eq!(hotkey.key(), "g");
    }

    #[test]
    fn round_trip_through_global_hotkey() {
        let hotkey = HotKey::from_str("ctrl+alt+g").unwrap();
        let global = hotkey.to_global_hotkey().unwrap();
        assert_eq!(global, global_hotkey::hotkey::HotKey::from_str("control+alt+KeyG").unwrap());
    }

    #[test]
    fn round_trip_keeps_named_keys() {
        let hotkey = HotKey::from_str("ctrl+space").unwrap();
        let global = hotkey.to_global_hotkey().unwrap();
        assert_eq!(global, global_hotkey::hotkey::HotKey::from_str("control+Space").unwrap());
    }

    #[test]
    fn key_only_reports_no_modifiers() {
        let hotkey = HotKey::from_str("f1").unwrap();
        assert!(hotkey.is_key_only());
        assert!(!hotkey.has_modifiers());
    }

    #[test]
    fn modified_reports_has_modifiers() {
        let hotkey = HotKey::from_str("ctrl+g").unwrap();
        assert!(hotkey.has_modifiers());
        assert!(!hotkey.is_key_only());
    }

    #[test]
    fn lowercase_string_matches_display_lowercased() {
        let hotkey = HotKey::from_str("ctrl+shift+space").unwrap();
        assert_eq!(hotkey.to_lowercase_string(), hotkey.to_string().to_lowercase());
    }
}
