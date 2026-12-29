// Settings, Notifications: the sound pack and its volume, desktop notifications, the badge and the
// flashing, and for every event its sound (off, on, or heard while deafened too), its banner in the
// window and its desktop notification.
//
// Mounted by the settings page (`settings/mod.rs`) while its tab is the chosen one; made once and
// kept as long as the window. Which rows have a banner or a desktop switch, and what a row says until
// it is changed, are the settings types' to say.
//
// Sends `Action::{SetNotifications, SetSounds, PreviewCue}` and `DeskAction::SendTest`.

use gpui::{AnyElement, Context, Entity, Rgba, SharedString, Window, div, prelude::*, px};
use pylon_call_api::{NotificationRow, NotificationSettings, SoundPack, SoundState};
use pylon_client_state::{Action, Changed, DeskAction};
use pylon_ui::{
    Icon, theme,
    widgets::{
        Button, ButtonSize, ButtonVariant, PylonTooltipExt, Select, SelectModel, SelectOption,
        Slider, SliderModel, Toggle,
    },
};

use super::{
    SettingsBackend,
    audio::Sent,
    notification_rows::{SECTIONS, Section, label},
    row_divider, section_card, setting_row, slider_with_readout,
};
use crate::views::profile::named;

const UNAVAILABLE: &str = "Not available: no notification service was found on this system.";

pub struct NotificationsTabView {
    backend: SettingsBackend,
    pack: Entity<Select>,
    volume: Entity<Slider>,
    sent: Sent,
}

fn pack_id(pack: SoundPack) -> String {
    match pack {
        SoundPack::Default => "default",
        SoundPack::TeamSpeakTts => "tts",
    }
    .to_owned()
}

/// A row's name as part of an element's.
fn row_id(row: NotificationRow) -> String {
    match row {
        NotificationRow::DirectMessage => "direct-message".to_owned(),
        NotificationRow::Mention => "mention".to_owned(),
        NotificationRow::Sound(cue) => format!("{cue:?}").to_lowercase(),
    }
}

/// Changes the notification settings and saves them whole.
fn change(
    backend: &SettingsBackend,
    cx: &mut gpui::App,
    with: impl FnOnce(&mut NotificationSettings),
) {
    let mut settings = backend.model(cx).core.settings.notifications.clone();
    with(&mut settings);
    backend.act(Action::SetNotifications(settings), cx);
}

/// Switches a section on or off. What is pinned stays pinned when it is switched on.
fn switch_section(settings: &mut NotificationSettings, rows: &[NotificationRow], on: bool) {
    for &row in rows {
        let state = match (on, settings.sound_state(row)) {
            (false, _) => SoundState::Off,
            (true, SoundState::Pinned) => SoundState::Pinned,
            (true, _) => SoundState::On,
        };
        settings.sounds.insert(row, state);
    }
}

impl NotificationsTabView {
    #[cfg(test)]
    pub(super) fn volume_slider(&self) -> Entity<Slider> {
        self.volume.clone()
    }

    pub(crate) fn new(backend: SettingsBackend, cx: &mut Context<Self>) -> Self {
        backend.subscribe(cx, |this, changed, cx| {
            if changed.intersects(Changed::SETTINGS) {
                this.follow_model(cx);
                cx.notify();
            }
        });
        let packs = vec![
            SelectOption::new(pack_id(SoundPack::Default), "Default"),
            SelectOption::new(pack_id(SoundPack::TeamSpeakTts), "TeamSpeak TTS"),
        ];
        let on_pack = backend.clone();
        let pack = cx.new(|cx| {
            Select::new(SelectModel::new(packs, None), cx).on_change(move |id, _, cx| {
                let pack = if id == pack_id(SoundPack::TeamSpeakTts) {
                    SoundPack::TeamSpeakTts
                } else {
                    SoundPack::Default
                };
                change(&on_pack, cx, |settings| settings.soundpack = pack);
            })
        });
        let on_volume = backend.clone();
        let this = cx.weak_entity();
        let volume = cx.new(|cx| {
            let model = SliderModel::new(0.0, 100.0, 1.0, 50.0, 50.0).with_wheel_step(5.0);
            Slider::new(model, cx).on_change(move |percent, _, cx| {
                let mut sounds = on_volume.model(cx).core.settings.sounds.clone();
                let volume = (percent / 100.0).clamp(0.0, 1.0);
                let stored = std::mem::replace(&mut sounds.volume, volume);
                let _ = this.update(cx, |this, _| this.sent.send(volume, stored));
                on_volume.act(Action::SetSounds(sounds), cx);
            })
        });
        let mut this = Self {
            backend,
            pack,
            volume,
            sent: Sent::default(),
        };
        this.follow_model(cx);
        this
    }

