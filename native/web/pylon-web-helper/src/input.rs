//! What a person does, in the engine's terms.
//!
//! A key is given by what it means. Where it is on the keyboard is not known, so `event.code` is
//! that of the key with this character on a United States keyboard, and none for a character that
//! has no key there.

use cef::*;
use pylon_web_ipc::{
    Button, Buttons, Key, KeyName, Modifiers, Pointer, PointerAction, PointerKind, ScrollDelta,
    Wheel,
};

const SHIFT: u32 = 1 << 1;
const CONTROL: u32 = 1 << 2;
const ALT: u32 = 1 << 3;
const LEFT: u32 = 1 << 4;
const MIDDLE: u32 = 1 << 5;
const RIGHT: u32 = 1 << 6;
const META: u32 = 1 << 7;
const ALT_GRAPH: u32 = 1 << 12;
const REPEAT: u32 = 1 << 13;
const BACK: u32 = 1 << 16;
const FORWARD: u32 = 1 << 17;

/// How far one notch of a wheel scrolls, in CSS pixels, and what counts as a notch of a touchpad.
const NOTCH: f32 = 100.0;
/// The number the engine gives the one mouse.
const MOUSE: i32 = i32::MAX;
const PEN: i32 = 1;

fn modifiers(held: Modifiers) -> u32 {
    [
        (held.shift, SHIFT),
        (held.control, CONTROL),
        (held.alt, ALT),
        (held.meta, META),
    ]
    .into_iter()
    .map(|(held, flag)| if held { flag } else { 0 })
    .sum()
}

fn buttons(held: Buttons) -> u32 {
    [
        (held.left, LEFT),
        (held.middle, MIDDLE),
        (held.right, RIGHT),
        (held.back, BACK),
        (held.forward, FORWARD),
    ]
    .into_iter()
    .map(|(held, flag)| if held { flag } else { 0 })
    .sum()
}

fn button(button: Button) -> MouseButtonType {
    match button {
        Button::Left => MouseButtonType::LEFT,
        Button::Middle => MouseButtonType::MIDDLE,
        Button::Right => MouseButtonType::RIGHT,
        Button::Back => MouseButtonType::BACK,
        Button::Forward => MouseButtonType::FORWARD,
    }
}

/// One of the buttons held.
fn one_of(held: Buttons) -> MouseButtonType {
    let one = [
        (held.left, Button::Left),
        (held.middle, Button::Middle),
        (held.right, Button::Right),
        (held.back, Button::Back),
        (held.forward, Button::Forward),
    ];
    let one = one.into_iter().find(|(held, _)| *held);
    one.map_or(MouseButtonType::NONE, |(_, one)| button(one))
}

