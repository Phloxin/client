//! Inline video card rendered in chat messages and server-hosted link embeds.
//!
//! Nothing is fetched or decoded while unopened: the card draws a 380x214 placeholder showing the
//! play button, filename, and size. Once clicked, video frames are rendered as GPUI `RenderImage`s
//! sized to the card's physical pixels, with a hover control bar providing play/pause, seeking,
//! volume, and fullscreen toggle.

use std::time::Duration;

use gpui::{
    AnyElement, App, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, ObjectFit, Role,
    SharedString, Window, canvas, div, img, prelude::*, px,
};
use pylon_chat_api::{Attachment, ChannelId, MessageId};
use pylon_client_state::OpenMenu;
use pylon_ui::{
    Icon, icon,
    theme::{self, Ground},
    widgets::{PylonTooltipExt, viewers::size_text},
};

use super::{
    CARD_RADIUS, FILM_MAX_HEIGHT, FILM_MAX_WIDTH, FILM_PLACEHOLDER_HEIGHT, MediaKey, MediaKind,
    format_duration, player, render_seek_bar, render_volume_control,
};
use crate::views::{connection::ViewApp, menus};

/// Computes the inline display dimensions for a film fitted within 380x260, keeping enough room for
/// the playback control bar so small or tall videos never clip their controls.
pub(crate) fn fitted_box(picture: Option<(u32, u32)>) -> (f32, f32) {
    const MIN_BAR_WIDTH: f32 = 260.0;
    const MIN_BAR_HEIGHT: f32 = 146.0;
    let Some((w, h)) = picture.filter(|&(w, h)| w > 0 && h > 0) else {
        return (FILM_MAX_WIDTH, FILM_PLACEHOLDER_HEIGHT);
    };
    let scale = (FILM_MAX_WIDTH / w as f32).min(FILM_MAX_HEIGHT / h as f32);
    let fitted_w = (w as f32 * scale)
        .clamp(MIN_BAR_WIDTH, FILM_MAX_WIDTH)
        .round();
    let fitted_h = (h as f32 * scale)
        .clamp(MIN_BAR_HEIGHT, FILM_MAX_HEIGHT)
        .round();
    (fitted_w, fitted_h)
}

/// Renders an inline video attachment card for `file` in `channel`.
pub(crate) fn render(
    app: &ViewApp,
    channel: &ChannelId,
    message: &MessageId,
    file: &Attachment,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    render_film(
        app,
        channel,
        Some((message, file.id.clone())),
        SharedString::from(format!("film-card-{}", file.id)),
        &file.url,
        &file.filename,
        Some(file.size),
        None,
        window,
        cx,
    )
}

