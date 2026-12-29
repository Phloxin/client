// The Connection Info tab: the voice server, the call's encryption, and a card with charts for each
// stream we send or get. The chips over it list one person's streams.
//
// Mounted by `pane_layout.rs` as the body of a pane whose front tab it is: made when the tab comes to
// the front, dropped when another takes its place. The model has the figures gathered only while it is.
//
// Reads `m.connection_info()`, once a second (`Changed::DEBUG`). Sends `DebugAction::Filter`.

use gpui::{AnyElement, App, Context, FontWeight, Rgba, ScrollHandle, Window, div, prelude::*, px};
use pylon_client_state::{
    Action, Changed, DebugAction,
    debug::{
        Chip, ConnectionInfo, EncryptionCard, VoiceServer,
        card::{Badge, Card, Tone},
    },
};
use pylon_ui::{code_font, emoji_text, theme, widgets::Scrollbar};

use crate::views::connection::ViewApp;

mod chart;

/// The small letters of badges and legends.
const TEXT_TINY: f32 = 10.0;

pub struct ConnectionInfoView {
    app: ViewApp,
    scroll: ScrollHandle,
    hovered: bool,
}

impl ConnectionInfoView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            // The call's state and encryption come with the dock's changes, the names with the
            // sidebar's.
            let shown = Changed::DEBUG | Changed::DOCK | Changed::SIDEBAR | Changed::SETTINGS;
            if changed.intersects(shown) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            scroll: ScrollHandle::new(),
            hovered: false,
        }
    }

    fn render_chip(&self, ix: usize, chip: Chip) -> impl IntoElement + use<> {
        let app = self.app.clone();
        let color = if chip.chosen {
            theme::primary()
        } else {
            theme::text_2()
        };
        div()
            .id(("connection-info-chip", ix))
            .debug_selector(move || format!("connection-info-chip-{ix}"))
            .max_w(px(140.0))
            .px(px(9.0))
            .py(px(2.0))
            .rounded_full()
            .border_1()
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(theme::TEXT_XS))
            .text_color(color)
            .cursor_pointer()
            .map(|el| {
                if chip.chosen {
                    el.border_color(theme::faded(color, 0.45))
                        .bg(theme::faded(color, 0.12))
                } else {
                    el.border_color(theme::hairline())
                        .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
                }
            })
            .when(chip.warns, |el| {
                el.child(
                    div()
                        .flex_none()
                        .size(px(6.0))
                        .rounded_full()
                        .bg(theme::danger()),
                )
            })
            .child(div().min_w_0().truncate().child(emoji_text(chip.label)))
            .on_click(move |_, _, cx| {
                let party = chip.party.clone();
                app.act(Action::Debug(DebugAction::Filter(party)), cx);
            })
    }

    fn render_stream(&self, card: Card, cx: &App) -> AnyElement {
        let badges = card.badges.into_iter();
        let warnings = card.warnings.iter().map(|text| warning(text));
        let warns = !card.warnings.is_empty();
        let charts = card.charts.into_iter().map(|drawn| {
            let app = self.app.clone();
            // The time is written when the chart is made: a chart is made anew once a second.
            let minutes = whole_minutes(&drawn.times);
            let clock: Vec<(u64, String)> = app.read_model(cx, |m| {
                let written = minutes.map(|at| (at, m.clock_text(at)));
                written.collect()
            });
            chart::render(drawn, move |at| {
                let found = clock.iter().find(|(minute, _)| *minute == at);
                found.map(|(_, text)| text.clone()).unwrap_or_default()
            })
        });
        let counters = card.counters.into_iter().map(|(label, value)| {
            div()
                .flex()
                .gap(px(4.0))
                .child(div().text_color(theme::text_3()).child(label))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(value),
                )
        });
        let head = head(card.title)
            .children(card.kind.map(quiet))
            .children(badges.map(badge))
            .children(warnings);
        frame(warns)
            .child(head)
            .children(charts)
            .child(
                div()
                    .mt(px(8.0))
                    .flex()
                    .flex_wrap()
                    .gap_x(px(12.0))
                    .gap_y(px(4.0))
                    .text_size(px(theme::TEXT_XS))
                    .font_features(theme::tabular_nums())
                    .children(counters),
            )
            .into_any_element()
    }
}

