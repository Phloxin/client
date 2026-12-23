// Platform-independent decoder and state machine for Windows Raw Input events.
//
// Kept outside `#[cfg(windows)]` so raw keyboard/mouse decoding, extended-vs-numpad handling,
// standalone modifier capture, and async-key-state release polling are unit-tested on Linux.

use pylon_call_api::{
    KeyAction, KeyCombo, KeyEvent, KeyName, KeySettings, KeyStatus, StoredInputMode,
};

use crate::matcher::{ComboMatcher, Modifiers, SlotAssignment};

// Raw Input keyboard flags (from WinUser.h).
pub const RI_KEY_MAKE: u16 = 0x0000;
pub const RI_KEY_BREAK: u16 = 0x0001;
pub const RI_KEY_E0: u16 = 0x0002;
pub const RI_KEY_E1: u16 = 0x0004;

// Raw Input mouse button flags (from WinUser.h).
pub const RI_MOUSE_BUTTON_4_DOWN: u16 = 0x0040;
pub const RI_MOUSE_BUTTON_4_UP: u16 = 0x0080;
pub const RI_MOUSE_BUTTON_5_DOWN: u16 = 0x0100;
pub const RI_MOUSE_BUTTON_5_UP: u16 = 0x0200;

// Virtual key codes (from WinUser.h).
pub const VK_XBUTTON1: u16 = 0x05;
pub const VK_XBUTTON2: u16 = 0x06;
pub const VK_BACK: u16 = 0x08;
pub const VK_TAB: u16 = 0x09;
pub const VK_CLEAR: u16 = 0x0C;
pub const VK_RETURN: u16 = 0x0D;
pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12;
pub const VK_CAPITAL: u16 = 0x14;
pub const VK_ESCAPE: u16 = 0x1B;
pub const VK_SPACE: u16 = 0x20;
pub const VK_PRIOR: u16 = 0x21;
pub const VK_NEXT: u16 = 0x22;
pub const VK_END: u16 = 0x23;
pub const VK_HOME: u16 = 0x24;
pub const VK_LEFT: u16 = 0x25;
pub const VK_UP: u16 = 0x26;
pub const VK_RIGHT: u16 = 0x27;
pub const VK_DOWN: u16 = 0x28;
pub const VK_SNAPSHOT: u16 = 0x2C;
pub const VK_INSERT: u16 = 0x2D;
pub const VK_DELETE: u16 = 0x2E;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_RWIN: u16 = 0x5C;
pub const VK_NUMPAD0: u16 = 0x60;
pub const VK_NUMPAD9: u16 = 0x69;
pub const VK_MULTIPLY: u16 = 0x6A;
pub const VK_ADD: u16 = 0x6B;
pub const VK_SUBTRACT: u16 = 0x6D;
pub const VK_DECIMAL: u16 = 0x6E;
pub const VK_DIVIDE: u16 = 0x6F;
pub const VK_F1: u16 = 0x70;
pub const VK_F24: u16 = 0x87;
pub const VK_NUMLOCK: u16 = 0x90;
pub const VK_SCROLL: u16 = 0x91;
pub const VK_LSHIFT: u16 = 0xA0;
pub const VK_RSHIFT: u16 = 0xA1;
pub const VK_LCONTROL: u16 = 0xA2;
pub const VK_RCONTROL: u16 = 0xA3;
pub const VK_LMENU: u16 = 0xA4;
pub const VK_RMENU: u16 = 0xA5;
pub const VK_VOLUME_MUTE: u16 = 0xAD;
pub const VK_VOLUME_DOWN: u16 = 0xAE;
pub const VK_VOLUME_UP: u16 = 0xAF;
pub const VK_MEDIA_NEXT_TRACK: u16 = 0xB0;
pub const VK_MEDIA_PREV_TRACK: u16 = 0xB1;
pub const VK_MEDIA_STOP: u16 = 0xB2;
pub const VK_MEDIA_PLAY_PAUSE: u16 = 0xB3;
pub const VK_OEM_1: u16 = 0xBA;
pub const VK_OEM_PLUS: u16 = 0xBB;
pub const VK_OEM_COMMA: u16 = 0xBC;
pub const VK_OEM_MINUS: u16 = 0xBD;
pub const VK_OEM_PERIOD: u16 = 0xBE;
pub const VK_OEM_2: u16 = 0xBF;
pub const VK_OEM_3: u16 = 0xC0;
pub const VK_OEM_4: u16 = 0xDB;
pub const VK_OEM_5: u16 = 0xDC;
pub const VK_OEM_6: u16 = 0xDD;
pub const VK_OEM_7: u16 = 0xDE;

/// Windows Raw Input synthetic scan code for the fake Left Ctrl sent before Right Alt on AltGr
/// layouts.
pub const FAKE_ALTGR_CTRL_MAKE_CODE: u16 = 0x021D;

/// Scan code for Right Shift when `VKey == VK_SHIFT`.
const RIGHT_SHIFT_MAKE_CODE: u16 = 0x36;

/// Extracted fields of a Win32 `RAWKEYBOARD` message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawKeyboardEvent {
    pub make_code: u16,
    pub flags: u16,
    pub vkey: u16,
}

