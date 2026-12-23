// Conversion from KeyCombo to XDG Shortcuts specification preferred_trigger strings.

use pylon_call_api::{KeyCombo, KeyName};

/// Returns whether a combination can be registered with the Wayland GlobalShortcuts portal.
///
/// Mouse side buttons and standalone modifier keys cannot be represented as portal shortcuts.
pub fn is_wayland_portal_supported(combo: &KeyCombo) -> bool {
    !combo.key.is_mouse_button() && !combo.key.is_standalone_modifier()
}

/// Converts a [`KeyCombo`] to the XDG Shortcuts specification trigger syntax (`CTRL`, `ALT`,
/// `SHIFT`, `LOGO` followed by the XKB keysym name).
///
/// Returns `None` for combinations using `AltGr`, mouse side buttons, or standalone modifiers,
/// which have no XDG preferred trigger representation.
pub fn to_xdg_trigger(combo: &KeyCombo) -> Option<String> {
    if combo.alt_gr || !is_wayland_portal_supported(combo) {
        return None;
    }

    let key = key_name_to_xkb(&combo.key)?;
    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if combo.ctrl {
        parts.push("CTRL");
    }
    if combo.alt {
        parts.push("ALT");
    }
    if combo.shift {
        parts.push("SHIFT");
    }
    if combo.meta {
        parts.push("LOGO");
    }
    parts.push(&key);
    Some(parts.join("+"))
}

