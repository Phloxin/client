//! Pure translations between GPUI input/cursor types and `pylon_web_host` IPC types.

use gpui::{CursorStyle, Keystroke, Modifiers as GpuiModifiers, MouseButton, NavigationDirection};
use pylon_web_host::{Button, Buttons, Cursor, Key, KeyName, Modifiers, ScrollDelta};

pub(crate) fn modifiers_from_gpui(mods: GpuiModifiers) -> Modifiers {
    Modifiers {
        shift: mods.shift,
        control: mods.control,
        alt: mods.alt,
        meta: mods.platform || mods.function,
    }
}

pub(crate) fn button_from_gpui(button: MouseButton) -> Option<Button> {
    Some(match button {
        MouseButton::Left => Button::Left,
        MouseButton::Middle => Button::Middle,
        MouseButton::Right => Button::Right,
        MouseButton::Navigate(NavigationDirection::Back) => Button::Back,
        MouseButton::Navigate(NavigationDirection::Forward) => Button::Forward,
    })
}

pub(crate) fn button_is_down(buttons: Buttons, button: Button) -> bool {
    match button {
        Button::Left => buttons.left,
        Button::Middle => buttons.middle,
        Button::Right => buttons.right,
        Button::Back => buttons.back,
        Button::Forward => buttons.forward,
    }
}

pub(crate) fn buttons_with(mut current: Buttons, button: Button, down: bool) -> Buttons {
    match button {
        Button::Left => current.left = down,
        Button::Middle => current.middle = down,
        Button::Right => current.right = down,
        Button::Back => current.back = down,
        Button::Forward => current.forward = down,
    }
    current
}

/// GPUI reports discrete wheel notches as 3 lines per notch, while `pylon-web-helper` maps 1.0
/// unit of `ScrollDelta::Lines` to one 100 CSS px wheel notch.
const GPUI_LINES_PER_NOTCH: f32 = 3.0;

pub(crate) fn scroll_delta_from_gpui(delta: gpui::ScrollDelta) -> ScrollDelta {
    match delta {
        gpui::ScrollDelta::Lines(pt) => ScrollDelta::Lines {
            x: pt.x / GPUI_LINES_PER_NOTCH,
            y: pt.y / GPUI_LINES_PER_NOTCH,
        },
        gpui::ScrollDelta::Pixels(pt) => ScrollDelta::Pixels {
            x: f32::from(pt.x),
            y: f32::from(pt.y),
        },
    }
}

/// Converts a GPUI `Keystroke` into a web `Key`. When `suppress_text` is true (for example while an
/// input method owns composition), `text` is omitted so characters are not duplicated. When
/// `prefer_character_input` is set with `Control + Alt` (AltGr on European layouts), `key_char` is
/// preserved so printable AltGr characters reach the page.
pub(crate) fn key_from_gpui(
    keystroke: &Keystroke,
    down: bool,
    repeat: bool,
    suppress_text: bool,
    prefer_character_input: bool,
) -> Option<Key> {
    let name = match keystroke.key.to_ascii_lowercase().as_str() {
        "cmd" | "command" | "super" | "meta" | "platform" | "win" => KeyName::Meta,
        _ => KeyName::named(&keystroke.key)?,
    };
    let modifiers = modifiers_from_gpui(keystroke.modifiers);
    let altgr_char =
        modifiers.control && modifiers.alt && !modifiers.meta && prefer_character_input;
    let strip_text =
        suppress_text || ((modifiers.control || modifiers.alt || modifiers.meta) && !altgr_char);
    let text = if strip_text {
        None
    } else {
        keystroke
            .key_char
            .as_deref()
            .filter(|s| !s.is_empty() && !s.chars().all(char::is_control))
            .map(str::to_owned)
            .or_else(|| (name == KeyName::Space).then(|| " ".to_owned()))
    };
    Some(Key {
        name,
        down,
        repeat,
        modifiers,
        text,
    })
}

pub(crate) fn cursor_to_gpui(cursor: Cursor) -> CursorStyle {
    match cursor {
        Cursor::Default
        | Cursor::None
        | Cursor::Wait
        | Cursor::Progress
        | Cursor::Help
        | Cursor::Cell
        | Cursor::ZoomIn
        | Cursor::ZoomOut => CursorStyle::Arrow,
        Cursor::Pointer => CursorStyle::PointingHand,
        Cursor::Text => CursorStyle::IBeam,
        Cursor::VerticalText => CursorStyle::IBeamCursorForVerticalLayout,
        Cursor::Crosshair => CursorStyle::Crosshair,
        Cursor::Move | Cursor::AllScroll => CursorStyle::OpenHand,
        Cursor::Grab => CursorStyle::OpenHand,
        Cursor::Grabbing => CursorStyle::ClosedHand,
        Cursor::NotAllowed | Cursor::NoDrop => CursorStyle::OperationNotAllowed,
        Cursor::ContextMenu => CursorStyle::ContextualMenu,
        Cursor::Copy => CursorStyle::DragCopy,
        Cursor::Alias => CursorStyle::DragLink,
        Cursor::ColResize => CursorStyle::ResizeColumn,
        Cursor::RowResize => CursorStyle::ResizeRow,
        Cursor::EwResize => CursorStyle::ResizeLeftRight,
        Cursor::NsResize => CursorStyle::ResizeUpDown,
        Cursor::NeswResize => CursorStyle::ResizeUpLeftDownRight,
        Cursor::NwseResize => CursorStyle::ResizeUpRightDownLeft,
    }
}