/// Renders a server-hosted video embed using the same inline film player.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_embed(
    app: &ViewApp,
    channel: &ChannelId,
    id: SharedString,
    url: &str,
    title: &str,
    hint_size: Option<(u32, u32)>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    render_film(
        app, channel, None, id, url, title, None, hint_size, window, cx,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_film(
    app: &ViewApp,
    channel: &ChannelId,
    menu_target: Option<(&MessageId, pylon_chat_api::FileId)>,
    id: SharedString,
    url: &str,
    name: &str,
    size: Option<u64>,
    hint_size: Option<(u32, u32)>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let key = MediaKey::new(channel.clone(), url.to_owned());
    let entity = player(cx);
    let snap = entity.read(cx).snapshot_for(&key);
    let hovered = entity.read(cx).is_film_hovered(&key);

    let (box_w, box_h) = fitted_box(snap.as_ref().and_then(|s| s.picture_size).or(hint_size));
    let scale = window.scale_factor().max(1.0);
    let phys_size = (
        (box_w * scale).round().max(1.0) as u32,
        (box_h * scale).round().max(1.0) as u32,
    );

    let is_active = snap.is_some();
    let is_playing = snap.as_ref().is_some_and(|s| s.state.is_playing());
    let is_failed = snap.as_ref().is_some_and(|s| s.state.is_failed());
    let is_waiting = snap.as_ref().is_some_and(|s| s.waiting);
    let frame = snap.as_ref().and_then(|s| s.current_frame.clone());
    let position = snap.as_ref().map(|s| s.position).unwrap_or(Duration::ZERO);
    let duration = snap.as_ref().and_then(|s| s.duration);
    let buffered = snap.as_ref().map(|s| s.buffered).unwrap_or(Duration::ZERO);

    let entity_hover = entity.clone();
    let hover_key = key.clone();
    let entity_key = entity.clone();
    let app_key = app.clone();

    let mut card = div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .relative()
        .w(px(box_w))
        .max_w_full()
        .h(px(box_h))
        .overflow_hidden()
        .rounded(px(CARD_RADIUS))
        .border_1()
        .border_color(if is_playing {
            Hsla::from(theme::primary()).opacity(0.45)
        } else {
            theme::hairline().into()
        })
        .bg(if is_active {
            gpui::black().into()
        } else {
            theme::ground(Ground::Well)
        })
        .tab_index(0)
        .on_hover(move |on: &bool, _, cx| {
            let next = if *on { Some(hover_key.clone()) } else { None };
            entity_hover.update(cx, |p, cx| p.set_hovered_film(next, cx));
        })
        .on_key_down(move |ev: &KeyDownEvent, _, cx| {
            let handled = entity_key.update(cx, |p, cx| p.handle_key_down(&app_key, ev, cx));
            if handled {
                cx.stop_propagation();
            }
        });

    if let Some((message, file_id)) = menu_target {
        let app_menu = app.clone();
        let menu_channel = channel.clone();
        let menu_message = message.clone();
        card = card.on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            let menu = OpenMenu::File {
                channel: menu_channel.clone(),
                message: menu_message.clone(),
                file: file_id.clone(),
            };
            menus::open(&app_menu, menu, ev.position, cx);
        });
    }

    if !is_active {
        let entity_open = entity.clone();
        let app_open = app.clone();
        let key_open = key.clone();
        let name_open = name.to_owned();
        let meta = size.map(size_text).unwrap_or_default();
        return card
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                entity_open.update(cx, |p, cx| {
                    p.open_and_play(
                        &app_open,
                        key_open.clone(),
                        MediaKind::Film,
                        name_open.clone(),
                        size,
                        Some(phys_size),
                        cx,
                    );
                });
            })
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .size(px(48.0))
                            .rounded_full()
                            .bg(theme::primary())
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(Icon::PlayerPlayFilled, px(22.0), theme::on_primary())),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .px(px(12.0))
                    .py(px(10.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::TEXT_SM))
                            .text_color(theme::text())
                            .child(name.to_owned()),
                    )
                    .when(!meta.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_size(px(theme::TEXT_XS))
                                .text_color(theme::text_muted())
                                .child(meta),
                        )
                    }),
            )
            .into_any_element();
    }

    // Report visibility on every painted frame so scrolling out of view suspends video scaling.
    let entity_vis = entity.clone();
    let vis_tracker = canvas(
        move |_, _, cx| {
            entity_vis.update(cx, |p, cx| p.mark_film_visible(phys_size, cx));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0();

    let body = if is_failed {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .bg(theme::ground(Ground::Well))
            .child(icon(Icon::AlertTriangle, px(22.0), theme::danger()))
            .child(
                div()
                    .text_size(px(theme::TEXT_SM))
                    .text_color(theme::danger())
                    .child("Can't play this file"),
            )
            .into_any_element()
    } else if let Some(image) = frame {
        img(image)
            .size_full()
            .object_fit(ObjectFit::Contain)
            .into_any_element()
    } else {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(icon(Icon::Loader2, px(24.0), gpui::white().opacity(0.75)))
            .into_any_element()
    };

    let entity_toggle = entity.clone();
    let show_bar = !is_failed && (hovered || !is_playing || is_waiting);
    let time_label = match duration {
        Some(total) => format!("{} / {}", format_duration(position), format_duration(total)),
        None => format_duration(position),
    };

    let seek_id = SharedString::from(format!("film-seek-{}", key.url));
    let vol_id = SharedString::from(format!("film-vol-{}", key.url));
    let full_id = SharedString::from(format!("film-full-{}", key.url));
    let entity_bar_play = entity.clone();
    let entity_full = entity.clone();

    let bar = show_bar.then(|| {
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .px(px(10.0))
            .pt(px(16.0))
            .pb(px(8.0))
            .bg(gpui::black().opacity(0.72))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(render_seek_bar(
                seek_id,
                position,
                duration,
                buffered,
                duration.is_some(),
                true,
                cx,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("film-bar-play")
                            .role(Role::Button)
                            .aria_label(if is_playing { "Pause" } else { "Play" })
                            .pylon_tooltip(if is_playing { "Pause" } else { "Play" })
                            .size(px(28.0))
                            .flex_none()
                            .rounded(px(theme::RADIUS_SM))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(gpui::white().opacity(0.14)))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                entity_bar_play.update(cx, |p, cx| p.toggle_active(cx));
                            })
                            .child(icon(
                                if is_playing {
                                    Icon::PlayerPauseFilled
                                } else {
                                    Icon::PlayerPlayFilled
                                },
                                px(16.0),
                                gpui::white(),
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::TEXT_XS))
                            .text_color(gpui::white().opacity(0.9))
                            .child(time_label),
                    )
                    .child(render_volume_control(vol_id, app, true, cx))
                    .child(
                        div()
                            .id(full_id.clone())
                            .debug_selector(move || full_id.to_string())
                            .role(Role::Button)
                            .aria_label("Fullscreen")
                            .pylon_tooltip("Fullscreen")
                            .size(px(28.0))
                            .flex_none()
                            .rounded(px(theme::RADIUS_SM))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(gpui::white().opacity(0.14)))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                entity_full.update(cx, |p, cx| p.set_fullscreen(true, cx));
                            })
                            .child(icon(Icon::Maximize, px(16.0), gpui::white())),
                    ),
            )
    });

    card.on_click(move |_, _, cx| {
        if !is_failed {
            cx.stop_propagation();
            entity_toggle.update(cx, |p, cx| p.toggle_active(cx));
        }
    })
    .child(vis_tracker)
    .child(body)
    .children(bar)
    .into_any_element()
}
