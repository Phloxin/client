// What somebody is doing right now: the voice channel they are in, the screen they share, and how
// loud we hear them.

use gpui::{
    AnyElement, App, ClickEvent, Context, FontWeight, Hsla, Rgba, Window, div, prelude::*, px,
};
use pylon_call_api::{AudioLevel, ChannelId, ChannelKind};
use pylon_client_state::{
    Action, TabAction,
    call::channel_display_name,
    profile::{MuteKind, ProfileView, ShareRow, VoiceRow, WatchButton},
};
use pylon_ui::{
    Icon, emoji_text, theme,
    widgets::{Button, ButtonVariant, PylonTooltipExt},
};

use super::{ProfileTabView, named, section, section_title};

fn row() -> gpui::Div {
    div()
        .w_full()
        .px(px(16.0))
        .py(px(14.0))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(12.0))
}

/// The disc a row begins with.
fn glyph(icon: Icon, ground: impl Into<gpui::Fill>, color: Rgba) -> gpui::Div {
    div()
        .size(px(36.0))
        .flex_none()
        .rounded_full()
        .bg(ground)
        .flex()
        .items_center()
        .justify_center()
        .child(icon.render(px(18.0), color))
}

fn wash(color: Rgba) -> Hsla {
    Hsla::from(color).opacity(0.16)
}

impl ProfileTabView {
    pub(super) fn is_direct(&self, channel: &ChannelId, cx: &App) -> bool {
        self.app.read_model(cx, |m| {
            let mut channels = m.core.directory.channels.iter();
            channels.any(|c| &c.id == channel && c.kind == ChannelKind::Direct)
        })
    }

    /// `text` with the channel's name at its end as the way to the channel.
    fn with_channel_link(
        &self,
        id: &'static str,
        text: &str,
        channel: &ChannelId,
        cx: &App,
    ) -> gpui::Div {
        let name = self.app.read_model(cx, |m| {
            channel_display_name(channel, m.self_id(), &m.core.directory)
        });
        let line = div().min_w_0().flex();
        let Some(before) = text
            .strip_suffix(name.as_str())
            .filter(|_| !name.is_empty())
        else {
            return line.child(emoji_text(text.to_owned()));
        };
        let (app, channel) = (self.app.clone(), channel.clone());
        line.child(
            div()
                .flex_none()
                .child(emoji_text(before.replace(' ', "\u{a0}"))),
        )
        .child(
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .min_w_0()
                .truncate()
                .underline()
                .cursor_pointer()
                .hover(|s| s.text_color(theme::primary()))
                .on_click(move |_: &ClickEvent, _, cx| {
                    app.act(Action::Tabs(TabAction::OpenChat(channel.clone())), cx);
                })
                .child(emoji_text(name)),
        )
    }