#[cfg(test)]
mod tests {
    use gpui::{point, px};

    use super::*;

    #[test]
    fn modifiers_buttons_and_scroll_translate_cleanly() {
        let gpui_mods = GpuiModifiers {
            control: true,
            alt: false,
            shift: true,
            platform: true,
            function: false,
        };
        assert_eq!(
            modifiers_from_gpui(gpui_mods),
            Modifiers {
                shift: true,
                control: true,
                alt: false,
                meta: true,
            }
        );

        let mut buttons = Buttons::default();
        for (gpui_btn, expected) in [
            (MouseButton::Left, Button::Left),
            (MouseButton::Middle, Button::Middle),
            (MouseButton::Right, Button::Right),
            (
                MouseButton::Navigate(NavigationDirection::Back),
                Button::Back,
            ),
            (
                MouseButton::Navigate(NavigationDirection::Forward),
                Button::Forward,
            ),
        ] {
            let btn = button_from_gpui(gpui_btn).unwrap();
            assert_eq!(btn, expected);
            buttons = buttons_with(buttons, btn, true);
        }
        assert!(buttons.left && buttons.middle && buttons.right && buttons.back && buttons.forward);
        buttons = buttons_with(buttons, Button::Right, false);
        assert!(!buttons.right && buttons.left);

        assert_eq!(
            scroll_delta_from_gpui(gpui::ScrollDelta::Lines(point(1.5, -3.0))),
            ScrollDelta::Lines { x: 0.5, y: -1.0 }
        );
        assert_eq!(
            scroll_delta_from_gpui(gpui::ScrollDelta::Pixels(point(px(12.0), px(-24.0)))),
            ScrollDelta::Pixels { x: 12.0, y: -24.0 }
        );
    }

    #[test]
    fn keystrokes_preserve_name_modifiers_and_text_rules() {
        let typed = Keystroke {
            modifiers: GpuiModifiers {
                shift: true,
                ..Default::default()
            },
            key: "a".into(),
            key_char: Some("A".into()),
        };
        assert_eq!(
            key_from_gpui(&typed, true, false, false, false),
            Some(Key {
                name: KeyName::Character('a'),
                down: true,
                repeat: false,
                modifiers: Modifiers {
                    shift: true,
                    ..Default::default()
                },
                text: Some("A".into()),
            })
        );
        // Suppressed text while IME composes.
        assert_eq!(
            key_from_gpui(&typed, true, false, true, false)
                .unwrap()
                .text,
            None
        );

        // Control shortcut suppresses typed text.
        let ctrl_c = Keystroke {
            modifiers: GpuiModifiers {
                control: true,
                ..Default::default()
            },
            key: "c".into(),
            key_char: Some("c".into()),
        };
        assert_eq!(
            key_from_gpui(&ctrl_c, true, false, false, false)
                .unwrap()
                .text,
            None
        );

        // Space synthesizes " " when key_char is omitted.
        let space = Keystroke {
            modifiers: GpuiModifiers::default(),
            key: "space".into(),
            key_char: None,
        };
        assert_eq!(
            key_from_gpui(&space, true, false, false, false),
            Some(Key {
                name: KeyName::Space,
                down: true,
                repeat: false,
                modifiers: Modifiers::default(),
                text: Some(" ".into()),
            })
        );

        // Named keys and unknown keys.
        let arrow = Keystroke {
            modifiers: GpuiModifiers::default(),
            key: "left".into(),
            key_char: None,
        };
        assert_eq!(
            key_from_gpui(&arrow, false, true, false, false)
                .unwrap()
                .name,
            KeyName::ArrowLeft
        );
        let unknown = Keystroke {
            modifiers: GpuiModifiers::default(),
            key: "volumeup".into(),
            key_char: None,
        };
        assert_eq!(key_from_gpui(&unknown, true, false, false, false), None);
    }

    #[test]
    fn cursors_map_to_matching_gpui_styles() {
        assert_eq!(cursor_to_gpui(Cursor::Default), CursorStyle::Arrow);
        assert_eq!(cursor_to_gpui(Cursor::Pointer), CursorStyle::PointingHand);
        assert_eq!(cursor_to_gpui(Cursor::Text), CursorStyle::IBeam);
        assert_eq!(cursor_to_gpui(Cursor::Crosshair), CursorStyle::Crosshair);
        assert_eq!(cursor_to_gpui(Cursor::Grab), CursorStyle::OpenHand);
        assert_eq!(cursor_to_gpui(Cursor::Grabbing), CursorStyle::ClosedHand);
        assert_eq!(
            cursor_to_gpui(Cursor::NotAllowed),
            CursorStyle::OperationNotAllowed
        );
        assert_eq!(cursor_to_gpui(Cursor::ColResize), CursorStyle::ResizeColumn);
        assert_eq!(cursor_to_gpui(Cursor::RowResize), CursorStyle::ResizeRow);
    }
}