    fn follow_model(&mut self, cx: &mut Context<Self>) {
        let settings = &self.backend.model(cx).core.settings;
        let pack = pack_id(settings.notifications.soundpack);
        let volume = settings.sounds.volume;
        self.pack
            .update(cx, |select, cx| select.set_selected(Some(pack), cx));
        let dragged = self.sent.is_ahead_of(volume);
        self.volume.update(cx, |slider, cx| {
            if !dragged {
                let percent = (volume.clamp(0.0, 1.0) * 100.0).round();
                slider.model.value = slider.model.snap_and_clamp(percent);
            }
            cx.notify();
        });
    }

    fn render_general(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let m = self.backend.model(cx);
        let settings = &m.core.settings.notifications;
        let volume = m.core.settings.sounds.volume;
        let (available, enabled) = (m.host.notifications, settings.os_enabled);
        let (badge, flash) = (settings.unread_badge, settings.taskbar_flash);
        let test_note = m.chat.test_note.map(|(note, _)| note);

        let percent = format!("{:.0}%", (volume.clamp(0.0, 1.0) * 100.0).round());
        let slider = slider_with_readout(self.volume.clone(), percent, false);
        let switch = |name: &'static str,
                      text: (&'static str, &'static str),
                      on: bool,
                      set: fn(&mut NotificationSettings, bool)| {
            let backend = self.backend.clone();
            let toggle = Toggle::new(name, on)
                .label(text.0)
                .description(text.1)
                .on_change(move |on, _, cx| change(&backend, cx, |settings| set(settings, on)));
            named(name, toggle).into_any_element()
        };

        let (on_test, on_master) = (self.backend.clone(), self.backend.clone());
        let test = Button::new("settings-send-test", "Send test")
            .variant(ButtonVariant::Secondary)
            .size(ButtonSize::Sm)
            .disabled(!available || !enabled)
            .on_click(move |_, cx| on_test.act(Action::Desk(DeskAction::SendTest), cx));
        let master = Toggle::new("settings-os-enabled", available && enabled)
            .disabled(!available)
            .on_change(move |on, _, cx| {
                change(&on_master, cx, |settings| settings.os_enabled = on);
            });
        let desktop = setting_row(
            "Desktop notifications",
            Some(SharedString::from(if available {
                "Show notifications from your system while Pylon isn't focused. Your system's Do \
                 Not Disturb and Focus still apply."
            } else {
                UNAVAILABLE
            })),
            false,
            div()
                .flex()
                .items_center()
                .gap(px(theme::SPACE_3))
                .child(named("settings-send-test", test))
                .child(named("settings-os-enabled", master)),
        );
        // Under the row's words, where it is looked for after a press beside them.
        let note = test_note.map(|note| {
            div()
                .debug_selector(|| "settings-test-note".to_owned())
                .mt(px(-6.0))
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::text_2())
                .child(note)
                .into_any_element()
        });