/// What is no number would be refused, or worse.
fn number(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

pub fn pointer(host: &BrowserHost, pointer: &Pointer) {
    if let PointerKind::Touch { id } = pointer.kind {
        return touch(host, pointer, id);
    }
    if pointer.action == PointerAction::Cancel {
        return host.send_capture_lost_event();
    }
    let pen = pointer.kind == PointerKind::Pen;
    let (type_, button, click_count) = match pointer.action {
        PointerAction::Down { button: b, clicks } => (MouseInputEventType::DOWN, button(b), clicks),
        PointerAction::Up { button: b, clicks } => (MouseInputEventType::UP, button(b), clicks),
        PointerAction::Leave => (MouseInputEventType::LEAVE, MouseButtonType::NONE, 0),
        _ => (MouseInputEventType::MOVE, one_of(pointer.buttons), 0),
    };
    let (x, y) = (number(pointer.x), number(pointer.y));
    host.send_mouse_event(Some(&MouseInputEvent {
        type_,
        modifiers: modifiers(pointer.modifiers) | buttons(pointer.buttons),
        x,
        y,
        screen_x: x,
        screen_y: y,
        button,
        click_count: click_count.into(),
        pointer_type: if pen {
            PointerType::PEN
        } else {
            PointerType::MOUSE
        },
        pointer_id: if pen { PEN } else { MOUSE },
        pressure: pressure(pointer).unwrap_or(f32::NAN),
        device_id: -1,
        ..Default::default()
    }));
}

fn pressure(pointer: &Pointer) -> Option<f32> {
    let pressure = pointer.pressure.filter(|p| p.is_finite())?;
    Some(pressure.clamp(0.0, 1.0))
}

fn touch(host: &BrowserHost, pointer: &Pointer, id: i32) {
    let type_ = match pointer.action {
        PointerAction::Down { .. } => TouchEventType::PRESSED,
        PointerAction::Up { .. } => TouchEventType::RELEASED,
        PointerAction::Move => TouchEventType::MOVED,
        PointerAction::Leave | PointerAction::Cancel => TouchEventType::CANCELLED,
    };
    host.send_touch_event(Some(&TouchEvent {
        id,
        x: number(pointer.x),
        y: number(pointer.y),
        pressure: pressure(pointer).unwrap_or(0.0),
        type_,
        modifiers: modifiers(pointer.modifiers),
        pointer_type: PointerType::TOUCH,
        ..Default::default()
    }));
}

pub fn wheel(host: &BrowserHost, wheel: &Wheel) {
    let (x, y, units) = match wheel.delta {
        ScrollDelta::Lines { x, y } => (x * NOTCH, y * NOTCH, GestureScrollUnits::PIXEL),
        ScrollDelta::Pixels { x, y } => (x, y, GestureScrollUnits::PRECISE_PIXEL),
    };
    let (x, y) = (number(x), number(y));
    let (at_x, at_y) = (number(wheel.x), number(wheel.y));
    host.send_wheel_event(Some(&WheelInputEvent {
        modifiers: modifiers(wheel.modifiers) | buttons(wheel.buttons),
        x: at_x,
        y: at_y,
        screen_x: at_x,
        screen_y: at_y,
        delta_x: x,
        delta_y: y,
        wheel_ticks_x: x / NOTCH,
        wheel_ticks_y: y / NOTCH,
        delta_units: units,
        ..Default::default()
    }));
}

/// Which key it is to a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Codes {
    /// `event.code`: where the key is.
    place: u32,
    /// `event.key`: what it means.
    meaning: u32,
    /// `event.keyCode`.
    windows: i32,
}

/// `event.key` for a character.
fn character(c: char) -> u32 {
    1 << 22 | c as u32
}

/// The key that has the character on a United States keyboard: its place and its number.
fn us_key(c: char) -> Option<(u32, i32)> {
    const PAGE: u32 = 0x7_0000;
    let c = c.to_ascii_lowercase();
    Some(match c {
        'a'..='z' => {
            let nth = c as u32 - 'a' as u32;
            (PAGE + 0x04 + nth, 0x41 + nth as i32)
        }
        '1'..='9' => {
            let nth = c as u32 - '1' as u32;
            (PAGE + 0x1e + nth, 0x31 + nth as i32)
        }
        '0' => (PAGE + 0x27, 0x30),
        '-' => (PAGE + 0x2d, 189),
        '=' => (PAGE + 0x2e, 187),
        '[' => (PAGE + 0x2f, 219),
        ']' => (PAGE + 0x30, 221),
        '\\' => (PAGE + 0x31, 220),
        ';' => (PAGE + 0x33, 186),
        '\'' => (PAGE + 0x34, 222),
        '`' => (PAGE + 0x35, 192),
        ',' => (PAGE + 0x36, 188),
        '.' => (PAGE + 0x37, 190),
        '/' => (PAGE + 0x38, 191),
        _ => return None,
    })
}