    fn two_lines(title: impl IntoElement, detail: Option<impl IntoElement>) -> gpui::Div {
        div()
            .flex_grow(1.0)
            .flex_shrink(1.0)
            .flex_basis(px(200.0))
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .text_size(px(theme::TEXT_MD))
                    .line_height(px(20.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .children(detail.map(|detail| {
                div()
                    .text_size(px(theme::TEXT_SM))
                    .line_height(px(18.0))
                    .text_color(theme::text_2())
                    .child(detail)
            }))
    }

    fn render_voice(&self, voice: &VoiceRow, cx: &mut Context<Self>) -> AnyElement {
        let icon = if self.is_direct(&voice.channel, cx) {
            Icon::Phone
        } else {
            Icon::Broadcast
        };
        let chip = voice.chip.map(|(kind, words)| {
            let icon = match kind {
                MuteKind::MutedByModerator => Icon::MoodSilence,
                MuteKind::Muted => Icon::MicrophoneOff,
                MuteKind::Deafened | MuteKind::DeafenedByModerator => Icon::HeadphonesOff,
            };
            div()
                .debug_selector(|| "profile-voice-chip".to_owned())
                .flex_none()
                .px(px(12.0))
                .py(px(4.0))
                .rounded_full()
                .bg(theme::surface())
                .border_1()
                .border_color(theme::border_light())
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(theme::TEXT_SM))
                .font_weight(FontWeight::MEDIUM)
                .child(icon.render(px(14.0), theme::danger()))
                .child(words)
        });
        let title =
            self.with_channel_link("profile-voice-channel", &voice.title, &voice.channel, cx);
        row()
            .debug_selector(|| "profile-voice".to_owned())
            .child(glyph(icon, wash(theme::success()), theme::success()))
            .child(Self::two_lines(
                title,
                voice.with.as_ref().map(|with| emoji_text(with.line())),
            ))
            .children(chip)
            .into_any_element()
    }

    fn render_share(&self, share: &ShareRow, cx: &mut Context<Self>) -> AnyElement {
        let button = share.button.map(|button| {
            let label = match button {
                WatchButton::Open => "Open",
                WatchButton::Watch => "Watch",
                WatchButton::JoinAndWatch => "Join and watch",
            };
            let (app, client, channel) =
                (self.app.clone(), self.client.clone(), share.channel.clone());
            let element = Button::new("profile-watch-button", label)
                .variant(ButtonVariant::Secondary)
                .on_click(move |_, cx| {
                    let client = client.clone();
                    app.act(
                        match button {
                            WatchButton::Open | WatchButton::Watch => {
                                Action::FocusClientStream(client)
                            }
                            WatchButton::JoinAndWatch => Action::JoinAndWatch {
                                channel: channel.clone(),
                                client,
                            },
                        },
                        cx,
                    );
                });
            named("profile-watch", element).flex_none()
        });
        let detail =
            self.with_channel_link("profile-share-channel", &share.detail, &share.channel, cx);
        row()
            .debug_selector(|| "profile-share".to_owned())
            .child(glyph(Icon::ScreenShare, wash(theme::info()), theme::info()))
            .child(Self::two_lines(share.title, Some(detail)))
            .children(button)
            .into_any_element()
    }

    fn toggle_volume(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let muted = self.volume.read(cx).value() <= 0.001;
        let percent = if muted { self.heard * 100.0 } else { 0.0 };
        self.move_volume(percent.round(), cx);
    }

    /// Our own volume for them, as in the menu of their row.
    fn render_volume(&self, _: AudioLevel, cx: &mut Context<Self>) -> AnyElement {
        let percent = self.volume.read(cx).value().round();
        let muted = percent <= 0.0;
        let icon = if muted {
            Icon::VolumeOff
        } else if percent < 100.0 {
            Icon::Volume2
        } else {
            Icon::Volume
        };
        let changed = percent != 100.0;
        row()
            .debug_selector(|| "profile-volume".to_owned())
            .child(
                glyph(icon, theme::surface(), theme::text_2())
                    .id("profile-volume-mute")
                    .debug_selector(|| "profile-volume-mute".to_owned())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::border_light()))
                    .pylon_tooltip(if muted {
                        "Unmute for me"
                    } else {
                        "Mute for me"
                    })
                    .on_click(cx.listener(Self::toggle_volume)),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(theme::TEXT_MD))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Their volume"),
            )
            .child(
                named("profile-volume-slider", self.volume.clone())
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .flex_basis(px(160.0))
                    .min_w_0(),
            )
            .child(
                div()
                    .id("profile-volume-value")
                    .debug_selector(|| "profile-volume-value".to_owned())
                    .min_w(px(42.0))
                    .px(px(4.0))
                    .py(px(2.0))
                    .rounded(px(theme::RADIUS_SM))
                    .text_right()
                    .text_size(px(theme::TEXT_SM))
                    .font_features(theme::tabular_nums())
                    .text_color(theme::text_2())
                    .when(changed, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
                            .pylon_tooltip("Reset volume to 100%")
                            .on_click(cx.listener(|this, _, _, cx| this.move_volume(100.0, cx)))
                    })
                    .child(format!("{percent:.0}%")),
            )
            .into_any_element()
    }

    pub(super) fn render_now(
        &self,
        view: &ProfileView,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mut rows = Vec::new();
        rows.extend(
            view.voice
                .as_ref()
                .map(|voice| self.render_voice(voice, cx)),
        );
        rows.extend(
            view.share
                .as_ref()
                .map(|share| self.render_share(share, cx)),
        );
        rows.extend(view.volume.map(|level| self.render_volume(level, cx)));
        if rows.is_empty() {
            return None;
        }
        let card = div()
            .w_full()
            .rounded(px(theme::RADIUS_MD))
            .bg(theme::background())
            .border_1()
            .border_color(theme::hairline())
            .flex()
            .flex_col()
            .children(rows.into_iter().enumerate().map(|(at, row)| {
                div()
                    .w_full()
                    .when(at > 0, |el| el.border_t_1().border_color(theme::hairline()))
                    .child(row)
            }));
        Some(
            section()
                .child(section_title("Right Now"))
                .child(card)
                .into_any_element(),
        )
    }
}
