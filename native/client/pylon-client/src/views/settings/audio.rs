// Audio tab (Playback, Microphone, Streams) and the isolated 25 Hz microphone level meter entity.

use gpui::{Context, Entity, FontWeight, SharedString, Window, div, prelude::*, px};
use pylon_call_api::{
    Cue, DeviceEntry, StoredEchoReference, StoredNoiseSuppression, StoredProfile,
};
use pylon_client_state::{
    Action, Changed,
    text::{DeviceKind, device_trouble_text, mic_test_status_text},
};
use pylon_ui::{
    Icon, theme,
    widgets::{
        Button, ButtonSize, ButtonVariant, Select, SelectModel, SelectOption, Slider, SliderModel,
        SliderStyle, Toggle,
    },
};

use super::{
    SettingsBackend, row_divider, section_card, setting_row, slider_with_readout, stacked_row,
    warning_note,
};

const LEVEL_FLOOR_DBFS: f32 = -60.0;
const LEVEL_CEILING_DBFS: f32 = -5.0;
const LEVEL_SPAN_DBFS: f32 = LEVEL_CEILING_DBFS - LEVEL_FLOOR_DBFS;
const DEFAULT_GATE_THRESHOLD: f32 = 15.0;

const NS_RNNOISE_ID: &str = "rnnoise";
const NS_STANDARD_ID: &str = "standard";
const NS_OFF_ID: &str = "off";

const ECHO_OWN_ID: &str = "own";
const ECHO_LOOPBACK_ID: &str = "loopback";

/// Converts a 0..=100 capture-scale level or threshold to dBFS (-60 to -5 dBFS).
pub(crate) fn scale_to_dbfs(value: f32) -> f32 {
    LEVEL_FLOOR_DBFS + (value.clamp(0.0, 100.0) / 100.0) * LEVEL_SPAN_DBFS
}

/// Formats a dBFS readout using a true minus sign for tabular alignment.
pub(crate) fn format_dbfs(value: f32) -> String {
    let rounded = scale_to_dbfs(value).round() as i32;
    if rounded < 0 {
        format!("\u{2212}{} dBFS", rounded.abs())
    } else {
        format!("{rounded} dBFS")
    }
}

/// Builds device dropdown options starting with `"default"` followed by live device entries.
fn device_options(entries: &[DeviceEntry]) -> Vec<SelectOption> {
    let default_name = entries
        .iter()
        .find(|d| d.is_default)
        .map(|d| d.name.as_str());
    let default_label = match default_name {
        Some(name) if !name.is_empty() => format!("Default ({name})"),
        _ => "Default".to_string(),
    };
    let mut options = vec![SelectOption::new("default", default_label)];
    for entry in entries {
        if entry.id == "default" {
            continue;
        }
        options.push(SelectOption::new(entry.id.clone(), entry.name.clone()));
    }
    options
}

fn noise_suppression_options() -> Vec<SelectOption> {
    vec![
        SelectOption::new(NS_RNNOISE_ID, "AI (recommended)"),
        SelectOption::new(NS_STANDARD_ID, "Standard"),
        SelectOption::new(NS_OFF_ID, "Off"),
    ]
}

fn noise_suppression_id(ns: StoredNoiseSuppression) -> &'static str {
    match ns {
        StoredNoiseSuppression::Rnnoise => NS_RNNOISE_ID,
        StoredNoiseSuppression::Standard => NS_STANDARD_ID,
        StoredNoiseSuppression::Off => NS_OFF_ID,
    }
}

fn noise_suppression_from_id(id: &str) -> StoredNoiseSuppression {
    match id {
        NS_STANDARD_ID => StoredNoiseSuppression::Standard,
        NS_OFF_ID => StoredNoiseSuppression::Off,
        _ => StoredNoiseSuppression::Rnnoise,
    }
}

fn echo_reference_options() -> Vec<SelectOption> {
    vec![
        SelectOption::new(ECHO_OWN_ID, "What Pylon plays"),
        SelectOption::new(ECHO_LOOPBACK_ID, "Everything this computer plays"),
    ]
}