/// Extracted fields of a Win32 `RAWMOUSE` message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawMouseEvent {
    pub button_flags: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifierSide {
    LeftCtrl,
    RightCtrl,
    LeftAlt,
    RightAlt,
    LeftShift,
    RightShift,
    LeftMeta,
    RightMeta,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedKeyboard {
    Modifier { side: ModifierSide, is_up: bool },
    FakeAltGrCtrl { is_up: bool },
    Key { key: KeyName, is_up: bool },
    Ignore,
}

/// Decodes a Win32 `RAWKEYBOARD` record, distinguishing left/right modifiers and extended
/// navigation keys vs numpad keys via `RI_KEY_E0`, `RI_KEY_E1`, and `make_code`.
pub fn decode_raw_keyboard(ev: RawKeyboardEvent) -> DecodedKeyboard {
    if ev.vkey == 0xFF || (ev.flags & RI_KEY_E1) != 0 {
        return DecodedKeyboard::Ignore;
    }

    let is_up = (ev.flags & RI_KEY_BREAK) != 0;
    let is_e0 = (ev.flags & RI_KEY_E0) != 0;

    match ev.vkey {
        VK_CONTROL => {
            if ev.make_code == FAKE_ALTGR_CTRL_MAKE_CODE {
                return DecodedKeyboard::FakeAltGrCtrl { is_up };
            }
            let side = if is_e0 {
                ModifierSide::RightCtrl
            } else {
                ModifierSide::LeftCtrl
            };
            return DecodedKeyboard::Modifier { side, is_up };
        }
        VK_LCONTROL => {
            return DecodedKeyboard::Modifier {
                side: ModifierSide::LeftCtrl,
                is_up,
            };
        }
        VK_RCONTROL => {
            return DecodedKeyboard::Modifier {
                side: ModifierSide::RightCtrl,
                is_up,
            };
        }
        VK_MENU => {
            let side = if is_e0 {
                ModifierSide::RightAlt
            } else {
                ModifierSide::LeftAlt
            };
            return DecodedKeyboard::Modifier { side, is_up };
        }
        VK_LMENU => {
            return DecodedKeyboard::Modifier {
                side: ModifierSide::LeftAlt,
                is_up,
            };
        }
        VK_RMENU => {
            return DecodedKeyboard::Modifier {
                side: ModifierSide::RightAlt,
                is_up,
            };
        }
        VK_SHIFT => {
            // Firmware generates a fake extended shift around PrintScreen and numpad arrows.
            if is_e0 {
                return DecodedKeyboard::Ignore;
            }
            let side = if ev.make_code == RIGHT_SHIFT_MAKE_CODE {
                ModifierSide::RightShift
            } else {
                ModifierSide::LeftShift
            };
            return DecodedKeyboard::Modifier { side, is_up };
        }
        VK_LSHIFT => {
            return DecodedKeyboard::Modifier {
                side: ModifierSide::LeftShift,
                is_up,
            };
        }
        VK_RSHIFT => {
            return DecodedKeyboard::Modifier {
                side: ModifierSide::RightShift,
                is_up,
            };
        }
        VK_LWIN => {
            return DecodedKeyboard::Modifier {
                side: ModifierSide::LeftMeta,
                is_up,
            };
        }
        VK_RWIN => {
            return DecodedKeyboard::Modifier {
                side: ModifierSide::RightMeta,
                is_up,
            };
        }
        _ => {}
    }

    let name: Option<String> = match ev.vkey {
        0x41..=0x5A => Some(((ev.vkey as u8) as char).to_string()),
        0x30..=0x39 => Some(((ev.vkey as u8) as char).to_string()),
        VK_F1..=VK_F24 => Some(format!("F{}", ev.vkey - VK_F1 + 1)),
        VK_NUMPAD0..=VK_NUMPAD9 => Some(format!("num{}", ev.vkey - VK_NUMPAD0)),
        VK_ADD => Some("numadd".into()),
        VK_SUBTRACT => Some("numsub".into()),
        VK_MULTIPLY => Some("nummult".into()),
        VK_DIVIDE => Some("numdiv".into()),
        VK_DECIMAL => Some("numdec".into()),
        // Extended keys vs numpad keys when NumLock is off.
        VK_INSERT => Some(if is_e0 { "Insert" } else { "num0" }.into()),
        VK_END => Some(if is_e0 { "End" } else { "num1" }.into()),
        VK_DOWN => Some(if is_e0 { "Down" } else { "num2" }.into()),
        VK_NEXT => Some(if is_e0 { "PageDown" } else { "num3" }.into()),
        VK_LEFT => Some(if is_e0 { "Left" } else { "num4" }.into()),
        VK_CLEAR if !is_e0 => Some("num5".into()),
        VK_RIGHT => Some(if is_e0 { "Right" } else { "num6" }.into()),
        VK_HOME => Some(if is_e0 { "Home" } else { "num7" }.into()),
        VK_UP => Some(if is_e0 { "Up" } else { "num8" }.into()),
        VK_PRIOR => Some(if is_e0 { "PageUp" } else { "num9" }.into()),
        VK_DELETE => Some(if is_e0 { "Delete" } else { "numdec" }.into()),
        VK_RETURN => Some("Enter".into()),
        VK_BACK => Some("Backspace".into()),
        VK_TAB => Some("Tab".into()),
        VK_CAPITAL => Some("CapsLock".into()),
        VK_ESCAPE => Some("Escape".into()),
        VK_SPACE => Some("Space".into()),
        VK_SNAPSHOT => Some("PrintScreen".into()),
        VK_NUMLOCK => Some("NumLock".into()),
        VK_SCROLL => Some("ScrollLock".into()),
        VK_OEM_3 => Some("`".into()),
        VK_OEM_5 => Some("\\".into()),
        VK_OEM_4 => Some("[".into()),
        VK_OEM_6 => Some("]".into()),
        VK_OEM_COMMA => Some(",".into()),
        VK_OEM_PLUS => Some("=".into()),
        VK_OEM_MINUS => Some("-".into()),
        VK_OEM_PERIOD => Some(".".into()),
        VK_OEM_7 => Some("\"".into()),
        VK_OEM_1 => Some(";".into()),
        VK_OEM_2 => Some("/".into()),
        VK_VOLUME_UP => Some("VolumeUp".into()),
        VK_VOLUME_DOWN => Some("VolumeDown".into()),
        VK_VOLUME_MUTE => Some("VolumeMute".into()),
        VK_MEDIA_PLAY_PAUSE => Some("MediaPlayPause".into()),
        VK_MEDIA_STOP => Some("MediaStop".into()),
        VK_MEDIA_NEXT_TRACK => Some("MediaNextTrack".into()),
        VK_MEDIA_PREV_TRACK => Some("MediaPreviousTrack".into()),
        _ => None,
    };

    match name.and_then(|s| KeyName::parse(&s)) {
        Some(key) => DecodedKeyboard::Key { key, is_up },
        None => DecodedKeyboard::Ignore,
    }
}

/// Decodes mouse side-button transitions from a Win32 `RAWMOUSE` button-flags word.
///
/// Multiple button flags may be set in a single raw mouse packet, so every bit is checked.
pub fn decode_raw_mouse(ev: RawMouseEvent) -> Vec<(KeyName, bool)> {
    let mut out = Vec::new();
    let f = ev.button_flags;
    if (f & RI_MOUSE_BUTTON_4_DOWN) != 0 {
        out.push((KeyName::parse("XButton1").expect("valid key"), false));
    }
    if (f & RI_MOUSE_BUTTON_4_UP) != 0 {
        out.push((KeyName::parse("XButton1").expect("valid key"), true));
    }
    if (f & RI_MOUSE_BUTTON_5_DOWN) != 0 {
        out.push((KeyName::parse("XButton2").expect("valid key"), false));
    }
    if (f & RI_MOUSE_BUTTON_5_UP) != 0 {
        out.push((KeyName::parse("XButton2").expect("valid key"), true));
    }
    out
}

/// Virtual key codes corresponding to a [`KeyName`], for `GetAsyncKeyState` polling.
pub fn key_name_to_vkeys(key: &KeyName) -> &'static [u16] {
    match key.as_str() {
        "A" => &[0x41],
        "B" => &[0x42],
        "C" => &[0x43],
        "D" => &[0x44],
        "E" => &[0x45],
        "F" => &[0x46],
        "G" => &[0x47],
        "H" => &[0x48],
        "I" => &[0x49],
        "J" => &[0x4A],
        "K" => &[0x4B],
        "L" => &[0x4C],
        "M" => &[0x4D],
        "N" => &[0x4E],
        "O" => &[0x4F],
        "P" => &[0x50],
        "Q" => &[0x51],
        "R" => &[0x52],
        "S" => &[0x53],
        "T" => &[0x54],
        "U" => &[0x55],
        "V" => &[0x56],
        "W" => &[0x57],
        "X" => &[0x58],
        "Y" => &[0x59],
        "Z" => &[0x5A],
        "0" => &[0x30],
        "1" => &[0x31],
        "2" => &[0x32],
        "3" => &[0x33],
        "4" => &[0x34],
        "5" => &[0x35],
        "6" => &[0x36],
        "7" => &[0x37],
        "8" => &[0x38],
        "9" => &[0x39],
        "F1" => &[0x70],
        "F2" => &[0x71],
        "F3" => &[0x72],
        "F4" => &[0x73],
        "F5" => &[0x74],
        "F6" => &[0x75],
        "F7" => &[0x76],
        "F8" => &[0x77],
        "F9" => &[0x78],
        "F10" => &[0x79],
        "F11" => &[0x7A],
        "F12" => &[0x7B],
        "F13" => &[0x7C],
        "F14" => &[0x7D],
        "F15" => &[0x7E],
        "F16" => &[0x7F],
        "F17" => &[0x80],
        "F18" => &[0x81],
        "F19" => &[0x82],
        "F20" => &[0x83],
        "F21" => &[0x84],
        "F22" => &[0x85],
        "F23" => &[0x86],
        "F24" => &[0x87],
        "num0" => &[VK_NUMPAD0, VK_INSERT],
        "num1" => &[0x61, VK_END],
        "num2" => &[0x62, VK_DOWN],
        "num3" => &[0x63, VK_NEXT],
        "num4" => &[0x64, VK_LEFT],
        "num5" => &[0x65, VK_CLEAR],
        "num6" => &[0x66, VK_RIGHT],
        "num7" => &[0x67, VK_HOME],
        "num8" => &[0x68, VK_UP],
        "num9" => &[VK_NUMPAD9, VK_PRIOR],
        "numadd" => &[VK_ADD],
        "numsub" => &[VK_SUBTRACT],
        "nummult" => &[VK_MULTIPLY],
        "numdiv" => &[VK_DIVIDE],
        "numdec" => &[VK_DECIMAL, VK_DELETE],
        "Up" => &[VK_UP],
        "Down" => &[VK_DOWN],
        "Left" => &[VK_LEFT],
        "Right" => &[VK_RIGHT],
        "`" => &[VK_OEM_3],
        "\\" => &[VK_OEM_5],
        "[" => &[VK_OEM_4],
        "]" => &[VK_OEM_6],
        "," => &[VK_OEM_COMMA],
        "=" => &[VK_OEM_PLUS],
        "-" => &[VK_OEM_MINUS],
        "." => &[VK_OEM_PERIOD],
        "\"" => &[VK_OEM_7],
        ";" => &[VK_OEM_1],
        "/" => &[VK_OEM_2],
        "VolumeUp" => &[VK_VOLUME_UP],
        "VolumeDown" => &[VK_VOLUME_DOWN],
        "VolumeMute" => &[VK_VOLUME_MUTE],
        "MediaPlayPause" => &[VK_MEDIA_PLAY_PAUSE],
        "MediaStop" => &[VK_MEDIA_STOP],
        "MediaNextTrack" => &[VK_MEDIA_NEXT_TRACK],
        "MediaPreviousTrack" => &[VK_MEDIA_PREV_TRACK],
        "XButton1" => &[VK_XBUTTON1],
        "XButton2" => &[VK_XBUTTON2],
        "Ctrl" => &[VK_LCONTROL, VK_RCONTROL, VK_CONTROL],
        "Alt" => &[VK_LMENU, VK_RMENU, VK_MENU],
        "Backspace" => &[VK_BACK],
        "CapsLock" => &[VK_CAPITAL],
        "Delete" => &[VK_DELETE],
        "End" => &[VK_END],
        "Enter" => &[VK_RETURN],
        "Escape" => &[VK_ESCAPE],
        "Home" => &[VK_HOME],
        "Insert" => &[VK_INSERT],
        "NumLock" => &[VK_NUMLOCK],
        "PageDown" => &[VK_NEXT],
        "PageUp" => &[VK_PRIOR],
        "PrintScreen" => &[VK_SNAPSHOT],
        "ScrollLock" => &[VK_SCROLL],
        "Space" => &[VK_SPACE],
        "Tab" => &[VK_TAB],
        _ => &[],
    }
}