        let mut items = vec![
            setting_row(
                "Soundpack",
                Some("Which set of sounds to play.".into()),
                false,
                named("settings-soundpack", self.pack.clone()).w(px(200.0)),
            )
            .into_any_element(),
            row_divider().into_any_element(),
            setting_row(
                "Notification Volume",
                Some("Volume for soundpack sounds, separate from the voice output volume.".into()),
                false,
                named("settings-notification-volume", slider),
            )
            .into_any_element(),
            row_divider().into_any_element(),
            desktop.into_any_element(),
        ];
        items.extend(note);
        items.extend([
            row_divider().into_any_element(),
            switch(
                "settings-unread-badge",
                (
                    "Unread badge on the app icon",
                    "Show how many conversations have unread direct messages or mentions.",
                ),
                badge,
                |settings, on| settings.unread_badge = on,
            ),
            row_divider().into_any_element(),
            switch(
                "settings-taskbar-flash",
                (
                    "Flash the taskbar",
                    "Flash Pylon's taskbar button for a direct message, mention, poke or call \
                     while Pylon isn't focused.",
                ),
                flash,
                |settings, on| settings.taskbar_flash = on,
            ),
        ]);
        items
    }

    /// A square button that stands lit while what it switches is on.
    fn glyph_button(
        name: String,
        icon: Icon,
        lit: bool,
        disabled: bool,
    ) -> gpui::Stateful<gpui::Div> {
        let color = if lit {
            theme::primary()
        } else {
            theme::text_3()
        };
        let selector = name.clone();
        div()
            .id(SharedString::from(name))
            .debug_selector(move || selector)
            .size(px(28.0))
            .flex_none()
            .rounded(px(theme::RADIUS_SM))
            .border_1()
            .border_color(if lit {
                theme::primary()
            } else {
                theme::hairline()
            })
            .flex()
            .items_center()
            .justify_center()
            .map(|el| {
                if disabled {
                    el.opacity(0.4)
                } else {
                    el.cursor_pointer().hover(|s| s.bg(theme::surface()))
                }
            })
            .child(icon.render(px(14.0), color))
    }

    fn render_states(
        &self,
        row: NotificationRow,
        state: SoundState,
        pinned_tip: &'static str,
    ) -> AnyElement {
        let segments = [
            (SoundState::Off, "off", Icon::X, "Off", theme::danger()),
            (
                SoundState::On,
                "on",
                Icon::Check,
                "Enabled",
                theme::success(),
            ),
            (
                SoundState::Pinned,
                "pin",
                Icon::Pin,
                pinned_tip,
                theme::primary(),
            ),
        ];
        div()
            .flex_none()
            .rounded(px(theme::RADIUS_SM))
            .border_1()
            .border_color(theme::hairline())
            .overflow_hidden()
            .flex()
            .children(
                segments.map(|(of, name, icon, tip, ground): (_, _, _, _, Rgba)| {
                    let chosen = state == of;
                    let color = match (chosen, of) {
                        (false, _) => theme::text_3(),
                        (true, SoundState::Pinned) => theme::on_primary(),
                        (true, _) => gpui::rgb(0xff_ffff),
                    };
                    let name = format!("sound-{}-{name}", row_id(row));
                    let selector = name.clone();
                    let backend = self.backend.clone();
                    div()
                        .id(SharedString::from(name))
                        .debug_selector(move || selector)
                        .w(px(30.0))
                        .h(px(24.0))
                        .bg(if chosen { ground } else { theme::surface() })
                        // The frame clips to its corners' square: the ends are round of themselves.
                        .map(|el| match of {
                            SoundState::Off => el.rounded_l(px(theme::RADIUS_SM - 1.0)),
                            SoundState::On => el,
                            SoundState::Pinned => el.rounded_r(px(theme::RADIUS_SM - 1.0)),
                        })
                        .when(of != SoundState::Off, |el| {
                            el.border_l_1().border_color(theme::hairline())
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .when(!chosen, |el| el.hover(|s| s.bg(theme::border_light())))
                        .pylon_tooltip(tip)
                        .on_click(move |_, _, cx| {
                            change(&backend, cx, |settings| {
                                settings.sounds.insert(row, of);
                            });
                        })
                        .child(icon.render(px(15.0), color))
                }),
            )
            .into_any_element()
    }

    fn render_row(
        &self,
        row: NotificationRow,
        settings: &NotificationSettings,
        available: bool,
    ) -> AnyElement {
        let id = row_id(row);
        let desktop = settings.os_row(row);
        let preview = match row {
            NotificationRow::Sound(cue) => {
                let backend = self.backend.clone();
                Some(
                    Self::glyph_button(
                        format!("preview-{id}"),
                        Icon::PlayerPlayFilled,
                        false,
                        false,
                    )
                    .pylon_tooltip("Play")
                    .on_click(move |_, _, cx| backend.act(Action::PreviewCue(cue), cx)),
                )
            }
            NotificationRow::DirectMessage | NotificationRow::Mention => None,
        };
        let banner = settings.banner(row).map(|on| {
            let backend = self.backend.clone();
            let icon = if on {
                Icon::BreadFilled
            } else {
                Icon::BreadOff
            };
            Self::glyph_button(format!("banner-{id}"), icon, on, false)
                .pylon_tooltip(if on {
                    "Banner shown — click to hide the toast for this notification"
                } else {
                    "Banner hidden — click to show the toast for this notification"
                })
                .on_click(move |_, _, cx| {
                    change(&backend, cx, |settings| {
                        settings.banners.insert(row, !on);
                    });
                })
        });
        let popup = desktop.map(|on| {
            let backend = self.backend.clone();
            let usable = available && settings.os_enabled;
            let icon = if on {
                Icon::DeviceDesktop
            } else {
                Icon::DeviceDesktopOff
            };
            Self::glyph_button(format!("desktop-{id}"), icon, on, !usable)
                .pylon_tooltip(if !available {
                    UNAVAILABLE
                } else if !settings.os_enabled {
                    "Turn on Desktop notifications above first"
                } else if on {
                    "Desktop notification on — click to turn off"
                } else {
                    "Desktop notification off — click to turn on"
                })
                .when(usable, |el| {
                    el.on_click(move |_, _, cx| {
                        change(&backend, cx, |settings| {
                            settings.os_rows.insert(row, !on);
                        });
                    })
                })
        });
        let pinned_tip = match (row, desktop) {
            (NotificationRow::DirectMessage | NotificationRow::Mention, _) => {
                "Enabled — shown even when sound is muted"
            }
            (_, Some(_)) => "Enabled — always heard and shown, even when sound is muted",
            (_, None) => "Enabled — always heard, even when sound is muted",
        };
        div()
            .debug_selector(move || format!("notification-{id}"))
            .w_full()
            .flex()
            .items_center()
            .gap(px(theme::SPACE_4))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(theme::TEXT_BASE))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(label(row)),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .children(preview)
                    .children(banner)
                    .children(popup),
            )
            .child(self.render_states(row, settings.sound_state(row), pinned_tip))
            .into_any_element()
    }

    fn render_section(
        &self,
        section: &'static Section,
        settings: &NotificationSettings,
        available: bool,
    ) -> impl IntoElement + use<> {
        let on = section
            .rows
            .iter()
            .any(|&row| settings.sound_state(row) != SoundState::Off);
        let backend = self.backend.clone();
        let name = format!("section-{}", section.id);
        let selector = name.clone();
        let head = div().debug_selector(move || selector).w_full().child(
            Toggle::new(SharedString::from(name), on)
                .label(section.title)
                .on_change(move |on, _, cx| {
                    change(&backend, cx, |settings| {
                        switch_section(settings, section.rows, on);
                    });
                }),
        );
        let rows = section.rows.iter().flat_map(|&row| {
            [
                row_divider().into_any_element(),
                self.render_row(row, settings, available),
            ]
        });
        let mut card = div()
            .w_full()
            .p(px(theme::SPACE_4))
            .rounded(px(theme::RADIUS_XL))
            .bg(theme::faded(theme::well(), 0.30))
            .border_1()
            .border_color(theme::hairline())
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_3))
            .child(head);
        card = card.children(rows.collect::<Vec<_>>());
        card
    }
}

impl Render for NotificationsTabView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let general = self.render_general(cx);
        let m = self.backend.model(cx);
        let settings = &m.core.settings.notifications;
        let available = m.host.notifications;
        let sections: Vec<_> = SECTIONS
            .iter()
            .map(|section| self.render_section(section, settings, available))
            .collect();
        div()
            .debug_selector(|| "settings-page-notifications".to_string())
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .child(section_card("Notifications", general))
            .children(sections)
    }
}