fn echo_reference_id(reference: StoredEchoReference) -> &'static str {
    match reference {
        StoredEchoReference::Own => ECHO_OWN_ID,
        StoredEchoReference::Loopback => ECHO_LOOPBACK_ID,
    }
}

fn echo_reference_from_id(id: &str) -> StoredEchoReference {
    match id {
        ECHO_LOOPBACK_ID => StoredEchoReference::Loopback,
        _ => StoredEchoReference::Own,
    }
}

/// Live microphone meter and voice-gate threshold control.
///
/// Subscribes only to `Changed::METER | Changed::SETTINGS` so 25 Hz level updates never notify
/// or repaint the surrounding settings page.
pub(crate) struct MicMeterView {
    backend: SettingsBackend,
    gate_slider: Entity<Slider>,
    #[cfg(test)]
    pub(crate) notify_count: std::rc::Rc<std::cell::Cell<usize>>,
    #[cfg(test)]
    pub(crate) render_count: std::rc::Rc<std::cell::Cell<usize>>,
}

impl MicMeterView {
    pub(crate) fn new(backend: SettingsBackend, cx: &mut Context<Self>) -> Self {
        let (initial_threshold, initial_level, initial_hifi) = {
            let model = backend.model(cx);
            let audio = &model.core.settings.audio;
            (
                audio.gate_threshold,
                (model.core.mic_level.level / 100.0).clamp(0.0, 1.0),
                audio.profile == StoredProfile::Hifi,
            )
        };

        let backend_gate = backend.clone();
        let gate_slider = cx.new(|cx| {
            Slider::new(
                SliderModel::new(0.0, 100.0, 1.0, initial_threshold, DEFAULT_GATE_THRESHOLD)
                    .with_wheel_step(2.0)
                    .with_disabled(initial_hifi),
                cx,
            )
            .style(SliderStyle::Gate)
            .live_level(Some(initial_level))
            .on_change(move |value, _window, cx| {
                let mut audio = backend_gate.model(cx).core.settings.audio.clone();
                audio.gate_threshold = value;
                backend_gate.act(Action::SetAudio(audio), cx);
            })
        });

        #[cfg(test)]
        let notify_count = std::rc::Rc::new(std::cell::Cell::new(0));
        #[cfg(test)]
        let notify_clone = notify_count.clone();

        backend.subscribe(cx, move |this, changed, cx| {
            if !changed.intersects(Changed::METER | Changed::SETTINGS) {
                return;
            }
            #[cfg(test)]
            notify_clone.set(notify_clone.get() + 1);
            let (level_frac, threshold, is_hifi) = {
                let model = this.backend.model(cx);
                let audio = &model.core.settings.audio;
                (
                    (model.core.mic_level.level / 100.0).clamp(0.0, 1.0),
                    audio.gate_threshold,
                    audio.profile == StoredProfile::Hifi,
                )
            };
            let settings_changed = changed.intersects(Changed::SETTINGS);
            this.gate_slider.update(cx, |slider, cx| {
                let mut dirty = false;
                if (slider.live_level.unwrap_or(-1.0) - level_frac).abs() > 1e-4 {
                    slider.live_level = Some(level_frac);
                    dirty = true;
                }
                if settings_changed {
                    if slider.model.disabled != is_hifi {
                        slider.model.disabled = is_hifi;
                        dirty = true;
                    }
                    if (slider.model.value - threshold).abs() > 1e-4 {
                        slider.model.value = slider.model.snap_and_clamp(threshold);
                        dirty = true;
                    }
                }
                if dirty {
                    cx.notify();
                }
            });
            cx.notify();
        });

        Self {
            backend,
            gate_slider,
            #[cfg(test)]
            notify_count,
            #[cfg(test)]
            render_count: std::rc::Rc::new(std::cell::Cell::new(0)),
        }
    }