fn codes(key: &Key) -> Codes {
    const PAGE: u32 = 0x7_0000;
    const NAMED: u32 = 1 << 21;
    let control = |c: u32| 1 << 22 | c;
    let (place, meaning, windows) = match key.name {
        KeyName::Character(c) => {
            let mut typed = key.text.iter().flat_map(|text| text.chars());
            let meaning = match (typed.next(), typed.next()) {
                (Some(one), None) => one,
                _ if key.modifiers.shift => c.to_uppercase().next().unwrap_or(c),
                _ => c,
            };
            let (place, windows) = us_key(c).unwrap_or((0, 0));
            (place, character(meaning), windows)
        }
        KeyName::Enter => (PAGE + 0x28, control(13), 13),
        KeyName::Escape => (PAGE + 0x29, control(27), 27),
        KeyName::Backspace => (PAGE + 0x2a, control(8), 8),
        KeyName::Tab => (PAGE + 0x2b, control(9), 9),
        KeyName::Space => (PAGE + 0x2c, character(' '), 32),
        KeyName::Delete => (PAGE + 0x4c, control(127), 46),
        KeyName::CapsLock => (PAGE + 0x39, NAMED | 0x104, 20),
        KeyName::Insert => (PAGE + 0x49, NAMED | 0x407, 45),
        KeyName::Home => (PAGE + 0x4a, NAMED | 0x306, 36),
        KeyName::PageUp => (PAGE + 0x4b, NAMED | 0x308, 33),
        KeyName::End => (PAGE + 0x4d, NAMED | 0x305, 35),
        KeyName::PageDown => (PAGE + 0x4e, NAMED | 0x307, 34),
        KeyName::ArrowRight => (PAGE + 0x4f, NAMED | 0x303, 39),
        KeyName::ArrowLeft => (PAGE + 0x50, NAMED | 0x302, 37),
        KeyName::ArrowDown => (PAGE + 0x51, NAMED | 0x301, 40),
        KeyName::ArrowUp => (PAGE + 0x52, NAMED | 0x304, 38),
        KeyName::ContextMenu => (PAGE + 0x65, NAMED | 0x505, 93),
        KeyName::Control => (PAGE + 0xe0, NAMED | 0x105, 17),
        KeyName::Shift => (PAGE + 0xe1, NAMED | 0x10d, 16),
        KeyName::Alt => (PAGE + 0xe2, NAMED | 0x102, 18),
        KeyName::Meta => (PAGE + 0xe3, NAMED | 0x109, 91),
        KeyName::F(number) => {
            let nth = u32::from(number.clamp(1, 24)) - 1;
            let place = if nth < 12 {
                0x3a + nth
            } else {
                0x68 + nth - 12
            };
            (PAGE + place, NAMED | (0x801 + nth), 112 + nth as i32)
        }
    };
    Codes {
        place,
        meaning,
        windows,
    }
}

/// What a key types: its own text, and what Enter does in a field.
fn typed(key: &Key) -> Option<&str> {
    let held = key.modifiers;
    match &key.text {
        // A line's end is a carriage return to a page.
        Some(text) if text == "\n" || text == "\r\n" => Some("\r"),
        Some(text) if !text.is_empty() && !text.chars().any(|c| c.is_control() && c != '\r') => {
            Some(text)
        }
        _ if key.name == KeyName::Enter && !held.control && !held.alt && !held.meta => Some("\r"),
        _ => None,
    }
}