/// Physical modifier tracking across left and right keys.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct PhysicalModifiers {
    left_ctrl: bool,
    right_ctrl: bool,
    left_alt: bool,
    right_alt: bool,
    left_shift: bool,
    right_shift: bool,
    left_meta: bool,
    right_meta: bool,
    fake_alt_gr_ctrl: bool,
}

impl PhysicalModifiers {
    fn set(&mut self, side: ModifierSide, down: bool) {
        match side {
            ModifierSide::LeftCtrl => self.left_ctrl = down,
            ModifierSide::RightCtrl => self.right_ctrl = down,
            ModifierSide::LeftAlt => self.left_alt = down,
            ModifierSide::RightAlt => self.right_alt = down,
            ModifierSide::LeftShift => self.left_shift = down,
            ModifierSide::RightShift => self.right_shift = down,
            ModifierSide::LeftMeta => self.left_meta = down,
            ModifierSide::RightMeta => self.right_meta = down,
        }
    }

    fn ctrl_held(self) -> bool {
        self.left_ctrl || self.right_ctrl
    }

    fn alt_held(self) -> bool {
        if self.alt_gr_held() {
            self.left_alt
        } else {
            self.left_alt || self.right_alt
        }
    }

    fn alt_gr_held(self) -> bool {
        self.fake_alt_gr_ctrl && self.right_alt
    }