    #[cfg(test)]
    pub(crate) fn gate_slider(&self) -> Entity<Slider> {
        self.gate_slider.clone()
    }
}

impl Render for MicMeterView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        self.render_count.set(self.render_count.get() + 1);

        let (level, gate_open, gate_enabled, is_hifi, threshold, mic_test_active) = {
            let model = self.backend.model(cx);
            let audio = &model.core.settings.audio;
            (
                model.core.mic_level.level,
                model.core.mic_level.gate_open,
                audio.gate,
                audio.profile == StoredProfile::Hifi,
                audio.gate_threshold,
                model.ui.mic_test_active,
            )
        };

        let effective_gate = gate_enabled && !is_hifi;
        let status_text = mic_test_status_text(effective_gate, gate_open);
        let status_color = if !effective_gate {
            theme::text_2()
        } else if gate_open {
            theme::success()
        } else {
            theme::warning()
        };

        let threshold_readout = format_dbfs(threshold);
        let live_readout = format_dbfs(level);

        div()
            .id("settings-mic-meter")
            .w_full()
            .p(px(theme::SPACE_3))
            .rounded(px(theme::RADIUS_MD))
            .bg(theme::well())
            .border_1()
            .border_color(theme::border())
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(theme::TEXT_SM))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_hifi {
                                theme::text_muted()
                            } else {
                                theme::text_2()
                            })
                            .child("Input level & voice gate"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme::SPACE_3))
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_XS))
                                    .font_features(theme::tabular_nums())
                                    .text_color(theme::text_3())
                                    .child(format!("Level: {live_readout}")),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_XS))
                                    .font_weight(FontWeight::MEDIUM)
                                    .font_features(theme::tabular_nums())
                                    .text_color(if is_hifi {
                                        theme::text_muted()
                                    } else {
                                        theme::primary()
                                    })
                                    .child(format!("Gate: {threshold_readout}")),
                            ),
                    ),
            )
            .child(self.gate_slider.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(theme::TEXT_XS))
                    .font_features(theme::tabular_nums())
                    .text_color(theme::text_3())
                    .child("−60 dBFS")
                    .children(mic_test_active.then(|| {
                        div()
                            .px(px(theme::SPACE_2))
                            .py(px(2.0))
                            .rounded(px(theme::RADIUS_SM))
                            .bg(theme::surface())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(status_color)
                            .child(status_text)
                    }))
                    .child("−5 dBFS"),
            )
    }
}

/// Audio tab hosting Playback, Microphone, and Streams controls.
/// Subscribes only to `Changed::SETTINGS`; 25 Hz level events go directly to `MicMeterView`.
pub(crate) struct AudioTabView {
    backend: SettingsBackend,
    output_select: Entity<Select>,
    output_volume: Entity<Slider>,
    sounds_volume: Entity<Slider>,
    input_select: Entity<Select>,
    mic_meter: Entity<MicMeterView>,
    noise_suppression_select: Entity<Select>,
    echo_reference_select: Entity<Select>,
    attenuation_amount: Entity<Slider>,
    #[cfg(test)]
    pub(crate) notify_count: std::rc::Rc<std::cell::Cell<usize>>,
}

