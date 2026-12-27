use std::rc::Rc;

use gpui::{
    App, Context, CursorStyle, FocusHandle, Focusable, FontWeight, KeyDownEvent, MouseButton,
    MouseDownEvent, Window, div, prelude::*, px,
};

use crate::icons::Icon;
use crate::theme;

/// Outcome of feeding a key press into `KeyCaptureModel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyCaptureOutcome {
    Ignored,
    Cancelled,
    Captured(String),
}

/// Plain-Rust state machine for key combination capture fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyCaptureModel {
    pub combo: Option<String>,
    pub capturing: bool,
    pub disabled: bool,
    pub allow_standalone_modifier: bool,
}

impl KeyCaptureModel {
    pub fn new(combo: Option<String>) -> Self {
        Self {
            combo,
            capturing: false,
            disabled: false,
            allow_standalone_modifier: false,
        }
    }

    pub fn display_label(&self) -> &str {
        if self.capturing {
            "Press keys… (Esc to cancel)"
        } else if let Some(ref c) = self.combo {
            c.as_str()
        } else {
            "Unassigned"
        }
    }

    pub fn start_capture(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        self.capturing = true;
        true
    }

    pub fn cancel_capture(&mut self) -> bool {
        if self.capturing {
            self.capturing = false;
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        let changed = self.combo.take().is_some() || self.capturing;
        self.capturing = false;
        changed
    }

    pub fn handle_key(
        &mut self,
        key: &str,
        ctrl: bool,
        alt: bool,
        shift: bool,
        platform: bool,
    ) -> KeyCaptureOutcome {
        self.handle_key_with(key, ctrl, alt, shift, platform, |_| true)
    }

    pub fn handle_key_with(
        &mut self,
        key: &str,
        ctrl: bool,
        alt: bool,
        shift: bool,
        platform: bool,
        accept: impl FnOnce(&str) -> bool,
    ) -> KeyCaptureOutcome {
        if self.disabled || !self.capturing {
            return KeyCaptureOutcome::Ignored;
        }

        let lower = key.to_ascii_lowercase();
        if lower == "escape" && !ctrl && !alt && !shift && !platform {
            self.capturing = false;
            return KeyCaptureOutcome::Cancelled;
        }

        let is_modifier_only = matches!(
            lower.as_str(),
            "control" | "ctrl" | "alt" | "shift" | "super" | "meta" | "platform"
        );
        if is_modifier_only {
            if !self.allow_standalone_modifier {
                return KeyCaptureOutcome::Ignored;
            }
            let formatted = match lower.as_str() {
                "control" | "ctrl" => "Ctrl".to_string(),
                "alt" => "Alt".to_string(),
                _ => return KeyCaptureOutcome::Ignored,
            };
            if !accept(&formatted) {
                return KeyCaptureOutcome::Ignored;
            }
            self.combo = Some(formatted.clone());
            self.capturing = false;
            return KeyCaptureOutcome::Captured(formatted);
        }

        let Some(main_key) = normalize_key_name(key) else {
            return KeyCaptureOutcome::Ignored;
        };

        let mut parts = Vec::with_capacity(5);
        if ctrl {
            parts.push("Ctrl".to_string());
        }
        if alt {
            parts.push("Alt".to_string());
        }
        if shift {
            parts.push("Shift".to_string());
        }
        if platform {
            parts.push("Super".to_string());
        }
        parts.push(main_key);

        let formatted = parts.join("+");
        if !accept(&formatted) {
            return KeyCaptureOutcome::Ignored;
        }
        self.combo = Some(formatted.clone());
        self.capturing = false;
        KeyCaptureOutcome::Captured(formatted)
    }
}

fn normalize_key_name(key: &str) -> Option<String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let mapped = match lower.as_str() {
        " " | "space" => "Space".to_string(),
        "enter" | "return" => "Enter".to_string(),
        "tab" => "Tab".to_string(),
        "backspace" => "Backspace".to_string(),
        "delete" => "Delete".to_string(),
        "insert" => "Insert".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "pageup" | "prior" | "page_up" => "PageUp".to_string(),
        "pagedown" | "next" | "page_down" => "PageDown".to_string(),
        "up" => "Up".to_string(),
        "down" => "Down".to_string(),
        "left" => "Left".to_string(),
        "right" => "Right".to_string(),
        "add" | "kp_add" | "numadd" => "numadd".to_string(),
        "subtract" | "kp_subtract" | "numsub" => "numsub".to_string(),
        "multiply" | "kp_multiply" | "nummult" => "nummult".to_string(),
        "divide" | "kp_divide" | "numdiv" => "numdiv".to_string(),
        "decimal" | "kp_decimal" | "separator" | "kp_separator" | "numdec" => "numdec".to_string(),
        "capslock" | "caps_lock" => "CapsLock".to_string(),
        "numlock" | "num_lock" => "NumLock".to_string(),
        "scrolllock" | "scroll_lock" => "ScrollLock".to_string(),
        "printscreen" | "print" | "sys_req" => "PrintScreen".to_string(),
        "'" | "\"" => "\"".to_string(),
        "volumeup" | "xf86audioraisevolume" => "VolumeUp".to_string(),
        "volumedown" | "xf86audiolowervolume" => "VolumeDown".to_string(),
        "volumemute" | "xf86audiomute" => "VolumeMute".to_string(),
        "mediaplaypause" | "xf86audioplay" | "xf86audiopause" => "MediaPlayPause".to_string(),
        "mediastop" | "xf86audiostop" => "MediaStop".to_string(),
        "medianexttrack" | "xf86audionext" => "MediaNextTrack".to_string(),
        "mediaprevioustrack" | "xf86audioprev" => "MediaPreviousTrack".to_string(),
        k if k.starts_with("kp_") && k.len() == 4 && k.as_bytes()[3].is_ascii_digit() => {
            format!("num{}", &k[3..])
        }
        k if k.starts_with("num") && k.len() == 4 && k.as_bytes()[3].is_ascii_digit() => {
            k.to_string()
        }
        k if k.starts_with('f') && k[1..].chars().all(|c| c.is_ascii_digit()) && k.len() > 1 => {
            k.to_ascii_uppercase()
        }
        k if k.chars().count() == 1 => k.to_ascii_uppercase(),
        other => {
            let mut chars = other.chars();
            let first = chars.next()?.to_ascii_uppercase();
            format!("{first}{}", chars.as_str())
        }
    };
    Some(mapped)
}