/// The whole minutes between the first and the last of these times.
fn whole_minutes(times: &[u64]) -> impl Iterator<Item = u64> + use<> {
    const MINUTE: u64 = 60_000;
    let first = times.first().copied().unwrap_or(1);
    let last = times.last().copied().unwrap_or(0);
    (first.div_ceil(MINUTE)..=last / MINUTE).map(|n| n * MINUTE)
}

fn tone_color(tone: Tone) -> Option<Rgba> {
    match tone {
        Tone::Plain => None,
        Tone::Codec => Some(theme::primary()),
        Tone::Good => Some(theme::success()),
        Tone::Warn => Some(theme::warning()),
        Tone::Danger => Some(theme::danger()),
    }
}

fn pill(text: String, color: Option<Rgba>) -> gpui::Div {
    div()
        .flex_none()
        .px(px(6.0))
        .py(px(1.0))
        .rounded_full()
        .border_1()
        .text_size(px(TEXT_TINY))
        .line_height(px(TEXT_TINY * 1.5))
        .font_weight(FontWeight::SEMIBOLD)
        .whitespace_nowrap()
        .map(|el| match color {
            Some(color) => el
                .border_color(theme::faded(color, 0.45))
                .bg(theme::faded(color, 0.12))
                .text_color(color),
            None => el
                .border_color(theme::hairline())
                .bg(theme::surface())
                .text_color(theme::text_2()),
        })
        .child(text)
}

/// In capitals, but for what is wrong: that is read as it is written.
fn badge(badge: Badge) -> gpui::Div {
    let text = match badge.tone {
        Tone::Danger => badge.text,
        _ => badge.text.to_uppercase(),
    };
    pill(text, tone_color(badge.tone))
}

fn warning(text: &str) -> gpui::Div {
    pill(text.to_owned(), Some(theme::danger()))
}

/// A card's frame, red when something in it is wrong.
fn frame(warns: bool) -> gpui::Div {
    div()
        .w_full()
        .mb(px(theme::SPACE_2))
        .px(px(theme::SPACE_3))
        .py(px(theme::SPACE_2))
        .rounded(px(theme::RADIUS_MD))
        .border_1()
        .border_color(if warns {
            theme::faded(theme::danger(), 0.45)
        } else {
            theme::hairline()
        })
        .bg(theme::ground(theme::Ground::Well))
}

fn head(title: String) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .mb(px(theme::SPACE_2))
        .child(
            div()
                .max_w_full()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(emoji_text(title)),
        )
}

fn quiet(text: &'static str) -> gpui::Div {
    div()
        .text_size(px(theme::TEXT_XS))
        .text_color(theme::text_2())
        .child(text)
}

