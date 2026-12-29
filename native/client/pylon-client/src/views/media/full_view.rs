//! Whole-window overlay viewer for playing films.
//!
//! Uses the same dark scrim as the image viewer, fits the active video frame inside the viewport,
//! and mirrors the inline film card's playback controls. Pressing Escape, clicking the close
//! button, or clicking the backdrop returns to the inline card.

use gpui::{
    App, Context, FocusHandle, Focusable, KeyDownEvent, MouseButton, ObjectFit, Role, SharedString,
    Window, canvas, div, img, prelude::*, px, rgba,
};
use pylon_ui::{Icon, icon, theme, widgets::PylonTooltipExt};

use super::{MediaPlayer, format_duration, player, render_seek_bar, render_volume_control};
use crate::views::connection::ViewApp;

const SCRIM: u32 = 0x000000e0;
const PLATE: u32 = 0x00000080;
const PLATE_LIT: u32 = 0x000000bf;

pub struct FullMediaView {
    app: ViewApp,
    focus_handle: FocusHandle,
    was_open: bool,
}

impl FullMediaView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        let entity = player(cx);
        cx.observe(&entity, |_, _, cx| {
            cx.notify();
        })
        .detach();
        Self {
            app,
            focus_handle: cx.focus_handle(),
            was_open: false,
        }
    }
}

impl Focusable for FullMediaView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FullMediaView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = player(cx);
        let snap = entity.read(cx).snapshot().filter(|s| s.fullscreen);
        let Some(snap) = snap else {
            self.was_open = false;
            return div().id("full-media-closed").into_any_element();
        };

        if !self.was_open {
            self.was_open = true;
            let fh = self.focus_handle.clone();
            window.defer(cx, move |window, cx| {
                window.focus(&fh, cx);
            });
        }

        entity.update(cx, |p: &mut MediaPlayer, _| {
            p.drain_dropped_images(window);
        });

        let vp = window.viewport_size();
        let scale = window.scale_factor().max(1.0);
        let phys_size = (
            (f32::from(vp.width) * scale).round().max(1.0) as u32,
            (f32::from(vp.height) * scale).round().max(1.0) as u32,
        );
        let entity_vis = entity.clone();

        let is_playing = snap.state.is_playing();
        let is_failed = snap.state.is_failed();
        let time_label = match snap.duration {
            Some(total) => format!(
                "{} / {}",
                format_duration(snap.position),
                format_duration(total)
            ),
            None => format_duration(snap.position),
        };

        let entity_close_backdrop = entity.clone();
        let entity_close_btn = entity.clone();
        let entity_play = entity.clone();
        let entity_exit_full = entity.clone();
        let entity_key = entity.clone();
        let app_key = self.app.clone();

        let header = div()
            .absolute()
            .top(px(16.0))
            .left(px(20.0))
            .right(px(20.0))
            .flex()
            .items_center()
            .justify_between()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .truncate()
                    .text_size(px(theme::TEXT_MD))
                    .text_color(gpui::white())
                    .child(snap.name.clone()),
            )
            .child(
                div()
                    .id("full-media-close")
                    .debug_selector(|| "full-media-close".to_string())
                    .role(Role::Button)
                    .aria_label("Close")
                    .pylon_tooltip("Close")
                    .size(px(36.0))
                    .flex_none()
                    .rounded_full()
                    .bg(rgba(PLATE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(PLATE_LIT)))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        entity_close_btn.update(cx, |p, cx| p.set_fullscreen(false, cx));
                    })
                    .child(icon(Icon::X, px(20.0), gpui::white())),
            );

        let stage_body = if is_failed {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.0))
                .child(icon(Icon::AlertTriangle, px(32.0), theme::danger()))
                .child(
                    div()
                        .text_size(px(theme::TEXT_MD))
                        .text_color(theme::danger())
                        .child("Can't play this file"),
                )
                .into_any_element()
        } else if let Some(image) = snap.current_frame.clone() {
            img(image)
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            icon(Icon::Loader2, px(28.0), gpui::white().opacity(0.8)).into_any_element()
        };

        let bar = div()
            .id("full-media-bar")
            .absolute()
            .left(px(24.0))
            .right(px(24.0))
            .bottom(px(24.0))
            .px(px(14.0))
            .py(px(10.0))
            .rounded(px(12.0))
            .bg(rgba(PLATE_LIT))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(render_seek_bar(
                SharedString::from("full-media-seek"),
                snap.position,
                snap.duration,
                snap.buffered,
                snap.duration.is_some() && !is_failed,
                true,
                cx,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("full-media-play")
                            .debug_selector(|| "full-media-play".to_string())
                            .role(Role::Button)
                            .aria_label(if is_playing { "Pause" } else { "Play" })
                            .pylon_tooltip(if is_playing { "Pause" } else { "Play" })
                            .size(px(32.0))
                            .flex_none()
                            .rounded(px(theme::RADIUS_SM))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(gpui::white().opacity(0.14)))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                entity_play.update(cx, |p, cx| p.toggle_active(cx));
                            })
                            .child(icon(
                                if is_playing {
                                    Icon::PlayerPauseFilled
                                } else {
                                    Icon::PlayerPlayFilled
                                },
                                px(18.0),
                                gpui::white(),
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::TEXT_SM))
                            .text_color(gpui::white())
                            .child(time_label),
                    )
                    .child(render_volume_control(
                        SharedString::from("full-media-vol"),
                        &self.app,
                        true,
                        cx,
                    ))
                    .child(
                        div()
                            .id("full-media-exit")
                            .debug_selector(|| "full-media-exit".to_string())
                            .role(Role::Button)
                            .aria_label("Exit fullscreen")
                            .pylon_tooltip("Exit fullscreen")
                            .size(px(32.0))
                            .flex_none()
                            .rounded(px(theme::RADIUS_SM))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(gpui::white().opacity(0.14)))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                entity_exit_full.update(cx, |p, cx| p.set_fullscreen(false, cx));
                            })
                            .child(icon(Icon::Minimize, px(18.0), gpui::white())),
                    ),
            );

        div()
            .id("full-media-viewer")
            .debug_selector(|| "full-media-viewer".to_string())
            .track_focus(&self.focus_handle)
            .absolute()
            .inset_0()
            .bg(rgba(SCRIM))
            .flex()
            .items_center()
            .justify_center()
            .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                let handled = entity_key.update(cx, |p, cx| p.handle_key_down(&app_key, ev, cx));
                if handled {
                    cx.stop_propagation();
                }
            })
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                entity_close_backdrop.update(cx, |p, cx| p.set_fullscreen(false, cx));
            })
            .child(
                canvas(
                    move |_, _, cx| {
                        entity_vis.update(cx, |p, cx| p.mark_film_visible(phys_size, cx));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .w_full()
                    .h_full()
                    .pt(px(64.0))
                    .pb(px(108.0))
                    .px(px(40.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(stage_body),
            )
            .child(header)
            .child(bar)
            .into_any_element()
    }
}