type ComboCallback = Rc<dyn Fn(Option<String>, &mut Window, &mut App)>;
type CaptureStateCallback = Rc<dyn Fn(bool, &mut Window, &mut App)>;
type ComboAccept = Rc<dyn Fn(&str) -> bool>;

/// Focusable keybind capture field showing the current combo or `"Press keys… (Esc to cancel)"`.
pub struct KeyCapture {
    pub focus_handle: FocusHandle,
    pub model: KeyCaptureModel,
    on_change: Option<ComboCallback>,
    on_capture_change: Option<CaptureStateCallback>,
    accept: Option<ComboAccept>,
}

impl KeyCapture {
    pub fn new(combo: Option<String>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            model: KeyCaptureModel::new(combo),
            on_change: None,
            on_capture_change: None,
            accept: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.model.disabled = disabled;
        self
    }

    pub fn allow_standalone_modifier(mut self, allow: bool) -> Self {
        self.model.allow_standalone_modifier = allow;
        self
    }

    pub fn on_change(
        mut self,
        cb: impl Fn(Option<String>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(cb));
        self
    }

    pub fn on_capture_change(mut self, cb: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_capture_change = Some(Rc::new(cb));
        self
    }

    pub fn accept(mut self, predicate: impl Fn(&str) -> bool + 'static) -> Self {
        self.accept = Some(Rc::new(predicate));
        self
    }

    pub fn combo(&self) -> Option<&str> {
        self.model.combo.as_deref()
    }

    pub fn is_capturing(&self) -> bool {
        self.model.capturing
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) -> bool {
        if self.model.cancel_capture() {
            cx.notify();
            true
        } else {
            false
        }
    }

    fn emit_change(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cb) = &self.on_change {
            let cb = cb.clone();
            cb(self.model.combo.clone(), window, cx);
        }
    }

    fn emit_capture_change(&self, capturing: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cb) = &self.on_capture_change {
            let cb = cb.clone();
            cb(capturing, window, cx);
        }
    }
}

impl Focusable for KeyCapture {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for KeyCapture {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let disabled = self.model.disabled;
        let capturing = self.model.capturing;
        let focused = !disabled && self.focus_handle.is_focused(window);
        let has_combo = self.model.combo.is_some();

        let border_color = if disabled {
            theme::hairline()
        } else if capturing {
            theme::primary()
        } else if focused {
            theme::focus_ring()
        } else {
            theme::border()
        };

        let text_color = if disabled {
            theme::text_muted()
        } else if capturing {
            theme::primary()
        } else if has_combo {
            theme::text()
        } else {
            theme::text_3()
        };

        let mut row = div()
            .id(("pylon-key-capture", cx.entity_id().as_u64()))
            .h(px(34.0))
            .min_w(px(190.0))
            .px(px(10.0))
            .rounded(px(theme::RADIUS_SM))
            .bg(theme::well())
            .border_1()
            .border_color(border_color)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .cursor(if disabled {
                CursorStyle::Arrow
            } else {
                CursorStyle::PointingHand
            });