fn section(title: &'static str, first: bool) -> gpui::Div {
    div()
        .mt(px(if first {
            theme::SPACE_1
        } else {
            theme::SPACE_3
        }))
        .mb(px(theme::SPACE_1))
        .text_size(px(theme::TEXT_XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(title.to_uppercase())
}

fn render_server(server: VoiceServer, cx: &App) -> AnyElement {
    let font = code_font(cx);
    let ping = server.ping.map(|ping| {
        div()
            .flex_none()
            .text_size(px(theme::TEXT_XS))
            .text_color(theme::text_3())
            .child(ping)
    });
    frame(false)
        .debug_selector(|| "connection-info-server".to_owned())
        .font(font)
        .flex()
        .items_baseline()
        .gap(px(theme::SPACE_2))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(theme::text())
                .child(server.address),
        )
        .children(ping)
        .into_any_element()
}

fn render_encryption(card: EncryptionCard, cx: &App) -> AnyElement {
    let code = card.code.map(|code| {
        let label = div()
            .text_size(px(theme::TEXT_XS))
            .text_color(theme::text_3())
            .child("Call code");
        let code = div()
            .debug_selector(|| "connection-info-code".to_owned())
            .mt(px(2.0))
            .mb(px(4.0))
            .font(code_font(cx))
            .text_size(px(18.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .child(code);
        div()
            .child(label)
            .child(code)
            .child(quiet("Everyone in the call should see the same code."))
    });
    let listeners = card
        .can_decrypt
        .into_iter()
        .map(|listener| match listener.name {
            Some(name) => div().text_color(theme::text()).child(emoji_text(name)),
            None => div()
                .text_color(theme::danger())
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("Unknown user {}", listener.id.as_str())),
        });
    let listeners: Vec<_> = listeners.collect();
    frame(card.warns)
        .debug_selector(|| "connection-info-encryption".to_owned())
        .child(
            head("End-to-end encryption".to_owned()).children(card.badges.into_iter().map(badge)),
        )
        .children(code)
        .when(!listeners.is_empty(), |el| {
            el.child(
                div()
                    .mt(px(8.0))
                    .flex()
                    .flex_wrap()
                    .gap_x(px(8.0))
                    .gap_y(px(4.0))
                    .text_size(px(theme::TEXT_XS))
                    .child(div().text_color(theme::text_3()).child("Can decrypt:"))
                    .children(listeners),
            )
        })
        .into_any_element()
}

impl Render for ConnectionInfoView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ConnectionInfo {
            chips,
            server,
            encryption,
            sent,
            received,
            empty,
        } = self.app.read_model(cx, |m| m.connection_info());

        let chips = (!chips.is_empty()).then(|| {
            let chips = chips.into_iter().enumerate();
            div()
                .flex_none()
                .px(px(10.0))
                .py(px(6.0))
                .border_b_1()
                .border_color(theme::hairline())
                .flex()
                .flex_wrap()
                .gap(px(4.0))
                .children(chips.map(|(ix, chip)| self.render_chip(ix, chip)))
        });
        let mut body: Vec<AnyElement> = Vec::new();
        let mut titled = |title: &'static str, cards: Vec<AnyElement>| {
            if !cards.is_empty() {
                body.push(section(title, body.is_empty()).into_any_element());
                body.extend(cards);
            }
        };
        let server = server.map(|server| render_server(server, cx));
        titled("Voice server", server.into_iter().collect());
        let encryption = encryption.map(|card| render_encryption(card, cx));
        titled("Encryption", encryption.into_iter().collect());
        let streams = |cards: Vec<Card>| {
            let cards = cards.into_iter().map(|card| self.render_stream(card, cx));
            cards.collect()
        };
        titled("Produced", streams(sent));
        titled("Consumed", streams(received));
        if empty {
            body.push(
                div()
                    .debug_selector(|| "connection-info-empty".to_owned())
                    .w_full()
                    .px(px(12.0))
                    .py(px(32.0))
                    .text_center()
                    .text_color(theme::text_3())
                    .child("No active streams")
                    .into_any_element(),
            );
        }

        div()
            .id("connection-info")
            .debug_selector(|| "connection-info".to_owned())
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme::ground(theme::Ground::Page))
            .flex()
            .flex_col()
            .text_size(px(theme::TEXT_SM))
            .text_color(theme::text())
            .on_hover(cx.listener(|this, hovered, _, cx| {
                this.hovered = *hovered;
                cx.notify();
            }))
            .children(chips)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("connection-info-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .px(px(theme::SPACE_3))
                            .pt(px(theme::SPACE_2))
                            .pb(px(theme::SPACE_3))
                            .children(body),
                    )
                    .child(
                        Scrollbar::new("connection-info-scrollbar", self.scroll.clone())
                            .parent_hovered(self.hovered),
                    ),
            )
    }
}

#[cfg(test)]
mod tests;