impl AudioTabView {
    pub(crate) fn new(backend: SettingsBackend, cx: &mut Context<Self>) -> Self {
        let (audio, sounds, devices) = {
            let model = backend.model(cx);
            (
                model.core.settings.audio.clone(),
                model.core.settings.sounds.clone(),
                model.core.devices.clone(),
            )
        };
        let is_hifi = audio.profile == StoredProfile::Hifi;

        let backend_out = backend.clone();
        let output_select = cx.new(|cx| {
            let model = SelectModel::new(
                device_options(&devices.outputs),
                Some(audio.output_device.clone()),
            );
            Select::new(model, cx).on_change(move |id, _window, cx| {
                let mut audio = backend_out.model(cx).core.settings.audio.clone();
                audio.output_device = id.to_owned();
                backend_out.act(Action::SetAudio(audio), cx);
            })
        });

        let backend_out_vol = backend.clone();
        let output_volume = cx.new(|cx| {
            let pct = (audio.master_volume.clamp(0.0, 1.0) * 100.0).round();
            Slider::new(
                SliderModel::new(0.0, 100.0, 1.0, pct, 100.0).with_wheel_step(5.0),
                cx,
            )
            .on_change(move |value, _window, cx| {
                let mut audio = backend_out_vol.model(cx).core.settings.audio.clone();
                audio.master_volume = (value / 100.0).clamp(0.0, 1.0);
                backend_out_vol.act(Action::SetAudio(audio), cx);
            })
        });

        let backend_snd_vol = backend.clone();
        let sounds_volume = cx.new(|cx| {
            let pct = (sounds.volume.clamp(0.0, 1.0) * 100.0).round();
            Slider::new(
                SliderModel::new(0.0, 100.0, 1.0, pct, 50.0)
                    .with_wheel_step(5.0)
                    .with_disabled(!sounds.on),
                cx,
            )
            .on_change(move |value, _window, cx| {
                let mut sounds = backend_snd_vol.model(cx).core.settings.sounds.clone();
                sounds.volume = (value / 100.0).clamp(0.0, 1.0);
                backend_snd_vol.act(Action::SetSounds(sounds), cx);
            })
        });

        let backend_in = backend.clone();
        let input_select = cx.new(|cx| {
            let model = SelectModel::new(
                device_options(&devices.inputs),
                Some(audio.input_device.clone()),
            );
            Select::new(model, cx).on_change(move |id, _window, cx| {
                let mut audio = backend_in.model(cx).core.settings.audio.clone();
                audio.input_device = id.to_owned();
                backend_in.act(Action::SetAudio(audio), cx);
            })
        });

        let mic_meter = cx.new(|cx| MicMeterView::new(backend.clone(), cx));

        let backend_ns = backend.clone();
        let noise_suppression_select = cx.new(|cx| {
            let model = SelectModel::new(
                noise_suppression_options(),
                Some(noise_suppression_id(audio.noise_suppression).to_owned()),
            )
            .with_disabled(is_hifi);
            Select::new(model, cx).on_change(move |id, _window, cx| {
                let mut audio = backend_ns.model(cx).core.settings.audio.clone();
                audio.noise_suppression = noise_suppression_from_id(id);
                backend_ns.act(Action::SetAudio(audio), cx);
            })
        });

        let backend_echo = backend.clone();
        let echo_reference_select = cx.new(|cx| {
            let model = SelectModel::new(
                echo_reference_options(),
                Some(echo_reference_id(audio.echo_reference).to_owned()),
            )
            .with_disabled(is_hifi || !audio.echo_cancellation);
            Select::new(model, cx).on_change(move |id, _window, cx| {
                let mut audio = backend_echo.model(cx).core.settings.audio.clone();
                audio.echo_reference = echo_reference_from_id(id);
                backend_echo.act(Action::SetAudio(audio), cx);
            })
        });

        let backend_attn = backend.clone();
        let attenuation_amount = cx.new(|cx| {
            Slider::new(
                SliderModel::new(0.0, 100.0, 1.0, audio.attenuation.amount, 50.0)
                    .with_wheel_step(5.0)
                    .with_disabled(!audio.attenuation.enabled),
                cx,
            )
            .on_change(move |value, _window, cx| {
                let mut audio = backend_attn.model(cx).core.settings.audio.clone();
                audio.attenuation.amount = value;
                backend_attn.act(Action::SetAudio(audio), cx);
            })
        });

        #[cfg(test)]
        let notify_count = std::rc::Rc::new(std::cell::Cell::new(0));
        #[cfg(test)]
        let notify_clone = notify_count.clone();

        backend.subscribe(cx, move |this, changed, cx| {
            if changed.intersects(Changed::SETTINGS) {
                #[cfg(test)]
                notify_clone.set(notify_clone.get() + 1);
                this.sync_from_model(cx);
                cx.notify();
            }
        });

        Self {
            backend,
            output_select,
            output_volume,
            sounds_volume,
            input_select,
            mic_meter,
            noise_suppression_select,
            echo_reference_select,
            attenuation_amount,
            #[cfg(test)]
            notify_count,
        }
    }