pub fn key(host: &BrowserHost, key: &Key) {
    let codes = codes(key);
    let text = typed(key).filter(|_| key.down);
    let mut flags = modifiers(key.modifiers);
    // Control and Alt together with a character are the AltGr key, on Windows.
    if text.is_some() && flags & (CONTROL | ALT) == CONTROL | ALT {
        flags = flags & !(CONTROL | ALT) | ALT_GRAPH;
    }
    if key.repeat {
        flags |= REPEAT;
    }
    let event = |type_, text: [u16; 4]| KeyboardInputEvent {
        type_,
        modifiers: flags,
        dom_code: codes.place,
        dom_key: codes.meaning,
        windows_key_code: codes.windows,
        text,
        unmodified_text: text,
        ..Default::default()
    };
    if !key.down {
        return host.send_keyboard_event(Some(&event(KeyEventType::KEYUP, [0; 4])));
    }
    host.send_keyboard_event(Some(&event(KeyEventType::RAWKEYDOWN, [0; 4])));
    for c in text.into_iter().flat_map(str::chars) {
        let mut units = [0; 4];
        c.encode_utf16(&mut units);
        host.send_keyboard_event(Some(&event(KeyEventType::CHAR, units)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressed(name: KeyName, text: Option<&str>, modifiers: Modifiers) -> Key {
        Key {
            name,
            down: true,
            repeat: false,
            modifiers,
            text: text.map(Into::into),
        }
    }

    const NONE: Modifiers = Modifiers {
        shift: false,
        control: false,
        alt: false,
        meta: false,
    };

    /// Against the engine's own names, whose values the arithmetic above stands for.
    #[test]
    fn keys_have_the_engines_numbers() {
        use sys::{cef_dom_code_t as code, cef_dom_key_t as key};
        for (name, place, meaning, windows) in [
            (
                KeyName::Enter,
                code::CEF_DOM_CODE_ENTER,
                key::CEF_DOM_KEY_ENTER,
                13,
            ),
            (
                KeyName::Escape,
                code::CEF_DOM_CODE_ESCAPE,
                key::CEF_DOM_KEY_ESCAPE,
                27,
            ),
            (
                KeyName::Tab,
                code::CEF_DOM_CODE_TAB,
                key::CEF_DOM_KEY_TAB,
                9,
            ),
            (
                KeyName::Backspace,
                code::CEF_DOM_CODE_BACKSPACE,
                key::CEF_DOM_KEY_BACKSPACE,
                8,
            ),
            (
                KeyName::Delete,
                code::CEF_DOM_CODE_DEL,
                key::CEF_DOM_KEY_DEL,
                46,
            ),
            (
                KeyName::Insert,
                code::CEF_DOM_CODE_INSERT,
                key::CEF_DOM_KEY_INSERT,
                45,
            ),
            (
                KeyName::CapsLock,
                code::CEF_DOM_CODE_CAPS_LOCK,
                key::CEF_DOM_KEY_CAPS_LOCK,
                20,
            ),
            (
                KeyName::Home,
                code::CEF_DOM_CODE_HOME,
                key::CEF_DOM_KEY_HOME,
                36,
            ),
            (
                KeyName::End,
                code::CEF_DOM_CODE_END,
                key::CEF_DOM_KEY_END,
                35,
            ),
            (
                KeyName::PageUp,
                code::CEF_DOM_CODE_PAGE_UP,
                key::CEF_DOM_KEY_PAGE_UP,
                33,
            ),
            (
                KeyName::PageDown,
                code::CEF_DOM_CODE_PAGE_DOWN,
                key::CEF_DOM_KEY_PAGE_DOWN,
                34,
            ),
            (
                KeyName::ArrowLeft,
                code::CEF_DOM_CODE_ARROW_LEFT,
                key::CEF_DOM_KEY_ARROW_LEFT,
                37,
            ),
            (
                KeyName::ArrowUp,
                code::CEF_DOM_CODE_ARROW_UP,
                key::CEF_DOM_KEY_ARROW_UP,
                38,
            ),
            (
                KeyName::ArrowRight,
                code::CEF_DOM_CODE_ARROW_RIGHT,
                key::CEF_DOM_KEY_ARROW_RIGHT,
                39,
            ),
            (
                KeyName::ArrowDown,
                code::CEF_DOM_CODE_ARROW_DOWN,
                key::CEF_DOM_KEY_ARROW_DOWN,
                40,
            ),
            (
                KeyName::ContextMenu,
                code::CEF_DOM_CODE_CONTEXT_MENU,
                key::CEF_DOM_KEY_CONTEXT_MENU,
                93,
            ),
            (
                KeyName::Control,
                code::CEF_DOM_CODE_CONTROL_LEFT,
                key::CEF_DOM_KEY_CONTROL,
                17,
            ),
            (
                KeyName::Shift,
                code::CEF_DOM_CODE_SHIFT_LEFT,
                key::CEF_DOM_KEY_SHIFT,
                16,
            ),
            (
                KeyName::Alt,
                code::CEF_DOM_CODE_ALT_LEFT,
                key::CEF_DOM_KEY_ALT,
                18,
            ),
            (
                KeyName::Meta,
                code::CEF_DOM_CODE_META_LEFT,
                key::CEF_DOM_KEY_META,
                91,
            ),
            (
                KeyName::F(1),
                code::CEF_DOM_CODE_F1,
                key::CEF_DOM_KEY_F1,
                112,
            ),
            (
                KeyName::F(12),
                code::CEF_DOM_CODE_F12,
                key::CEF_DOM_KEY_F12,
                123,
            ),
            (
                KeyName::F(13),
                code::CEF_DOM_CODE_F13,
                key::CEF_DOM_KEY_F13,
                124,
            ),
            (
                KeyName::F(24),
                code::CEF_DOM_CODE_F24,
                key::CEF_DOM_KEY_F24,
                135,
            ),
        ] {
            let expected = Codes {
                place: place as u32,
                meaning: meaning as u32,
                windows,
            };
            assert_eq!(codes(&pressed(name, None, NONE)), expected, "{name:?}");
        }
        for (c, place) in [
            ('a', code::CEF_DOM_CODE_US_A),
            ('z', code::CEF_DOM_CODE_US_Z),
            ('1', code::CEF_DOM_CODE_DIGIT1),
            ('0', code::CEF_DOM_CODE_DIGIT0),
            ('-', code::CEF_DOM_CODE_MINUS),
            ('=', code::CEF_DOM_CODE_EQUAL),
            ('[', code::CEF_DOM_CODE_BRACKET_LEFT),
            (']', code::CEF_DOM_CODE_BRACKET_RIGHT),
            ('\\', code::CEF_DOM_CODE_BACKSLASH),
            (';', code::CEF_DOM_CODE_SEMICOLON),
            ('\'', code::CEF_DOM_CODE_QUOTE),
            ('`', code::CEF_DOM_CODE_BACKQUOTE),
            (',', code::CEF_DOM_CODE_COMMA),
            ('.', code::CEF_DOM_CODE_PERIOD),
            ('/', code::CEF_DOM_CODE_SLASH),
        ] {
            assert_eq!(us_key(c).unwrap().0, place as u32, "{c}");
        }
        assert_eq!(us_key('\u{e9}'), None);
    }

    #[test]
    fn a_character_key_means_what_it_types() {
        let shift = Modifiers {
            shift: true,
            ..NONE
        };
        let control = Modifiers {
            control: true,
            ..NONE
        };
        let one = |key: &Key| codes(key).meaning;
        assert_eq!(
            one(&pressed(KeyName::Character('1'), Some("!"), shift)),
            character('!')
        );
        assert_eq!(
            one(&pressed(KeyName::Character('a'), Some("A"), shift)),
            character('A')
        );
        assert_eq!(
            one(&pressed(KeyName::Character('z'), None, control)),
            character('z')
        );
        let both = Modifiers {
            shift: true,
            ..control
        };
        assert_eq!(
            one(&pressed(KeyName::Character('z'), None, both)),
            character('Z')
        );
    }

    #[test]
    fn only_what_is_text_is_typed() {
        let control = Modifiers {
            control: true,
            ..NONE
        };
        for (key, text) in [
            (pressed(KeyName::Character('a'), Some("a"), NONE), Some("a")),
            (pressed(KeyName::Character('a'), None, control), None),
            (
                pressed(KeyName::Character('c'), Some("\u{3}"), control),
                None,
            ),
            (pressed(KeyName::Enter, None, NONE), Some("\r")),
            (pressed(KeyName::Enter, Some("\n"), NONE), Some("\r")),
            (pressed(KeyName::Enter, None, control), None),
            (pressed(KeyName::Tab, Some("\t"), NONE), None),
            (pressed(KeyName::Backspace, Some("\u{8}"), NONE), None),
            (pressed(KeyName::ArrowLeft, None, NONE), None),
        ] {
            assert_eq!(typed(&key), text, "{key:?}");
        }
    }
}
