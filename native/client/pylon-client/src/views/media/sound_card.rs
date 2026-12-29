//! Inline audio attachment card.
//!
//! Keeps a fixed 380x80 footprint across idle, loading, playing, paused, and error states so the
//! chat feed never shifts vertically as duration metadata arrives or playback fails.

use std::time::Duration;

use gpui::{
    AnyElement, App, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, Role, SharedString, div,
    prelude::*, px,
};
use pylon_chat_api::{Attachment, ChannelId, MessageId};
use pylon_client_state::OpenMenu;
use pylon_ui::{
    Icon, icon,
    theme::{self, Ground},
    widgets::{PylonTooltipExt, viewers::size_text},
};

use super::{
    CARD_RADIUS, MediaKey, MediaKind, PlayState, format_duration, player, render_seek_bar,
    render_volume_control,
};
use crate::views::{attachment_inline::attachments::calls, connection::ViewApp, menus};

/// Fixed dimensions matching the inline audio card layout.
pub(crate) const SOUND_CARD_WIDTH: f32 = 380.0;
pub(crate) const SOUND_CARD_HEIGHT: f32 = 80.0;

/// Builds the metadata line below the filename for the current playback state.
pub(crate) fn meta_line(
    state: &PlayState,
    position: Duration,
    duration: Option<Duration>,
    size: Option<u64>,
) -> String {
    if state.is_failed() {
        return "Can't play this file".to_owned();
    }
    if state.has_started() {
        return match duration {
            Some(total) => format!("{} / {}", format_duration(position), format_duration(total)),
            None => format_duration(position),
        };
    }
    match (duration, size) {
        (Some(total), Some(bytes)) => format!("{} · {}", format_duration(total), size_text(bytes)),
        (Some(total), None) => format_duration(total),
        (None, Some(bytes)) => size_text(bytes),
        (None, None) => "Audio".to_owned(),
    }
}

/// Renders an inline audio attachment card for `file` in `channel`.
pub(crate) fn render(
    app: &ViewApp,
    channel: &ChannelId,
    message: &MessageId,
    file: &Attachment,
    cx: &mut App,
) -> AnyElement {
    let key = MediaKey::new(channel.clone(), file.url.clone());
    let entity = player(cx);
    let snap = entity.read(cx).snapshot_for(&key);

    let state = snap
        .as_ref()
        .map(|s| s.state.clone())
        .unwrap_or(PlayState::Idle);
    let position = snap.as_ref().map(|s| s.position).unwrap_or(Duration::ZERO);
    let duration = snap.as_ref().and_then(|s| s.duration);
    let buffered = snap.as_ref().map(|s| s.buffered).unwrap_or(Duration::ZERO);
    let waiting = snap.as_ref().is_some_and(|s| s.waiting);

    let is_playing = state.is_playing();
    let is_failed = state.is_failed();
    let border_color = if is_playing {
        Hsla::from(theme::primary()).opacity(0.45)
    } else {
        theme::hairline().into()
    };

    let card_id = SharedString::from(format!("sound-card-{}", file.id));
    let play_id = SharedString::from(format!("sound-play-{}", file.id));
    let seek_id = SharedString::from(format!("sound-seek-{}", file.id));
    let vol_id = SharedString::from(format!("sound-vol-{}", file.id));
    let dl_id = SharedString::from(format!("sound-download-{}", file.id));

    let play_label = if is_failed {
        format!("Can't play {}", file.filename)
    } else if is_playing {
        format!("Pause {}", file.filename)
    } else {
        format!("Play {}", file.filename)
    };

    let play_button = {
        let entity = entity.clone();
        let app = app.clone();
        let key = key.clone();
        let name = file.filename.clone();
        let size = Some(file.size);
        let tip = if is_playing { "Pause" } else { "Play" };
        div()
            .id(play_id.clone())
            .debug_selector(move || play_id.to_string())
            .role(Role::Button)
            .aria_label(play_label)
            .when(!is_failed, |el| el.pylon_tooltip(tip))
            .size(px(36.0))
            .flex_none()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .map(|el| {
                if is_failed {
                    el.bg(theme::surface()).child(icon(
                        Icon::AlertTriangle,
                        px(18.0),
                        theme::danger(),
                    ))
                } else {
                    el.bg(theme::primary())
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            entity.update(cx, |p, cx| {
                                p.toggle_play(
                                    &app,
                                    key.clone(),
                                    MediaKind::Sound,
                                    name.clone(),
                                    size,
                                    None,
                                    cx,
                                );
                            });
                        })
                        .child(if waiting {
                            icon(Icon::Loader2, px(18.0), theme::on_primary())
                        } else if is_playing {
                            icon(Icon::PlayerPauseFilled, px(18.0), theme::on_primary())
                        } else {
                            icon(Icon::PlayerPlayFilled, px(18.0), theme::on_primary())
                        })
                }
            })
    };

    let meta = meta_line(&state, position, duration, Some(file.size));
    let info = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .child(
            div()
                .truncate()
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::text())
                .child(file.filename.clone()),
        )
        .child(
            div()
                .truncate()
                .text_size(px(theme::TEXT_XS))
                .text_color(if is_failed {
                    theme::danger()
                } else {
                    theme::text_muted()
                })
                .child(meta),
        );

    let download = {
        let app = app.clone();
        let channel = channel.clone();
        let url = file.url.clone();
        let name = file.filename.clone();
        let dl_tip = "Download";
        div()
            .id(dl_id.clone())
            .debug_selector(move || dl_id.to_string())
            .role(Role::Button)
            .aria_label(format!("Download {}", file.filename))
            .pylon_tooltip(dl_tip)
            .size(px(30.0))
            .flex_none()
            .rounded(px(theme::RADIUS_SM))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.bg(theme::surface()))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                calls::save_file(&app, channel.clone(), url.clone(), name.clone(), cx);
            })
            .child(icon(Icon::Download, px(18.0), theme::text_2()))
    };

    let row = div()
        .w_full()
        .h(px(36.0))
        .flex()
        .items_center()
        .gap(px(theme::SPACE_2))
        .child(play_button)
        .child(info)
        .when(!is_failed, |el| {
            el.child(render_volume_control(vol_id, app, false, cx))
        })
        .child(download);

    let entity_key = entity.clone();
    let app_key = app.clone();
    let app_menu = app.clone();
    let menu_channel = channel.clone();
    let menu_message = message.clone();
    let menu_file = file.id.clone();

    let card = div()
        .id(card_id.clone())
        .debug_selector(move || card_id.to_string())
        .w(px(SOUND_CARD_WIDTH))
        .max_w_full()
        .h(px(SOUND_CARD_HEIGHT))
        .px(px(12.0))
        .py(px(10.0))
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(6.0))
        .rounded(px(CARD_RADIUS))
        .bg(theme::ground(Ground::Well))
        .border_1()
        .border_color(border_color)
        .text_size(px(theme::TEXT_SM))
        .tab_index(0)
        .on_key_down(move |ev: &KeyDownEvent, _, cx| {
            let handled = entity_key.update(cx, |p, cx| p.handle_key_down(&app_key, ev, cx));
            if handled {
                cx.stop_propagation();
            }
        })
        .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            let menu = OpenMenu::File {
                channel: menu_channel.clone(),
                message: menu_message.clone(),
                file: menu_file.clone(),
            };
            menus::open(&app_menu, menu, ev.position, cx);
        })
        .child(row)
        .when(!is_failed, |el| {
            el.child(render_seek_bar(
                seek_id,
                position,
                duration,
                buffered,
                duration.is_some(),
                false,
                cx,
            ))
        });

    card.into_any_element()
}
