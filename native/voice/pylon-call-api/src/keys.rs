// Key combinations as the settings keep them, and what the global keys and the focused window say
// about them to the model.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// The keys that have a name of their own. The letters `A` to `Z`, the digits `0` to `9`, `F1`
/// to `F24` and the number pad's `num0` to `num9` are the others.
const NAMED_KEYS: &[&str] = &[
    // The number pad's operators. Its Enter is `Enter`.
    "numadd",
    "numsub",
    "nummult",
    "numdiv",
    "numdec",
    // Arrows.
    "Up",
    "Down",
    "Left",
    "Right",
    // Punctuation.
    "`",
    "\\",
    "[",
    "]",
    ",",
    "=",
    "-",
    ".",
    "\"",
    ";",
    "/",
    // Media keys.
    "VolumeUp",
    "VolumeDown",
    "VolumeMute",
    "MediaPlayPause",
    "MediaStop",
    "MediaNextTrack",
    "MediaPreviousTrack",
    // Mouse side buttons and single modifier keys (Windows raw input).
    "XButton1",
    "XButton2",
    "Ctrl",
    "Alt",
    // The rest.
    "Backspace",
    "CapsLock",
    "Delete",
    "End",
    "Enter",
    "Escape",
    "Home",
    "Insert",
    "NumLock",
    "PageDown",
    "PageUp",
    "PrintScreen",
    "ScrollLock",
    "Space",
    "Tab",
];

/// The name of a key a combination may end in.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyName(String);

impl KeyName {
    /// `None` for anything but a key's name, written as it is: case counts.
    pub fn parse(name: &str) -> Option<Self> {
        let numbered = |prefix: &str, from: u8, to: u8| {
            name.strip_prefix(prefix).is_some_and(|digits| {
                digits
                    .parse::<u8>()
                    .is_ok_and(|n| (from..=to).contains(&n) && n.to_string() == digits)
            })
        };
        let letter_or_digit =
            matches!(name.as_bytes(), [byte] if byte.is_ascii_uppercase() || byte.is_ascii_digit());
        (letter_or_digit
            || numbered("F", 1, 24)
            || numbered("num", 0, 9)
            || NAMED_KEYS.contains(&name))
        .then(|| Self(name.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_mouse_button(&self) -> bool {
        matches!(self.0.as_str(), "XButton1" | "XButton2")
    }

    pub fn is_standalone_modifier(&self) -> bool {
        matches!(self.0.as_str(), "Ctrl" | "Alt")
    }
}

/// A key with its modifiers, written "Ctrl+Shift+F9": the modifiers in the order AltGr or Ctrl,
/// Alt, Shift, Meta, then the key's name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub ctrl: bool,
    pub alt: bool,
    pub alt_gr: bool,
    pub shift: bool,
    pub meta: bool,
    pub key: KeyName,
}

impl KeyCombo {
    /// Reads what `Display` writes. The modifiers may come in any order, each at most once.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('+');
        let key = KeyName::parse(parts.next_back()?)?;
        let mut combo = Self {
            ctrl: false,
            alt: false,
            alt_gr: false,
            shift: false,
            meta: false,
            key,
        };
        for part in parts {
            let modifier = match part {
                "AltGr" => &mut combo.alt_gr,
                "Ctrl" => &mut combo.ctrl,
                "Alt" => &mut combo.alt,
                "Shift" => &mut combo.shift,
                "Meta" => &mut combo.meta,
                _ => return None,
            };
            if std::mem::replace(modifier, true) {
                return None;
            }
        }
        if combo.key.is_standalone_modifier()
            && (combo.ctrl || combo.alt || combo.alt_gr || combo.shift || combo.meta)
        {
            return None;
        }
        Some(combo)
    }
}

impl fmt::Display for KeyCombo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (held, name) in [
            (self.alt_gr, "AltGr"),
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
            (self.meta, "Meta"),
        ] {
            if held {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(self.key.as_str())
    }
}

impl Serialize for KeyCombo {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for KeyCombo {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| {
            de::Error::invalid_value(de::Unexpected::Str(&text), &"a key combination")
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeyAction {
    Mute,
    Deafen,
    Talk,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyEvent {
    Pressed(KeyAction),
    Released(KeyAction),
    Captured(KeyCombo),
    Status(KeyAction, KeyStatus),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyStatus {
    Unassigned,
    Global { shown_as: Option<String> },
    Duplicate(KeyAction),
    Refused,
    NoPortal,
    Failed(String),
}
