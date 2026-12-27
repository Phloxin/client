// Keys tab: input mode selector, Wayland/missing-key hints, the Mute/Deafen/Talk captures, and under
// them the tabs' shortcuts (`shortcuts.rs`).

use gpui::{Context, Entity, FontWeight, SharedString, Window, div, prelude::*, px};
use pylon_call_api::{KeyAction, KeyCombo, KeySettings, KeyStatus, StoredInputMode};
use pylon_client_state::{
    Action, Changed,
    text::{key_action_label, key_status_text},
};
use pylon_ui::{
    theme,
    widgets::{Button, ButtonSize, ButtonVariant, KeyCapture, SegmentedChoice, SegmentedOption},
};

use super::{SettingsBackend, row_divider, section_card, setting_row, shortcuts, warning_note};

const WAYLAND_PTT_NOTE: &str = "Some desktops do not report when a key is let go. If you stay audible after letting go, choose Toggle to talk.";
const MISSING_TALK_KEY_NOTE: &str = "Set a key, or nobody will hear you.";

fn combo_for(keys: &KeySettings, action: KeyAction) -> Option<String> {
    let combo = match action {
        KeyAction::Mute => keys.mute.as_ref(),
        KeyAction::Deafen => keys.deafen.as_ref(),
        KeyAction::Talk => keys.talk.as_ref(),
    };
    combo.map(ToString::to_string)
}

fn set_combo(keys: &mut KeySettings, action: KeyAction, combo: Option<KeyCombo>) {
    match action {
        KeyAction::Mute => keys.mute = combo,
        KeyAction::Deafen => keys.deafen = combo,
        KeyAction::Talk => keys.talk = combo,
    }
}

/// Normalizes the `KeyCapture` widget's modifier spelling (`"Super+"`) to `KeyCombo::parse`
/// syntax (`"Meta+"`).
fn parse_captured_combo(raw: &str) -> Option<KeyCombo> {
    if let Some(combo) = KeyCombo::parse(raw) {
        return Some(combo);
    }
    let normalized = raw.replace("Super+", "Meta+");
    KeyCombo::parse(&normalized)
}

/// Keys tab hosting input mode and Mute, Deafen, and Talk key capture controls.
pub(crate) struct KeysTabView {
    backend: SettingsBackend,
    is_wayland: bool,
    mute_capture: Entity<KeyCapture>,
    deafen_capture: Entity<KeyCapture>,
    talk_capture: Entity<KeyCapture>,
}

impl KeysTabView {
    pub(crate) fn new(backend: SettingsBackend, is_wayland: bool, cx: &mut Context<Self>) -> Self {
        let (keys, capturing_key) = {
            let model = backend.model(cx);
            (model.core.settings.keys.clone(), model.ui.capturing_key)
        };

        let make_capture = |action: KeyAction, cx: &mut Context<Self>| {
            let initial = combo_for(&keys, action);
            let backend_cb = backend.clone();
            let backend_cap = backend.clone();
            cx.new(|cx| {
                let mut capture = KeyCapture::new(initial, cx)
                    .accept(|raw| parse_captured_combo(raw).is_some())
                    .on_capture_change(move |capturing, _window, cx| {
                        let current = backend_cap.model(cx).ui.capturing_key;
                        if capturing {
                            if current != Some(action) {
                                backend_cap.act(Action::StartKeyCapture(action), cx);
                            }
                        } else if current == Some(action) {
                            backend_cap.act(Action::CancelKeyCapture, cx);
                        }
                    })
                    .on_change(move |next, _window, cx| match next {
                        Some(raw) => {
                            if let Some(combo) = parse_captured_combo(&raw) {
                                if backend_cb.model(cx).ui.capturing_key == Some(action) {
                                    backend_cb.act(Action::KeyCaptured(combo), cx);
                                } else {
                                    let mut keys = backend_cb.model(cx).core.settings.keys.clone();
                                    set_combo(&mut keys, action, Some(combo));
                                    backend_cb.act(Action::SetKeys(keys), cx);
                                }
                            } else if backend_cb.model(cx).ui.capturing_key == Some(action) {
                                backend_cb.act(Action::CancelKeyCapture, cx);
                            }
                        }
                        None => {
                            backend_cb.act(Action::ClearKey(action), cx);
                        }
                    });
                capture.model.capturing = capturing_key == Some(action);
                capture
            })
        };

        let mute_capture = make_capture(KeyAction::Mute, cx);
        let deafen_capture = make_capture(KeyAction::Deafen, cx);
        let talk_capture = make_capture(KeyAction::Talk, cx);

        backend.subscribe(cx, |this, changed, cx| {
            if changed.intersects(Changed::SETTINGS) {
                this.sync_from_model(cx);
                cx.notify();
            }
        });

        Self {
            backend,
            is_wayland,
            mute_capture,
            deafen_capture,
            talk_capture,
        }
    }

