//! What a person does to a page. In CSS pixels from the page's upper left corner, and in no
//! toolkit's terms.

use serde::{Deserialize, Serialize};

/// The keys held down beside whatever happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    /// The Windows or Super key.
    pub meta: bool,
}

/// What points, as the page's `pointerType` has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PointerKind {
    Mouse,
    Pen,
    /// A finger; `id` tells several apart.
    Touch {
        id: i32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Button {
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

/// The buttons held after what happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Buttons {
    pub left: bool,
    pub middle: bool,
    pub right: bool,
    pub back: bool,
    pub forward: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PointerAction {
    /// `clicks` is 1 for a click, 2 for the second of a double click. A touch has no button; it is
    /// sent as the left one.
    Down {
        button: Button,
        clicks: u8,
    },
    Up {
        button: Button,
        clicks: u8,
    },
    /// Also outside the page while a button is held, so that a drag goes on.
    Move,
    /// Out of the page.
    Leave,
    /// The system took the pointer away in the middle of something.
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pointer {
    pub kind: PointerKind,
    pub action: PointerAction,
    pub x: f32,
    pub y: f32,
    pub buttons: Buttons,
    pub modifiers: Modifiers,
    /// 0 to 1, of a pen or a touch. None for what cannot tell.
    pub pressure: Option<f32>,
}

/// How far a wheel or a touchpad scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ScrollDelta {
    /// Notches of a wheel.
    Lines { x: f32, y: f32 },
    /// CSS pixels, of a touchpad or a smooth wheel.
    Pixels { x: f32, y: f32 },
}

/// Positive is what a wheel turned away from the user, or to the left, gives: what is above, or to
/// the left, comes into view.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Wheel {
    pub x: f32,
    pub y: f32,
    pub delta: ScrollDelta,
    pub buttons: Buttons,
    pub modifiers: Modifiers,
}

/// Which key: what it means, not where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyName {
    /// A key with a character on it, by that character with no modifier held.
    Character(char),
    Enter,
    Tab,
    Space,
    Backspace,
    Delete,
    Insert,
    Escape,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    Home,
    End,
    PageUp,
    PageDown,
    Shift,
    Control,
    Alt,
    Meta,
    CapsLock,
    ContextMenu,
    /// F1 to F24.
    F(u8),
}

impl KeyName {
    /// From the name interface toolkits give a key: `a`, `enter`, `left`, `f5`, in any case. None
    /// for a name that means nothing to a page.
    pub fn named(name: &str) -> Option<Self> {
        let mut characters = name.chars();
        if let (Some(character), None) = (characters.next(), characters.next()) {
            return Some(match character {
                ' ' => Self::Space,
                '\n' | '\r' => Self::Enter,
                '\t' => Self::Tab,
                character if character.is_control() => return None,
                character => Self::Character(character),
            });
        }
        let name = name.to_ascii_lowercase();
        Some(match name.as_str() {
            "enter" | "return" => Self::Enter,
            "tab" => Self::Tab,
            "space" => Self::Space,
            "backspace" => Self::Backspace,
            "delete" => Self::Delete,
            "insert" => Self::Insert,
            "escape" | "esc" => Self::Escape,
            "left" | "arrowleft" => Self::ArrowLeft,
            "right" | "arrowright" => Self::ArrowRight,
            "up" | "arrowup" => Self::ArrowUp,
            "down" | "arrowdown" => Self::ArrowDown,
            "home" => Self::Home,
            "end" => Self::End,
            "pageup" => Self::PageUp,
            "pagedown" => Self::PageDown,
            "shift" => Self::Shift,
            "control" | "ctrl" => Self::Control,
            "alt" => Self::Alt,
            "meta" | "platform" | "super" | "win" => Self::Meta,
            "capslock" => Self::CapsLock,
            "menu" | "contextmenu" => Self::ContextMenu,
            name => {
                let number = name.strip_prefix('f')?.parse().ok()?;
                (1..=24).contains(&number).then_some(Self::F(number))?
            }
        })
    }
}

/// A key going down or up. What it types goes with it as `text`, so a page hears `keydown`, then
/// the text, as from a keyboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    pub name: KeyName,
    pub down: bool,
    /// Held down long enough to come again.
    pub repeat: bool,
    pub modifiers: Modifiers,
    /// What it types, as the keyboard's layout and the modifiers make it. None for a key that types
    /// nothing, one held with Control or Alt, and one an input method has taken. On the way up it types
    /// nothing, and tells the page only which character it was.
    pub text: Option<String>,
}

/// An input method at work on text that is not in the field yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Composition {
    /// The text as it is now, underlined in the page, and the part of it that is selected (or the
    /// caret, with both the same) in UTF-16 units.
    Set { text: String, selected: (u32, u32) },
    /// The text as it stands goes into the field.
    Finish,
    /// The text goes away.
    Cancel,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_known_by_the_names_toolkits_give_them() {
        for (name, key) in [
            ("a", KeyName::Character('a')),
            ("\u{e9}", KeyName::Character('\u{e9}')),
            (" ", KeyName::Space),
            ("space", KeyName::Space),
            ("Enter", KeyName::Enter),
            ("left", KeyName::ArrowLeft),
            ("ArrowLeft", KeyName::ArrowLeft),
            ("f", KeyName::Character('f')),
            ("f12", KeyName::F(12)),
        ] {
            assert_eq!(KeyName::named(name), Some(key), "{name}");
        }
        for name in ["", "f0", "f25", "fn", "\u{1b}", "volumeup"] {
            assert_eq!(KeyName::named(name), None, "{name}");
        }
    }
}
