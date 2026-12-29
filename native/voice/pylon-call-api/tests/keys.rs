use pylon_call_api::{KeyCombo, KeyName, Secret};

#[test]
fn every_key_a_combination_may_use_has_a_name() {
    let mut names: Vec<String> = ('A'..='Z').chain('0'..='9').map(String::from).collect();
    names.extend((1..=24).map(|n| format!("F{n}")));
    names.extend((0..=9).map(|n| format!("num{n}")));
    let named = "numadd numsub nummult numdiv numdec Up Down Left Right ` \\ [ ] , = - . \" ; / \
                 VolumeUp VolumeDown VolumeMute MediaPlayPause MediaStop MediaNextTrack \
                 MediaPreviousTrack XButton1 XButton2 Ctrl Alt Backspace CapsLock Delete End \
                 Enter Escape Home Insert NumLock PageDown PageUp PrintScreen ScrollLock Space Tab";
    names.extend(named.split_whitespace().map(String::from));
    for name in names {
        let parsed = KeyName::parse(&name).unwrap_or_else(|| panic!("{name} is refused"));
        assert_eq!(parsed.as_str(), name);
    }
}

#[test]
fn other_names_are_refused() {
    for name in [
        "",
        "a",
        "F0",
        "F25",
        "F01",
        "F+1",
        "num10",
        "numpad1",
        "Numpad1",
        "ArrowLeft",
        "Semicolon",
        "+",
        "'",
        "Shift",
        "Meta",
        "AltGr",
        "XButton3",
        "space",
        "AA",
    ] {
        assert_eq!(KeyName::parse(name), None, "{name:?}");
    }
}

#[test]
fn mouse_side_buttons_and_single_modifiers_parse_with_rules() {
    let x1 = KeyCombo::parse("XButton1").unwrap();
    assert!(x1.key.is_mouse_button());
    assert!(!x1.key.is_standalone_modifier());
    assert_eq!(x1.to_string(), "XButton1");

    let mod_x2 = KeyCombo::parse("Ctrl+XButton2").unwrap();
    assert!(mod_x2.ctrl && mod_x2.key.is_mouse_button());
    assert_eq!(mod_x2.to_string(), "Ctrl+XButton2");

    for standalone in ["Ctrl", "Alt"] {
        let combo = KeyCombo::parse(standalone).unwrap();
        assert!(combo.key.is_standalone_modifier());
        assert!(!combo.key.is_mouse_button());
        assert_eq!(combo.to_string(), standalone);
        assert_eq!(KeyCombo::parse(&format!("Ctrl+{standalone}")), None);
        assert_eq!(KeyCombo::parse(&format!("Shift+{standalone}")), None);
    }
}

#[test]
fn a_combination_is_written_with_its_modifiers_in_one_order() {
    let combo = KeyCombo::parse("Meta+Shift+Alt+Ctrl+F9").unwrap();
    assert!(combo.ctrl && combo.alt && combo.shift && combo.meta && !combo.alt_gr);
    assert_eq!(combo.to_string(), "Ctrl+Alt+Shift+Meta+F9");

    let alt_gr = KeyCombo::parse("Shift+AltGr+=").unwrap();
    assert!(alt_gr.alt_gr && alt_gr.shift && !alt_gr.ctrl && !alt_gr.alt);
    assert_eq!(alt_gr.to_string(), "AltGr+Shift+=");

    let bare = KeyCombo::parse("Space").unwrap();
    assert!(!(bare.ctrl || bare.alt || bare.alt_gr || bare.shift || bare.meta));
    assert_eq!(bare.to_string(), "Space");
}

/// Whatever modifiers a combination holds, reading what was written gives it back.
#[test]
fn every_set_of_modifiers_is_read_back_as_written() {
    for set in 0..32u8 {
        let combo = KeyCombo {
            alt_gr: set & 1 != 0,
            ctrl: set & 2 != 0,
            alt: set & 4 != 0,
            shift: set & 8 != 0,
            meta: set & 16 != 0,
            key: KeyName::parse("K").unwrap(),
        };
        assert_eq!(KeyCombo::parse(&combo.to_string()), Some(combo));
    }
}

#[test]
fn a_secret_is_not_shown() {
    let secret = Secret::new("hunter2".into());
    assert_eq!(format!("{secret:?}"), "[redacted]");
    assert_eq!(secret.expose(), "hunter2");
}