    fn sync_from_model(&mut self, cx: &mut Context<Self>) {
        let (audio, sounds, devices) = {
            let model = self.backend.model(cx);
            (
                model.core.settings.audio.clone(),
                model.core.settings.sounds.clone(),
                model.core.devices.clone(),
            )
        };
        let is_hifi = audio.profile == StoredProfile::Hifi;

        self.output_select.update(cx, |sel, cx| {
            sel.model.set_options(device_options(&devices.outputs));
            sel.model.selected_id = Some(audio.output_device.clone());
            cx.notify();
        });
        self.output_volume.update(cx, |sl, cx| {
            let pct = (audio.master_volume.clamp(0.0, 1.0) * 100.0).round();
            if sl.model.set_value(pct) {
                cx.notify();
            }
        });
        self.sounds_volume.update(cx, |sl, cx| {
            sl.model.disabled = !sounds.on;
            let pct = (sounds.volume.clamp(0.0, 1.0) * 100.0).round();
            sl.model.value = sl.model.snap_and_clamp(pct);
            cx.notify();
        });
        self.input_select.update(cx, |sel, cx| {
            sel.model.set_options(device_options(&devices.inputs));
            sel.model.selected_id = Some(audio.input_device.clone());
            cx.notify();
        });
        self.noise_suppression_select.update(cx, |sel, cx| {
            sel.model.disabled = is_hifi;
            sel.model.selected_id = Some(noise_suppression_id(audio.noise_suppression).to_owned());
            if is_hifi {
                sel.model.close();
            }
            cx.notify();
        });
        self.echo_reference_select.update(cx, |sel, cx| {
            let disabled = is_hifi || !audio.echo_cancellation;
            sel.model.disabled = disabled;
            sel.model.selected_id = Some(echo_reference_id(audio.echo_reference).to_owned());
            if disabled {
                sel.model.close();
            }
            cx.notify();
        });
        self.attenuation_amount.update(cx, |sl, cx| {
            sl.model.disabled = !audio.attenuation.enabled;
            sl.model.value = sl.model.snap_and_clamp(audio.attenuation.amount);
            cx.notify();
        });
    }

    #[cfg(test)]
    pub(crate) fn mic_meter(&self) -> Entity<MicMeterView> {
        self.mic_meter.clone()
    }
    #[cfg(test)]
    pub(crate) fn output_volume(&self) -> Entity<Slider> {
        self.output_volume.clone()
    }
    #[cfg(test)]
    pub(crate) fn sounds_volume(&self) -> Entity<Slider> {
        self.sounds_volume.clone()
    }
    #[cfg(test)]
    pub(crate) fn output_select(&self) -> Entity<Select> {
        self.output_select.clone()
    }
    #[cfg(test)]
    pub(crate) fn input_select(&self) -> Entity<Select> {
        self.input_select.clone()
    }
    #[cfg(test)]
    pub(crate) fn noise_suppression_select(&self) -> Entity<Select> {
        self.noise_suppression_select.clone()
    }
    #[cfg(test)]
    pub(crate) fn echo_reference_select(&self) -> Entity<Select> {
        self.echo_reference_select.clone()
    }
    #[cfg(test)]
    pub(crate) fn attenuation_amount(&self) -> Entity<Slider> {
        self.attenuation_amount.clone()
    }
}