    fn shift_held(self) -> bool {
        self.left_shift || self.right_shift
    }

    fn meta_held(self) -> bool {
        self.left_meta || self.right_meta
    }

    fn to_modifiers(self) -> Modifiers {
        if self.alt_gr_held() {
            Modifiers {
                ctrl: self.right_ctrl,
                alt: self.left_alt,
                alt_gr: true,
                shift: self.shift_held(),
                meta: self.meta_held(),
            }
        } else {
            Modifiers {
                ctrl: self.ctrl_held(),
                alt: self.alt_held(),
                alt_gr: false,
                shift: self.shift_held(),
                meta: self.meta_held(),
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingStandalone {
    Ctrl,
    Alt,
}

/// Complete stateful Windows raw-input processor: tracks modifiers, delegates combo matching to
/// [`ComboMatcher`], handles global key capture (including standalone `Ctrl`/`Alt` on tap-release
/// and `XButton1`/`XButton2` with or without modifiers), and polls held PTT state.
#[derive(Debug, Default)]
pub struct WinInputProcessor {
    matcher: ComboMatcher,
    mods: PhysicalModifiers,
    input_mode: StoredInputMode,
    capture_active: bool,
    pending_standalone: Option<PendingStandalone>,
}

impl WinInputProcessor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds initial modifier and key state at startup via `GetAsyncKeyState` so keys already held
    /// when the client launches are ignored until released.
    pub fn seed_held_vkeys(&mut self, is_vkey_down: impl Fn(u16) -> bool) {
        self.mods.left_ctrl = is_vkey_down(VK_LCONTROL);
        self.mods.right_ctrl = is_vkey_down(VK_RCONTROL);
        self.mods.left_alt = is_vkey_down(VK_LMENU);
        self.mods.right_alt = is_vkey_down(VK_RMENU);
        self.mods.left_shift = is_vkey_down(VK_LSHIFT);
        self.mods.right_shift = is_vkey_down(VK_RSHIFT);
        self.mods.left_meta = is_vkey_down(VK_LWIN);
        self.mods.right_meta = is_vkey_down(VK_RWIN);

        if self.mods.ctrl_held() {
            self.matcher
                .mark_held_at_start(KeyName::parse("Ctrl").expect("valid key"));
        }
        if self.mods.alt_held() {
            self.matcher
                .mark_held_at_start(KeyName::parse("Alt").expect("valid key"));
        }
        if is_vkey_down(VK_XBUTTON1) {
            self.matcher
                .mark_held_at_start(KeyName::parse("XButton1").expect("valid key"));
        }
        if is_vkey_down(VK_XBUTTON2) {
            self.matcher
                .mark_held_at_start(KeyName::parse("XButton2").expect("valid key"));
        }

        for vk in 0x08u16..=0xFEu16 {
            if matches!(
                vk,
                VK_SHIFT
                    | VK_CONTROL
                    | VK_MENU
                    | VK_LSHIFT
                    | VK_RSHIFT
                    | VK_LCONTROL
                    | VK_RCONTROL
                    | VK_LMENU
                    | VK_RMENU
                    | VK_LWIN
                    | VK_RWIN
            ) {
                continue;
            }
            if !is_vkey_down(vk) {
                continue;
            }
            // Check both standard and extended interpretations so a held nav or numpad key is
            // suppressed until release.
            for flags in [RI_KEY_MAKE, RI_KEY_E0] {
                if let DecodedKeyboard::Key { key, .. } = decode_raw_keyboard(RawKeyboardEvent {
                    make_code: 0,
                    flags,
                    vkey: vk,
                }) {
                    self.matcher.mark_held_at_start(key);
                }
            }
        }
    }

    /// Updates bound combinations and returns any release events and updated per-action statuses.
    pub fn set(
        &mut self,
        keys: &KeySettings,
        input_mode: StoredInputMode,
        ready: bool,
        failure_reason: Option<&str>,
    ) -> Vec<KeyEvent> {
        let mode_changed = self.input_mode != input_mode;
        self.input_mode = input_mode;
        let update = self.matcher.set(keys, input_mode);
        let mut events = update.released;
        if mode_changed && let Some(rel) = self.matcher.release_action(KeyAction::Talk) {
            events.push(rel);
        }

        for (action, slot) in update.assignments {
            let status = match slot {
                SlotAssignment::Unassigned => KeyStatus::Unassigned,
                SlotAssignment::Duplicate(other) => KeyStatus::Duplicate(other),
                SlotAssignment::Bound(_) => {
                    if ready {
                        KeyStatus::Global { shown_as: None }
                    } else {
                        KeyStatus::Failed(
                            failure_reason
                                .unwrap_or("Raw input could not be started")
                                .to_owned(),
                        )
                    }
                }
            };
            events.push(KeyEvent::Status(action, status));
        }

        events
    }

    /// Enables or cancels Windows global key capture.
    pub fn set_capture(&mut self, on: bool) {
        self.capture_active = on;
        self.pending_standalone = None;
    }

    pub fn is_capturing(&self) -> bool {
        self.capture_active
    }

    /// Handles a decoded raw keyboard event.
    pub fn on_raw_keyboard(&mut self, ev: RawKeyboardEvent) -> Vec<KeyEvent> {
        match decode_raw_keyboard(ev) {
            DecodedKeyboard::Ignore => Vec::new(),
            DecodedKeyboard::FakeAltGrCtrl { is_up } => {
                self.mods.fake_alt_gr_ctrl = !is_up;
                if !is_up {
                    self.pending_standalone = None;
                }
                Vec::new()
            }
            DecodedKeyboard::Modifier { side, is_up } => self.on_modifier(side, is_up),
            DecodedKeyboard::Key { key, is_up } => self.on_key_or_button(key, is_up),
        }
    }

    /// Handles a raw mouse event (side buttons `XButton1` and `XButton2`).
    pub fn on_raw_mouse(&mut self, ev: RawMouseEvent) -> Vec<KeyEvent> {
        let mut out = Vec::new();
        for (key, is_up) in decode_raw_mouse(ev) {
            out.extend(self.on_key_or_button(key, is_up));
        }
        out
    }

    fn on_modifier(&mut self, side: ModifierSide, is_up: bool) -> Vec<KeyEvent> {
        let ctrl_before = self.mods.ctrl_held();
        let alt_before = self.mods.alt_held();
        let mods_before = self.mods.to_modifiers();

        self.mods.set(side, !is_up);
        let ctrl_after = self.mods.ctrl_held();
        let alt_after = self.mods.alt_held();
        let mods_after = self.mods.to_modifiers();

        if self.capture_active {
            return self.on_modifier_capture(side, is_up, mods_before, ctrl_after, alt_after);
        }

        let mut events = Vec::new();
        match side {
            ModifierSide::LeftCtrl | ModifierSide::RightCtrl => {
                let ctrl_key = KeyName::parse("Ctrl").expect("valid key");
                if !is_up && !ctrl_before && ctrl_after {
                    events.extend(self.matcher.key_down(ctrl_key, mods_after, false));
                } else if is_up && ctrl_before && !ctrl_after {
                    events.extend(self.matcher.key_up(&ctrl_key));
                }
            }
            ModifierSide::LeftAlt | ModifierSide::RightAlt => {
                let alt_key = KeyName::parse("Alt").expect("valid key");
                if !is_up && !alt_before && alt_after {
                    events.extend(self.matcher.key_down(alt_key, mods_after, false));
                } else if is_up && alt_before && !alt_after {
                    events.extend(self.matcher.key_up(&alt_key));
                }
            }
            _ => {}
        }
        events
    }

    fn on_modifier_capture(
        &mut self,
        side: ModifierSide,
        is_up: bool,
        mods_before: Modifiers,
        ctrl_after: bool,
        alt_after: bool,
    ) -> Vec<KeyEvent> {
        if !is_up {
            match side {
                ModifierSide::LeftCtrl | ModifierSide::RightCtrl => {
                    if mods_before.is_empty() {
                        self.pending_standalone = Some(PendingStandalone::Ctrl);
                    } else if self.pending_standalone != Some(PendingStandalone::Ctrl)
                        || mods_before.alt
                        || mods_before.alt_gr
                        || mods_before.shift
                        || mods_before.meta
                    {
                        self.pending_standalone = None;
                    }
                }
                ModifierSide::LeftAlt | ModifierSide::RightAlt => {
                    if !self.mods.fake_alt_gr_ctrl && mods_before.is_empty() {
                        self.pending_standalone = Some(PendingStandalone::Alt);
                    } else if self.pending_standalone != Some(PendingStandalone::Alt)
                        || self.mods.fake_alt_gr_ctrl
                        || mods_before.ctrl
                        || mods_before.alt_gr
                        || mods_before.shift
                        || mods_before.meta
                    {
                        self.pending_standalone = None;
                    }
                }
                _ => {
                    self.pending_standalone = None;
                }
            }
            return Vec::new();
        }

        // Modifier released while capturing: complete standalone Ctrl/Alt if tapped alone.
        match (side, self.pending_standalone) {
            (ModifierSide::LeftCtrl | ModifierSide::RightCtrl, Some(PendingStandalone::Ctrl))
                if !ctrl_after && self.mods.to_modifiers().is_empty() =>
            {
                self.capture_active = false;
                self.pending_standalone = None;
                vec![KeyEvent::Captured(KeyCombo {
                    ctrl: false,
                    alt: false,
                    alt_gr: false,
                    shift: false,
                    meta: false,
                    key: KeyName::parse("Ctrl").expect("valid key"),
                })]
            }
            (ModifierSide::LeftAlt | ModifierSide::RightAlt, Some(PendingStandalone::Alt))
                if !alt_after && self.mods.to_modifiers().is_empty() =>
            {
                self.capture_active = false;
                self.pending_standalone = None;
                vec![KeyEvent::Captured(KeyCombo {
                    ctrl: false,
                    alt: false,
                    alt_gr: false,
                    shift: false,
                    meta: false,
                    key: KeyName::parse("Alt").expect("valid key"),
                })]
            }
            _ => Vec::new(),
        }
    }

    fn on_key_or_button(&mut self, key: KeyName, is_up: bool) -> Vec<KeyEvent> {
        if self.capture_active {
            if is_up {
                // Keep matcher's pressed-key tracking synced across capture boundaries.
                let _ = self.matcher.key_up(&key);
                return Vec::new();
            }
            // Ignore auto-repeats of a key already held before capture started.
            if self.matcher.is_key_pressed(&key) {
                return Vec::new();
            }
            self.pending_standalone = None;
            let mods = self.mods.to_modifiers();
            // Bare Escape cancels capture without emitting a Captured combo.
            if key.as_str() == "Escape" && mods.is_empty() {
                self.capture_active = false;
                return Vec::new();
            }
            self.capture_active = false;
            return vec![KeyEvent::Captured(KeyCombo {
                ctrl: mods.ctrl,
                alt: mods.alt,
                alt_gr: mods.alt_gr,
                shift: mods.shift,
                meta: mods.meta,
                key,
            })];
        }

        if is_up {
            self.matcher.key_up(&key)
        } else {
            self.matcher.key_down(key, self.mods.to_modifiers(), false)
        }
    }

    /// Returns true while push-to-talk is actively held and needs 50 ms `GetAsyncKeyState`
    /// release polling.
    pub fn is_ptt_held(&self) -> bool {
        self.input_mode == StoredInputMode::PushToTalk && self.matcher.is_active(KeyAction::Talk)
    }

    /// Polls `GetAsyncKeyState` for the bound push-to-talk key and emits `Released(Talk)` if
    /// the physical key is no longer down (for instance when focus moved to an elevated window).
    pub fn poll_held_ptt(&mut self, is_vkey_down: impl Fn(u16) -> bool) -> Vec<KeyEvent> {
        if !self.is_ptt_held() {
            return Vec::new();
        }
        let Some(combo) = self.matcher.bound_combo(KeyAction::Talk).cloned() else {
            return Vec::new();
        };
        let vkeys = key_name_to_vkeys(&combo.key);
        let still_down = vkeys.iter().any(|&vk| is_vkey_down(vk));
        if still_down {
            return Vec::new();
        }
        // Clear physical modifier state if a standalone modifier release was missed.
        if combo.key.as_str() == "Ctrl" {
            self.mods.left_ctrl = false;
            self.mods.right_ctrl = false;
        } else if combo.key.as_str() == "Alt" {
            self.mods.left_alt = false;
            self.mods.right_alt = false;
        }
        self.matcher
            .release_action(KeyAction::Talk)
            .into_iter()
            .collect()
    }

    /// Releases all held actions and clears modifier state on session lock or system suspend.
    pub fn on_session_lock_or_suspend(&mut self) -> Vec<KeyEvent> {
        self.mods = PhysicalModifiers::default();
        self.pending_standalone = None;
        self.matcher.release_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn combo(s: &str) -> KeyCombo {
        KeyCombo::parse(s).unwrap()
    }

    fn kb(vkey: u16, flags: u16, make_code: u16) -> RawKeyboardEvent {
        RawKeyboardEvent {
            make_code,
            flags,
            vkey,
        }
    }

    #[test]
    fn distinguishes_extended_navigation_and_numpad_keys_via_e0_flag() {
        assert_eq!(
            decode_raw_keyboard(kb(VK_UP, RI_KEY_E0, 0x48)),
            DecodedKeyboard::Key {
                key: KeyName::parse("Up").unwrap(),
                is_up: false
            }
        );
        assert_eq!(
            decode_raw_keyboard(kb(VK_UP, RI_KEY_MAKE, 0x48)),
            DecodedKeyboard::Key {
                key: KeyName::parse("num8").unwrap(),
                is_up: false
            }
        );
        assert_eq!(
            decode_raw_keyboard(kb(VK_INSERT, RI_KEY_E0, 0x52)),
            DecodedKeyboard::Key {
                key: KeyName::parse("Insert").unwrap(),
                is_up: false
            }
        );
        assert_eq!(
            decode_raw_keyboard(kb(VK_INSERT, RI_KEY_MAKE, 0x52)),
            DecodedKeyboard::Key {
                key: KeyName::parse("num0").unwrap(),
                is_up: false
            }
        );
        assert_eq!(
            decode_raw_keyboard(kb(VK_DELETE, RI_KEY_E0, 0x53)),
            DecodedKeyboard::Key {
                key: KeyName::parse("Delete").unwrap(),
                is_up: false
            }
        );
        assert_eq!(
            decode_raw_keyboard(kb(VK_DELETE, RI_KEY_MAKE, 0x53)),
            DecodedKeyboard::Key {
                key: KeyName::parse("numdec").unwrap(),
                is_up: false
            }
        );
        assert_eq!(
            decode_raw_keyboard(kb(VK_CLEAR, RI_KEY_MAKE, 0x4C)),
            DecodedKeyboard::Key {
                key: KeyName::parse("num5").unwrap(),
                is_up: false
            }
        );
        // Fake extended Shift and overrun byte are ignored.
        assert_eq!(
            decode_raw_keyboard(kb(VK_SHIFT, RI_KEY_E0, 0x2A)),
            DecodedKeyboard::Ignore
        );
        assert_eq!(
            decode_raw_keyboard(kb(0xFF, RI_KEY_MAKE, 0)),
            DecodedKeyboard::Ignore
        );
        assert_eq!(
            decode_raw_keyboard(kb(0x13, RI_KEY_E1, 0x1D)),
            DecodedKeyboard::Ignore
        );
    }

    #[test]
    fn decodes_mouse_side_buttons_including_combined_flags() {
        let down_both = decode_raw_mouse(RawMouseEvent {
            button_flags: RI_MOUSE_BUTTON_4_DOWN | RI_MOUSE_BUTTON_5_UP,
        });
        assert_eq!(
            down_both,
            vec![
                (KeyName::parse("XButton1").unwrap(), false),
                (KeyName::parse("XButton2").unwrap(), true),
            ]
        );
    }

    #[test]
    fn matches_regular_combo_mouse_buttons_and_standalone_modifiers() {
        let mut p = WinInputProcessor::new();
        let events = p.set(
            &KeySettings {
                mute: Some(combo("Ctrl+Shift+M")),
                deafen: Some(combo("Ctrl+XButton1")),
                talk: Some(combo("Ctrl")),
            },
            StoredInputMode::PushToTalk,
            true,
            None,
        );
        assert!(events.contains(&KeyEvent::Status(
            KeyAction::Mute,
            KeyStatus::Global { shown_as: None }
        )));
        assert!(events.contains(&KeyEvent::Status(
            KeyAction::Talk,
            KeyStatus::Global { shown_as: None }
        )));

        // Right Ctrl triggers standalone Ctrl for Talk.
        assert_eq!(
            p.on_raw_keyboard(kb(VK_CONTROL, RI_KEY_E0, 0x1D)),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );
        assert!(p.is_ptt_held());
        // Pressing XButton1 while Ctrl is held triggers Deafen.
        assert_eq!(
            p.on_raw_mouse(RawMouseEvent {
                button_flags: RI_MOUSE_BUTTON_4_DOWN
            }),
            vec![KeyEvent::Pressed(KeyAction::Deafen)]
        );
        assert_eq!(
            p.on_raw_mouse(RawMouseEvent {
                button_flags: RI_MOUSE_BUTTON_4_UP
            }),
            vec![KeyEvent::Released(KeyAction::Deafen)]
        );
        // Releasing Right Ctrl releases Talk.
        assert_eq!(
            p.on_raw_keyboard(kb(VK_CONTROL, RI_KEY_E0 | RI_KEY_BREAK, 0x1D)),
            vec![KeyEvent::Released(KeyAction::Talk)]
        );
        assert!(!p.is_ptt_held());
    }

    #[test]
    fn capture_distinguishes_ctrl_combo_from_standalone_ctrl_tap_and_mouse_buttons() {
        let mut p = WinInputProcessor::new();

        // Ctrl+F9 captures Ctrl+F9 immediately on F9 down.
        p.set_capture(true);
        assert!(
            p.on_raw_keyboard(kb(VK_CONTROL, RI_KEY_MAKE, 0x1D))
                .is_empty()
        );
        assert_eq!(
            p.on_raw_keyboard(kb(0x78, RI_KEY_MAKE, 0x43)),
            vec![KeyEvent::Captured(combo("Ctrl+F9"))]
        );
        assert!(!p.is_capturing());
        // Releasing Ctrl afterwards does not emit another capture.
        assert!(
            p.on_raw_keyboard(kb(VK_CONTROL, RI_KEY_BREAK, 0x1D))
                .is_empty()
        );
        let _ = p.on_raw_keyboard(kb(0x78, RI_KEY_BREAK, 0x43));

        // Tapping Left Ctrl alone captures standalone Ctrl on release.
        p.set_capture(true);
        assert!(
            p.on_raw_keyboard(kb(VK_CONTROL, RI_KEY_MAKE, 0x1D))
                .is_empty()
        );
        // Key repeat while holding Ctrl does not taint standalone capture.
        assert!(
            p.on_raw_keyboard(kb(VK_CONTROL, RI_KEY_MAKE, 0x1D))
                .is_empty()
        );
        assert_eq!(
            p.on_raw_keyboard(kb(VK_CONTROL, RI_KEY_BREAK, 0x1D)),
            vec![KeyEvent::Captured(combo("Ctrl"))]
        );
        assert!(!p.is_capturing());

        // Tapping Right Alt alone captures standalone Alt on release.
        p.set_capture(true);
        assert!(p.on_raw_keyboard(kb(VK_MENU, RI_KEY_E0, 0x38)).is_empty());
        assert_eq!(
            p.on_raw_keyboard(kb(VK_MENU, RI_KEY_E0 | RI_KEY_BREAK, 0x38)),
            vec![KeyEvent::Captured(combo("Alt"))]
        );

        // Pressing Ctrl then Shift then releasing both does NOT capture standalone Ctrl.
        p.set_capture(true);
        assert!(
            p.on_raw_keyboard(kb(VK_CONTROL, RI_KEY_MAKE, 0x1D))
                .is_empty()
        );
        assert!(
            p.on_raw_keyboard(kb(VK_SHIFT, RI_KEY_MAKE, 0x2A))
                .is_empty()
        );
        assert!(
            p.on_raw_keyboard(kb(VK_SHIFT, RI_KEY_BREAK, 0x2A))
                .is_empty()
        );
        assert!(
            p.on_raw_keyboard(kb(VK_CONTROL, RI_KEY_BREAK, 0x1D))
                .is_empty()
        );
        assert!(p.is_capturing());

        // Mouse XButton2 with Shift captures Shift+XButton2.
        assert!(
            p.on_raw_keyboard(kb(VK_SHIFT, RI_KEY_MAKE, 0x2A))
                .is_empty()
        );
        assert_eq!(
            p.on_raw_mouse(RawMouseEvent {
                button_flags: RI_MOUSE_BUTTON_5_DOWN
            }),
            vec![KeyEvent::Captured(combo("Shift+XButton2"))]
        );
        assert!(!p.is_capturing());
        let _ = p.on_raw_keyboard(kb(VK_SHIFT, RI_KEY_BREAK, 0x2A));
        let _ = p.on_raw_mouse(RawMouseEvent {
            button_flags: RI_MOUSE_BUTTON_5_UP,
        });

        // Bare Escape cancels capture without emitting Captured.
        p.set_capture(true);
        assert!(
            p.on_raw_keyboard(kb(VK_ESCAPE, RI_KEY_MAKE, 0x01))
                .is_empty()
        );
        assert!(!p.is_capturing());
        let _ = p.on_raw_keyboard(kb(VK_ESCAPE, RI_KEY_BREAK, 0x01));
    }

    #[test]
    fn poll_held_ptt_releases_when_async_key_state_is_up_for_keys_mouse_and_modifiers() {
        let mut p = WinInputProcessor::new();

        // XButton1 PTT.
        p.set(
            &KeySettings {
                mute: None,
                deafen: None,
                talk: Some(combo("XButton1")),
            },
            StoredInputMode::PushToTalk,
            true,
            None,
        );
        assert_eq!(
            p.on_raw_mouse(RawMouseEvent {
                button_flags: RI_MOUSE_BUTTON_4_DOWN
            }),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );
        assert!(p.poll_held_ptt(|vk| vk == VK_XBUTTON1).is_empty());
        assert_eq!(
            p.poll_held_ptt(|_| false),
            vec![KeyEvent::Released(KeyAction::Talk)]
        );
        assert!(!p.is_ptt_held());

        // Standalone Alt PTT.
        p.set(
            &KeySettings {
                mute: None,
                deafen: None,
                talk: Some(combo("Alt")),
            },
            StoredInputMode::PushToTalk,
            true,
            None,
        );
        assert_eq!(
            p.on_raw_keyboard(kb(VK_MENU, RI_KEY_MAKE, 0x38)),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );
        assert!(p.poll_held_ptt(|vk| vk == VK_LMENU).is_empty());
        assert_eq!(
            p.poll_held_ptt(|_| false),
            vec![KeyEvent::Released(KeyAction::Talk)]
        );
        assert!(!p.is_ptt_held());
    }

    #[test]
    fn session_lock_and_suspend_release_held_ptt() {
        let mut p = WinInputProcessor::new();
        p.set(
            &KeySettings {
                mute: None,
                deafen: None,
                talk: Some(combo("F9")),
            },
            StoredInputMode::PushToTalk,
            true,
            None,
        );
        assert_eq!(
            p.on_raw_keyboard(kb(0x78, RI_KEY_MAKE, 0x43)),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );
        assert_eq!(
            p.on_session_lock_or_suspend(),
            vec![KeyEvent::Released(KeyAction::Talk)]
        );
        assert!(!p.is_ptt_held());
    }

    #[test]
    fn seed_held_vkeys_ignores_keys_held_at_startup_until_released() {
        let mut p = WinInputProcessor::new();
        p.seed_held_vkeys(|vk| vk == VK_XBUTTON2);
        p.set(
            &KeySettings {
                mute: None,
                deafen: None,
                talk: Some(combo("XButton2")),
            },
            StoredInputMode::PushToTalk,
            true,
            None,
        );

        assert!(
            p.on_raw_mouse(RawMouseEvent {
                button_flags: RI_MOUSE_BUTTON_5_DOWN
            })
            .is_empty()
        );
        assert!(
            p.on_raw_mouse(RawMouseEvent {
                button_flags: RI_MOUSE_BUTTON_5_UP
            })
            .is_empty()
        );
        assert_eq!(
            p.on_raw_mouse(RawMouseEvent {
                button_flags: RI_MOUSE_BUTTON_5_DOWN
            }),
            vec![KeyEvent::Pressed(KeyAction::Talk)]
        );
    }

    #[test]
    fn altgr_synthetic_ctrl_produces_altgr_modifier_instead_of_ctrl_plus_alt() {
        let mut p = WinInputProcessor::new();
        p.set(
            &KeySettings {
                mute: Some(combo("AltGr+A")),
                deafen: Some(combo("Ctrl+Alt+A")),
                talk: None,
            },
            StoredInputMode::VoiceActivity,
            true,
            None,
        );

        assert!(
            p.on_raw_keyboard(kb(VK_CONTROL, RI_KEY_MAKE, FAKE_ALTGR_CTRL_MAKE_CODE))
                .is_empty()
        );
        assert!(p.on_raw_keyboard(kb(VK_MENU, RI_KEY_E0, 0x38)).is_empty());
        assert_eq!(
            p.on_raw_keyboard(kb(0x41, RI_KEY_MAKE, 0x1E)),
            vec![KeyEvent::Pressed(KeyAction::Mute)]
        );
    }

    #[test]
    fn every_known_key_name_has_non_empty_vkey_mapping() {
        let mut all_names: Vec<String> = Vec::new();
        for ch in 'A'..='Z' {
            all_names.push(ch.to_string());
        }
        for ch in '0'..='9' {
            all_names.push(ch.to_string());
        }
        for n in 1..=24 {
            all_names.push(format!("F{n}"));
        }
        for n in 0..=9 {
            all_names.push(format!("num{n}"));
        }
        all_names.extend(
            [
                "numadd",
                "numsub",
                "nummult",
                "numdiv",
                "numdec",
                "Up",
                "Down",
                "Left",
                "Right",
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
                "VolumeUp",
                "VolumeDown",
                "VolumeMute",
                "MediaPlayPause",
                "MediaStop",
                "MediaNextTrack",
                "MediaPreviousTrack",
                "XButton1",
                "XButton2",
                "Ctrl",
                "Alt",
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
            ]
            .into_iter()
            .map(ToOwned::to_owned),
        );

        for name in all_names {
            let key = KeyName::parse(&name).unwrap_or_else(|| panic!("unparsed key {name}"));
            assert!(
                !key_name_to_vkeys(&key).is_empty(),
                "missing VK mapping for {name}"
            );
        }
    }
}