        if !disabled {
            row = row
                .track_focus(&self.focus_handle)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        let was_capturing = this.model.capturing;
                        if this.model.start_capture() {
                            if !was_capturing {
                                this.emit_capture_change(true, window, cx);
                            }
                            cx.notify();
                        }
                    }),
                )
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    if !this.model.capturing {
                        if !e.is_held && matches!(e.keystroke.key.as_str(), "enter" | "space" | " ")
                        {
                            cx.stop_propagation();
                            if this.model.start_capture() {
                                this.emit_capture_change(true, window, cx);
                                cx.notify();
                            }
                        }
                        return;
                    }
                    cx.stop_propagation();
                    if e.is_held {
                        return;
                    }
                    let mods = e.keystroke.modifiers;
                    let accept = this.accept.clone();
                    match this.model.handle_key_with(
                        &e.keystroke.key,
                        mods.control,
                        mods.alt,
                        mods.shift,
                        mods.platform,
                        |raw| accept.as_ref().is_none_or(|f| f(raw)),
                    ) {
                        KeyCaptureOutcome::Captured(_) => {
                            this.emit_change(window, cx);
                            cx.notify();
                        }
                        KeyCaptureOutcome::Cancelled => {
                            this.emit_capture_change(false, window, cx);
                            cx.notify();
                        }
                        KeyCaptureOutcome::Ignored => {}
                    }
                }));
        }

        row = row.child(
            div()
                .text_size(px(theme::TEXT_SM))
                .font_weight(if has_combo || capturing {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(text_color)
                .child(self.model.display_label().to_string()),
        );

        if has_combo && !capturing && !disabled {
            row = row.child(
                div()
                    .id(("pylon-key-clear", cx.entity_id().as_u64()))
                    .size(px(20.0))
                    .rounded(px(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(|s| s.bg(theme::row_hover()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if this.model.clear() {
                                this.emit_change(window, cx);
                                cx.notify();
                            }
                        }),
                    )
                    .child(Icon::X.render(px(14.0), theme::text_2())),
            );
        }

        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_records_combo_cancels_on_escape_and_clears() {
        let mut m = KeyCaptureModel::new(None);
        assert_eq!(m.display_label(), "Unassigned");
        assert!(m.start_capture());
        assert_eq!(m.display_label(), "Press keys… (Esc to cancel)");

        assert_eq!(
            m.handle_key("control", true, false, false, false),
            KeyCaptureOutcome::Ignored
        );
        assert_eq!(
            m.handle_key("f9", true, false, true, false),
            KeyCaptureOutcome::Captured("Ctrl+Shift+F9".to_string())
        );
        assert!(!m.capturing);
        assert_eq!(m.display_label(), "Ctrl+Shift+F9");

        m.start_capture();
        assert_eq!(
            m.handle_key("escape", false, false, false, false),
            KeyCaptureOutcome::Cancelled
        );
        assert_eq!(m.display_label(), "Ctrl+Shift+F9");

        assert!(m.clear());
        assert_eq!(m.display_label(), "Unassigned");
    }

    #[test]
    fn normalizes_linux_xkb_numpad_lock_and_media_keys_and_respects_accept() {
        let mut m = KeyCaptureModel::new(None);
        for (raw, expected) in [
            ("multiply", "nummult"),
            ("subtract", "numsub"),
            ("add", "numadd"),
            ("divide", "numdiv"),
            ("decimal", "numdec"),
            ("kp_0", "num0"),
            ("num5", "num5"),
            ("caps_lock", "CapsLock"),
            ("num_lock", "NumLock"),
            ("scroll_lock", "ScrollLock"),
            ("print", "PrintScreen"),
            ("'", "\""),
            ("xf86audioraisevolume", "VolumeUp"),
            ("xf86audiolowervolume", "VolumeDown"),
            ("xf86audiomute", "VolumeMute"),
            ("xf86audioplay", "MediaPlayPause"),
            ("xf86audiostop", "MediaStop"),
            ("xf86audionext", "MediaNextTrack"),
            ("xf86audioprev", "MediaPreviousTrack"),
        ] {
            m.start_capture();
            assert_eq!(
                m.handle_key(raw, false, false, false, false),
                KeyCaptureOutcome::Captured(expected.to_string()),
                "raw={raw}"
            );
        }

        // Rejected keys must stay in capture mode without clobbering the previous combo.
        m.combo = Some("nummult".to_string());
        m.start_capture();
        assert_eq!(
            m.handle_key_with("!", false, false, false, false, |_| false),
            KeyCaptureOutcome::Ignored
        );
        assert!(m.capturing);
        assert_eq!(m.combo.as_deref(), Some("nummult"));
    }

    #[gpui::test]
    fn gpui_key_capture_interactive_flow(cx: &mut gpui::TestAppContext) {
        let (field, cx) = cx.add_window_view(|_window, cx| KeyCapture::new(None, cx));
        cx.update(|window, cx| {
            let fh = field.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("enter");
        assert!(field.read_with(cx, |f, _| f.is_capturing()));

        cx.simulate_keystrokes("ctrl-shift-m");
        assert!(!field.read_with(cx, |f, _| f.is_capturing()));
        assert_eq!(
            field
                .read_with(cx, |f, _| f.combo().map(str::to_string))
                .as_deref(),
            Some("Ctrl+Shift+M")
        );

        cx.simulate_keystrokes("space");
        assert!(field.read_with(cx, |f, _| f.is_capturing()));
        cx.simulate_keystrokes("escape");
        assert!(!field.read_with(cx, |f, _| f.is_capturing()));
        assert_eq!(
            field
                .read_with(cx, |f, _| f.combo().map(str::to_string))
                .as_deref(),
            Some("Ctrl+Shift+M")
        );
    }
}