impl Render for AudioTabView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (audio, sounds, input_trouble, output_trouble, mic_test_active) = {
            let model = self.backend.model(cx);
            (
                model.core.settings.audio.clone(),
                model.core.settings.sounds.clone(),
                model.core.devices.input_trouble.clone(),
                model.core.devices.output_trouble.clone(),
                model.ui.mic_test_active,
            )
        };
        let is_hifi = audio.profile == StoredProfile::Hifi;
        let out_pct = format!(
            "{:.0}%",
            (audio.master_volume.clamp(0.0, 1.0) * 100.0).round()
        );
        let snd_pct = format!("{:.0}%", (sounds.volume.clamp(0.0, 1.0) * 100.0).round());
        let attn_pct = format!("{:.0}%", audio.attenuation.amount.round());

        // Playback section
        let mut playback_items: Vec<gpui::AnyElement> = vec![
            stacked_row("Output device", None, false, self.output_select.clone())
                .into_any_element(),
        ];
        if let Some(ref trouble) = output_trouble {
            playback_items.push(
                warning_note(device_trouble_text(trouble, DeviceKind::Output)).into_any_element(),
            );
        }
        playback_items.push(row_divider().into_any_element());
        playback_items.push(
            setting_row(
                "Output volume",
                Some(SharedString::from("Overall call playback loudness.")),
                false,
                slider_with_readout(self.output_volume.clone(), out_pct, false),
            )
            .into_any_element(),
        );
        playback_items.push(row_divider().into_any_element());

        let backend_sounds_toggle = self.backend.clone();
        playback_items.push(
            Toggle::new("settings-call-sounds", sounds.on)
                .label("Call sounds")
                .description("Play join, leave, mute, and incoming call chimes.")
                .on_change(move |on, _, cx| {
                    let mut sounds = backend_sounds_toggle.model(cx).core.settings.sounds.clone();
                    sounds.on = on;
                    backend_sounds_toggle.act(Action::SetSounds(sounds), cx);
                })
                .into_any_element(),
        );

        let backend_preview = self.backend.clone();
        playback_items.push(
            setting_row(
                "Call sounds volume",
                None,
                !sounds.on,
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_3))
                    .child(
                        Button::new("settings-cue-preview", "Preview")
                            .icon(Icon::PlayerPlayFilled)
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Sm)
                            .disabled(!sounds.on)
                            .on_click(move |_, cx| {
                                backend_preview.act(Action::PreviewCue(Cue::SomeoneJoined), cx);
                            }),
                    )
                    .child(slider_with_readout(
                        self.sounds_volume.clone(),
                        snd_pct,
                        !sounds.on,
                    )),
            )
            .into_any_element(),
        );

        // Microphone section
        let mut mic_items: Vec<gpui::AnyElement> = vec![
            stacked_row("Input device", None, false, self.input_select.clone()).into_any_element(),
        ];
        if let Some(ref trouble) = input_trouble {
            mic_items.push(
                warning_note(device_trouble_text(trouble, DeviceKind::Input)).into_any_element(),
            );
        }
        mic_items.push(self.mic_meter.clone().into_any_element());

        let backend_test = self.backend.clone();
        mic_items.push(
            setting_row(
                "Microphone test",
                Some(SharedString::from(
                    "Hear your processed microphone audio to check levels and gate threshold.",
                )),
                false,
                Button::new(
                    "settings-mic-test",
                    if mic_test_active { "Stop" } else { "Test Mic" },
                )
                .variant(if mic_test_active {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Secondary
                })
                .size(ButtonSize::Sm)
                .on_click(move |_, cx| {
                    backend_test.act(Action::ToggleMicTest, cx);
                }),
            )
            .into_any_element(),
        );
        mic_items.push(row_divider().into_any_element());

        let backend_gate = self.backend.clone();
        mic_items.push(
            Toggle::new("settings-voice-gate", audio.gate)
                .label("Voice gate")
                .description("Only transmit when input rises above the gate marker.")
                .disabled(is_hifi)
                .on_change(move |on, _, cx| {
                    let mut audio = backend_gate.model(cx).core.settings.audio.clone();
                    audio.gate = on;
                    backend_gate.act(Action::SetAudio(audio), cx);
                })
                .into_any_element(),
        );

        mic_items.push(
            setting_row(
                "Noise suppression",
                Some(SharedString::from(
                    "Reduce background hum and steady noise.",
                )),
                is_hifi,
                div()
                    .w(px(230.0))
                    .child(self.noise_suppression_select.clone()),
            )
            .into_any_element(),
        );

        let backend_ec = self.backend.clone();
        mic_items.push(
            Toggle::new("settings-echo-cancel", audio.echo_cancellation)
                .label("Echo cancellation")
                .description("Suppress speaker output picked up by your microphone.")
                .disabled(is_hifi)
                .on_change(move |on, _, cx| {
                    let mut audio = backend_ec.model(cx).core.settings.audio.clone();
                    audio.echo_cancellation = on;
                    backend_ec.act(Action::SetAudio(audio), cx);
                })
                .into_any_element(),
        );

        mic_items.push(
            setting_row(
                "Echo cancellation reference",
                None,
                is_hifi || !audio.echo_cancellation,
                div().w(px(260.0)).child(self.echo_reference_select.clone()),
            )
            .into_any_element(),
        );

        let backend_agc = self.backend.clone();
        mic_items.push(
            Toggle::new("settings-agc", audio.gain_control)
                .label("Automatic gain")
                .description("Keep speaking volume steady automatically.")
                .disabled(is_hifi)
                .on_change(move |on, _, cx| {
                    let mut audio = backend_agc.model(cx).core.settings.audio.clone();
                    audio.gain_control = on;
                    backend_agc.act(Action::SetAudio(audio), cx);
                })
                .into_any_element(),
        );
        mic_items.push(row_divider().into_any_element());

        let backend_hifi = self.backend.clone();
        mic_items.push(
            Toggle::new("settings-hifi", is_hifi)
                .label("Hi-Fi voice")
                .description(
                    "Bypass voice gate, noise suppression, echo cancellation, and automatic gain.",
                )
                .on_change(move |on, _, cx| {
                    let mut audio = backend_hifi.model(cx).core.settings.audio.clone();
                    audio.profile = if on {
                        StoredProfile::Hifi
                    } else {
                        StoredProfile::Speech
                    };
                    backend_hifi.act(Action::SetAudio(audio), cx);
                })
                .into_any_element(),
        );

        // Streams (attenuation) section
        let attn = audio.attenuation;
        let backend_attn_on = self.backend.clone();
        let backend_attn_others = self.backend.clone();
        let backend_attn_self = self.backend.clone();
        let stream_items: Vec<gpui::AnyElement> = vec![
            Toggle::new("settings-attn-enabled", attn.enabled)
                .label("Attenuation")
                .description("Lower screen share audio while people speak.")
                .on_change(move |on, _, cx| {
                    let mut audio = backend_attn_on.model(cx).core.settings.audio.clone();
                    audio.attenuation.enabled = on;
                    backend_attn_on.act(Action::SetAudio(audio), cx);
                })
                .into_any_element(),
            setting_row(
                "Amount",
                Some(SharedString::from("How much to lower stream audio.")),
                !attn.enabled,
                slider_with_readout(self.attenuation_amount.clone(), attn_pct, !attn.enabled),
            )
            .into_any_element(),
            Toggle::new("settings-attn-others", attn.others)
                .label("When others speak")
                .disabled(!attn.enabled)
                .on_change(move |on, _, cx| {
                    let mut audio = backend_attn_others.model(cx).core.settings.audio.clone();
                    audio.attenuation.others = on;
                    backend_attn_others.act(Action::SetAudio(audio), cx);
                })
                .into_any_element(),
            Toggle::new("settings-attn-self", attn.self_speaking)
                .label("When I speak")
                .disabled(!attn.enabled)
                .on_change(move |on, _, cx| {
                    let mut audio = backend_attn_self.model(cx).core.settings.audio.clone();
                    audio.attenuation.self_speaking = on;
                    backend_attn_self.act(Action::SetAudio(audio), cx);
                })
                .into_any_element(),
        ];

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .child(section_card("Playback", playback_items))
            .child(section_card("Microphone", mic_items))
            .child(section_card("Streams", stream_items))
    }
}