/// Maps a [`KeyName`] to its XKB keysym name (from `xkbcommon-keysyms.h`).
pub fn key_name_to_xkb(key: &KeyName) -> Option<String> {
    let name = key.as_str();
    if let [b] = name.as_bytes() {
        if b.is_ascii_uppercase() {
            return Some((b.to_ascii_lowercase() as char).to_string());
        }
        if b.is_ascii_digit() {
            return Some(name.to_owned());
        }
    }

    if let Some(digits) = name.strip_prefix('F')
        && digits
            .parse::<u8>()
            .is_ok_and(|n| (1..=24).contains(&n) && n.to_string() == digits)
    {
        return Some(name.to_owned());
    }

    if let Some(digit) = name.strip_prefix("num")
        && digit.len() == 1
        && digit.as_bytes()[0].is_ascii_digit()
    {
        return Some(format!("KP_{digit}"));
    }

    let mapped = match name {
        "numadd" => "KP_Add",
        "numsub" => "KP_Subtract",
        "nummult" => "KP_Multiply",
        "numdiv" => "KP_Divide",
        "numdec" => "KP_Decimal",
        "Up" => "Up",
        "Down" => "Down",
        "Left" => "Left",
        "Right" => "Right",
        "`" => "grave",
        "\\" => "backslash",
        "[" => "bracketleft",
        "]" => "bracketright",
        "," => "comma",
        "=" => "equal",
        "-" => "minus",
        "." => "period",
        "\"" => "apostrophe",
        ";" => "semicolon",
        "/" => "slash",
        "VolumeUp" => "XF86AudioRaiseVolume",
        "VolumeDown" => "XF86AudioLowerVolume",
        "VolumeMute" => "XF86AudioMute",
        "MediaPlayPause" => "XF86AudioPlay",
        "MediaStop" => "XF86AudioStop",
        "MediaNextTrack" => "XF86AudioNext",
        "MediaPreviousTrack" => "XF86AudioPrev",
        "Backspace" => "BackSpace",
        "CapsLock" => "Caps_Lock",
        "Delete" => "Delete",
        "End" => "End",
        "Enter" => "Return",
        "Escape" => "Escape",
        "Home" => "Home",
        "Insert" => "Insert",
        "NumLock" => "Num_Lock",
        "PageDown" => "Page_Down",
        "PageUp" => "Page_Up",
        "PrintScreen" => "Print",
        "ScrollLock" => "Scroll_Lock",
        "Space" => "space",
        "Tab" => "Tab",
        _ => return None,
    };
    Some(mapped.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trigger(text: &str) -> Option<String> {
        let combo = KeyCombo::parse(text).unwrap_or_else(|| panic!("invalid combo {text}"));
        to_xdg_trigger(&combo)
    }

    #[test]
    fn converts_modifiers_and_common_keys_to_xdg_syntax() {
        assert_eq!(trigger("Ctrl+Shift+F9").as_deref(), Some("CTRL+SHIFT+F9"));
        assert_eq!(
            trigger("Ctrl+Alt+Shift+Meta+A").as_deref(),
            Some("CTRL+ALT+SHIFT+LOGO+a")
        );
        assert_eq!(trigger("Meta+Space").as_deref(), Some("LOGO+space"));
        assert_eq!(trigger("0").as_deref(), Some("0"));
        assert_eq!(trigger("F24").as_deref(), Some("F24"));
    }

    #[test]
    fn converts_numpad_punctuation_media_and_navigation_keys() {
        assert_eq!(trigger("num0").as_deref(), Some("KP_0"));
        assert_eq!(trigger("num9").as_deref(), Some("KP_9"));
        assert_eq!(trigger("numadd").as_deref(), Some("KP_Add"));
        assert_eq!(trigger("numsub").as_deref(), Some("KP_Subtract"));
        assert_eq!(trigger("nummult").as_deref(), Some("KP_Multiply"));
        assert_eq!(trigger("numdiv").as_deref(), Some("KP_Divide"));
        assert_eq!(trigger("numdec").as_deref(), Some("KP_Decimal"));

        assert_eq!(trigger("`").as_deref(), Some("grave"));
        assert_eq!(trigger("\\").as_deref(), Some("backslash"));
        assert_eq!(trigger("[").as_deref(), Some("bracketleft"));
        assert_eq!(trigger("]").as_deref(), Some("bracketright"));
        assert_eq!(trigger(",").as_deref(), Some("comma"));
        assert_eq!(trigger("=").as_deref(), Some("equal"));
        assert_eq!(trigger("-").as_deref(), Some("minus"));
        assert_eq!(trigger(".").as_deref(), Some("period"));
        assert_eq!(trigger("\"").as_deref(), Some("apostrophe"));
        assert_eq!(trigger(";").as_deref(), Some("semicolon"));
        assert_eq!(trigger("/").as_deref(), Some("slash"));

        assert_eq!(trigger("VolumeUp").as_deref(), Some("XF86AudioRaiseVolume"));
        assert_eq!(
            trigger("VolumeDown").as_deref(),
            Some("XF86AudioLowerVolume")
        );
        assert_eq!(trigger("VolumeMute").as_deref(), Some("XF86AudioMute"));
        assert_eq!(trigger("MediaPlayPause").as_deref(), Some("XF86AudioPlay"));
        assert_eq!(trigger("MediaStop").as_deref(), Some("XF86AudioStop"));
        assert_eq!(trigger("MediaNextTrack").as_deref(), Some("XF86AudioNext"));
        assert_eq!(
            trigger("MediaPreviousTrack").as_deref(),
            Some("XF86AudioPrev")
        );

        assert_eq!(trigger("Backspace").as_deref(), Some("BackSpace"));
        assert_eq!(trigger("CapsLock").as_deref(), Some("Caps_Lock"));
        assert_eq!(trigger("Enter").as_deref(), Some("Return"));
        assert_eq!(trigger("NumLock").as_deref(), Some("Num_Lock"));
        assert_eq!(trigger("PageUp").as_deref(), Some("Page_Up"));
        assert_eq!(trigger("PageDown").as_deref(), Some("Page_Down"));
        assert_eq!(trigger("PrintScreen").as_deref(), Some("Print"));
        assert_eq!(trigger("ScrollLock").as_deref(), Some("Scroll_Lock"));
    }

    #[test]
    fn altgr_mouse_buttons_and_standalone_modifiers_produce_no_trigger() {
        assert_eq!(trigger("AltGr+A"), None);
        assert!(is_wayland_portal_supported(
            &KeyCombo::parse("AltGr+A").unwrap()
        ));

        assert_eq!(trigger("XButton1"), None);
        assert_eq!(trigger("Ctrl+XButton2"), None);
        assert!(!is_wayland_portal_supported(
            &KeyCombo::parse("XButton1").unwrap()
        ));
        assert!(!is_wayland_portal_supported(
            &KeyCombo::parse("Ctrl+XButton2").unwrap()
        ));

        assert_eq!(trigger("Ctrl"), None);
        assert_eq!(trigger("Alt"), None);
        assert!(!is_wayland_portal_supported(
            &KeyCombo::parse("Ctrl").unwrap()
        ));
        assert!(!is_wayland_portal_supported(
            &KeyCombo::parse("Alt").unwrap()
        ));
    }

    #[test]
    fn every_supported_key_name_maps_to_an_xkb_keysym() {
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
            let xkb = key_name_to_xkb(&key);
            assert!(xkb.is_some(), "missing xkb mapping for {name}");
        }
    }
}