    fn sync_from_model(&mut self, cx: &mut Context<Self>) {
        let (keys, capturing_key) = {
            let model = self.backend.model(cx);
            (model.core.settings.keys.clone(), model.ui.capturing_key)
        };
        for (action, entity) in [
            (KeyAction::Mute, &self.mute_capture),
            (KeyAction::Deafen, &self.deafen_capture),
            (KeyAction::Talk, &self.talk_capture),
        ] {
            let desired = combo_for(&keys, action);
            let desired_capturing = capturing_key == Some(action);
            entity.update(cx, |field, cx| {
                let mut dirty = false;
                if field.model.capturing != desired_capturing {
                    field.model.capturing = desired_capturing;
                    dirty = true;
                }
                if !field.model.capturing && field.model.combo != desired {
                    field.model.combo = desired;
                    dirty = true;
                }
                if dirty {
                    cx.notify();
                }
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn capture_entity(&self, action: KeyAction) -> Entity<KeyCapture> {
        match action {
            KeyAction::Mute => self.mute_capture.clone(),
            KeyAction::Deafen => self.deafen_capture.clone(),
            KeyAction::Talk => self.talk_capture.clone(),
        }
    }

    fn render_key_row(
        &self,
        action: KeyAction,
        description: &'static str,
        capture: Entity<KeyCapture>,
        status: &KeyStatus,
    ) -> gpui::AnyElement {
        let label = key_action_label(action);
        let status_text = key_status_text(status);
        let is_refused = matches!(status, KeyStatus::Refused);
        let is_warning = matches!(
            status,
            KeyStatus::Duplicate(_)
                | KeyStatus::Refused
                | KeyStatus::NoPortal
                | KeyStatus::Failed(_)
        );

        let retry_btn = is_refused.then(|| {
            let backend_retry = self.backend.clone();
            let id = match action {
                KeyAction::Mute => "settings-key-retry-mute",
                KeyAction::Deafen => "settings-key-retry-deafen",
                KeyAction::Talk => "settings-key-retry-talk",
            };
            Button::new(id, "Try again")
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .on_click(move |_, cx| {
                    backend_retry.act(Action::RetryKey(action), cx);
                })
        });

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(theme::SPACE_4))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_BASE))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_SM))
                                    .text_color(theme::text_3())
                                    .child(description),
                            ),
                    )
                    .child(div().flex_none().child(capture)),
            )
            .children((!status_text.is_empty()).then(|| {
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .text_size(px(theme::TEXT_SM))
                            .text_color(if is_warning {
                                theme::warning()
                            } else {
                                theme::text_3()
                            })
                            .child(SharedString::from(status_text)),
                    )
                    .children(retry_btn)
            }))
            .into_any_element()
    }
}

impl Render for KeysTabView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (input_mode, key_statuses, missing_talk_key) = {
            let model = self.backend.model(cx);
            (
                model.core.settings.audio.input_mode,
                model.host.keys.clone(),
                model.needs_talk_key_warning(),
            )
        };

        let mode_index = match input_mode {
            StoredInputMode::VoiceActivity => 0,
            StoredInputMode::PushToTalk => 1,
            StoredInputMode::ToggleToTalk => 2,
        };

        let backend_mode = self.backend.clone();
        let mut input_mode_items: Vec<gpui::AnyElement> = vec![
            setting_row(
                "Input mode",
                Some(SharedString::from(
                    "Choose how your microphone turns on during a call.",
                )),
                false,
                div()
                    .debug_selector(|| "settings-input-mode".to_owned())
                    .child(
                        SegmentedChoice::new(
                            "settings-input-mode",
                            vec![
                                SegmentedOption::new("voice", "Voice activity"),
                                SegmentedOption::new("ptt", "Push to talk"),
                                SegmentedOption::new("toggle", "Toggle to talk"),
                            ],
                            mode_index,
                        )
                        .on_change(move |_, id, _, cx| {
                            let mut audio = backend_mode.model(cx).core.settings.audio.clone();
                            audio.input_mode = match id {
                                "ptt" => StoredInputMode::PushToTalk,
                                "toggle" => StoredInputMode::ToggleToTalk,
                                _ => StoredInputMode::VoiceActivity,
                            };
                            backend_mode.act(Action::SetAudio(audio), cx);
                        }),
                    ),
            )
            .into_any_element(),
        ];

        if self.is_wayland && input_mode == StoredInputMode::PushToTalk {
            input_mode_items.push(warning_note(WAYLAND_PTT_NOTE).into_any_element());
        }
        if missing_talk_key {
            input_mode_items.push(warning_note(MISSING_TALK_KEY_NOTE).into_any_element());
        }

        let status_for = |action: KeyAction| {
            key_statuses
                .get(&action)
                .cloned()
                .unwrap_or(KeyStatus::Unassigned)
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .child(section_card("Input mode", input_mode_items))
            .child(section_card(
                "Shortcuts",
                [
                    self.render_key_row(
                        KeyAction::Mute,
                        "Toggle your microphone on or off.",
                        self.mute_capture.clone(),
                        &status_for(KeyAction::Mute),
                    ),
                    row_divider().into_any_element(),
                    self.render_key_row(
                        KeyAction::Deafen,
                        "Toggle your microphone and call audio together.",
                        self.deafen_capture.clone(),
                        &status_for(KeyAction::Deafen),
                    ),
                    row_divider().into_any_element(),
                    self.render_key_row(
                        KeyAction::Talk,
                        "Used by Push to talk and Toggle to talk modes.",
                        self.talk_capture.clone(),
                        &status_for(KeyAction::Talk),
                    ),
                ],
            ))
            .child(shortcuts::render(&self.backend, cx))
    }
}
