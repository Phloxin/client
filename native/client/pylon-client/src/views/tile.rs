// Single video tile renderer shared by `StageView`.
//
// Draws either a transparent `StageHoles` video hole (square corners, `Contain` or `Cover`) or a
// placeholder surface for unwatched, loading, refused/failed, and video-off states, with name
// plates, focus-ring keyboard navigation, click/double-click, and right-click / Menu context menus.

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui::{
    App, Bounds, CursorStyle, ElementId, FocusHandle, FontWeight, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, RenderImage, SharedString, Window, canvas, div,
    prelude::*, px, rgba,
};
use pylon_call_api::{TileKey, VideoSource};
use pylon_client_state::{Action, OpenMenu, StageTile, TileVisualState};
use pylon_ui::{Avatar, AvatarSize, Icon, avatar_initial, icon, theme, widgets::MenuAnchor};
use pylon_video_layer::{ScaleFit, TileId, VideoLayerHandle};

use crate::{stage_hole::StageHoles, views::tile_menu::set_tile_menu_anchor};

/// Action dispatch sink shared by `StageView`, `tile.rs`, and GPUI tests.
pub type ActionSink = Rc<dyn Fn(Action, &mut App)>;

/// Stable element id string for a tile (also used by simulated-input tests via `debug_bounds`).
pub(crate) fn tile_element_id(key: &TileKey) -> String {
    let kind = match key.source {
        VideoSource::Screen => "screen",
        VideoSource::Camera => "camera",
    };
    format!("stage-tile-{}-{kind}", key.client.as_str())
}

/// Inputs required to render one video or placeholder tile.
pub struct TileRenderSpec<'a> {
    pub tile: &'a StageTile,
    pub tile_id: Option<TileId>,
    pub z_order: i32,
    pub fit: ScaleFit,
    pub is_strip: bool,
    pub is_focused: bool,
    pub is_fullscreen: bool,
    pub chrome_visible: bool,
    pub focus_handle: FocusHandle,
    pub layer: Option<VideoLayerHandle>,
    pub avatar: Option<Arc<RenderImage>>,
    pub holes: &'a StageHoles,
    pub on_action: ActionSink,
}

/// Renders one circular avatar on a placeholder tile: decoded image via `Avatar` when present, or
/// an uppercase initial disc on `theme::tile_avatar()` (`#483212`) otherwise.
fn render_placeholder_avatar(
    name: &str,
    avatar: Option<Arc<RenderImage>>,
    diameter: f32,
) -> impl IntoElement {
    if avatar.is_some() {
        return Avatar::new(name.to_string())
            .image(avatar)
            .size(AvatarSize::Custom(diameter))
            .into_any_element();
    }
    let font_size = px((diameter * 0.41).clamp(10.0, 34.0));
    div()
        .size(px(diameter))
        .rounded_full()
        .flex_none()
        .bg(theme::tile_avatar())
        .shadow(theme::shadow_2())
        .flex()
        .items_center()
        .justify_center()
        .text_size(font_size)
        .font_weight(FontWeight::BOLD)
        .text_color(gpui::rgb(0xffffff))
        .child(avatar_initial(name))
        .into_any_element()
}

/// Renders a single stage tile (focused main tile, uniform grid tile, or strip thumbnail).
pub fn render_tile(spec: TileRenderSpec<'_>, _window: &Window) -> impl IntoElement {
    let TileRenderSpec {
        tile,
        tile_id,
        z_order,
        fit,
        is_strip,
        is_focused,
        is_fullscreen,
        chrome_visible,
        focus_handle,
        layer,
        avatar,
        holes,
        on_action,
    } = spec;

    let key = tile.key.clone();
    let slug = tile_element_id(&key);
    let slug_debug = slug.clone();
    let show_hole = matches!(
        tile.visual,
        TileVisualState::Playing | TileVisualState::Paused
    );

    // Measure tile bounds during prepaint so keyboard Menu / Shift+F10 anchors directly on it.
    let measured_bounds: Rc<Cell<Bounds<Pixels>>> = Rc::new(Cell::new(Bounds::default()));
    let bounds_write = Rc::clone(&measured_bounds);
    let bounds_key = Rc::clone(&measured_bounds);

    let key_left = key.clone();
    let act_left = Rc::clone(&on_action);
    let focus_left = focus_handle.clone();

    let key_right = key.clone();
    let act_right = Rc::clone(&on_action);

    let key_kb = key.clone();
    let act_kb = Rc::clone(&on_action);

    // Video tiles have square corners so the compositor blends holes without corner masks.
    let mut container = div()
        .id(ElementId::Name(SharedString::from(slug)))
        .debug_selector(move || slug_debug.clone())
        .relative()
        .size_full()
        .overflow_hidden()
        .cursor(CursorStyle::PointingHand)
        .tab_stop(true)
        .track_focus(&focus_handle)
        .border_1()
        .border_color(theme::border())
        .focus_visible(|s| s.border_2().border_color(theme::focus_ring()))
        .child(
            canvas(
                move |bounds, _, _| {
                    bounds_write.set(bounds);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
            window.focus(&focus_left, cx);
            if ev.click_count >= 2 {
                act_left(Action::DoubleClickTile(key_left.clone()), cx);
            } else {
                act_left(Action::ClickTile(key_left.clone()), cx);
            }
        })
        .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            set_tile_menu_anchor(MenuAnchor::Point(ev.position));
            act_right(Action::OpenMenu(OpenMenu::TileMenu(key_right.clone())), cx);
        })
        .on_key_down(move |ev: &KeyDownEvent, _, cx| {
            let key_name = ev.keystroke.key.as_str();
            let open_context_menu = matches!(key_name, "contextmenu" | "menu")
                || (key_name == "f10" && ev.keystroke.modifiers.shift);
            if open_context_menu {
                cx.stop_propagation();
                set_tile_menu_anchor(MenuAnchor::Target(bounds_key.get()));
                act_kb(Action::OpenMenu(OpenMenu::TileMenu(key_kb.clone())), cx);
            } else if matches!(key_name, "enter" | "space" | " ") {
                cx.stop_propagation();
                act_kb(Action::ClickTile(key_kb.clone()), cx);
            }
        });

    if show_hole {
        if let Some(tid) = tile_id {
            container = container.child(holes.tile_hole(tid, z_order, fit, layer));
        } else {
            container = container.bg(rgba(0x000000ff));
        }

        if tile.visual == TileVisualState::Paused {
            container = container.child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(theme::scrim())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .px(px(theme::SPACE_3))
                            .py(px(theme::SPACE_2))
                            .rounded(px(theme::RADIUS_MD))
                            .bg(theme::plate())
                            .flex()
                            .items_center()
                            .gap(px(theme::SPACE_2))
                            .child(icon(Icon::PlayerPauseFilled, px(14.0), theme::text()))
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_SM))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child("Paused"),
                            ),
                    ),
            );
        }
    } else {
        let play_size = if is_strip {
            theme::PLAY_BUTTON_STRIP_SIZE
        } else {
            theme::PLAY_BUTTON_SIZE
        };
        let avatar_size = if is_strip { 46.0 } else { 84.0 };

        let placeholder_body = match &tile.visual {
            TileVisualState::Unwatched => {
                let play_btn = div()
                    .absolute()
                    .size(px(play_size))
                    .rounded_full()
                    .flex_none()
                    .bg(gpui::rgba(0x00000073))
                    .opacity(0.0)
                    .group_hover("unwatched-tile", |s| {
                        s.opacity(1.0).bg(gpui::rgba(0x0000009e))
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(
                        Icon::PlayerPlayFilled,
                        px((play_size * 0.42).round()),
                        gpui::rgb(0xffffff),
                    ));
                div()
                    .size_full()
                    .group("unwatched-tile")
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .relative()
                            .size(px(avatar_size))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(render_placeholder_avatar(
                                &tile.name,
                                avatar.clone(),
                                avatar_size,
                            ))
                            .child(play_btn),
                    )
                    .into_any_element()
            }
            TileVisualState::Waiting { show_loading } => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(theme::SPACE_2))
                .child(render_placeholder_avatar(
                    &tile.name,
                    avatar.clone(),
                    avatar_size,
                ))
                .when(*show_loading, |el| {
                    el.child(
                        div()
                            .px(px(theme::SPACE_2))
                            .py(px(2.0))
                            .rounded(px(theme::RADIUS_SM))
                            .bg(theme::plate())
                            .text_size(px(theme::TEXT_SM))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child("Loading…"),
                    )
                })
                .into_any_element(),
            TileVisualState::Refused(reason) | TileVisualState::Failed(reason) => {
                let retry_size = if is_strip { 36.0 } else { 56.0 };
                div()
                    .size_full()
                    .px(px(theme::SPACE_3))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(if is_strip {
                        theme::SPACE_1
                    } else {
                        theme::SPACE_2
                    }))
                    .when(!is_strip, |el| {
                        el.child(render_placeholder_avatar(&tile.name, avatar.clone(), 44.0))
                    })
                    .child(
                        div()
                            .size(px(retry_size))
                            .rounded_full()
                            .flex_none()
                            .bg(theme::video_button())
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(
                                Icon::PlayerPlayFilled,
                                px((retry_size * 0.42).round()),
                                theme::text(),
                            )),
                    )
                    .child(
                        div()
                            .max_w(px(if is_strip { 180.0 } else { 360.0 }))
                            .text_size(px(if is_strip {
                                theme::TEXT_XS
                            } else {
                                theme::TEXT_SM
                            }))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(reason.clone()),
                    )
                    .into_any_element()
            }
            TileVisualState::VideoOff => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(theme::SPACE_2))
                .child(render_placeholder_avatar(
                    &tile.name,
                    avatar.clone(),
                    avatar_size,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_1))
                        .child(icon(Icon::VideoOff, px(14.0), theme::text_2()))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_SM))
                                .text_color(theme::text_2())
                                .child("Video is off"),
                        ),
                )
                .into_any_element(),
            TileVisualState::Playing | TileVisualState::Paused => div().into_any_element(),
        };

        container = container.bg(theme::tile_tint()).child(placeholder_body);
    }

    // Name plate visibility:
    // - In fullscreen, grid and strip name plates are hidden; the focused tile's plate tracks stage
    //   overlay chrome visibility so fullscreen playback stays unobstructed while idle.
    // - Outside fullscreen, focused tiles show their plate top-left (paired with the top-right
    //   viewer badge) while grid and strip tiles show their plate bottom-left.
    let show_plate = if is_fullscreen {
        is_focused && !is_strip && chrome_visible
    } else {
        true
    };

    if show_plate {
        let plate_id = format!("{}-plate", tile_element_id(&key));
        let plate_debug = plate_id.clone();
        let is_top_plate = is_focused && !is_strip;
        let plate = div()
            .id(ElementId::Name(SharedString::from(plate_id)))
            .debug_selector(move || plate_debug.clone())
            .absolute()
            .when(is_top_plate, |el| {
                el.left(px(theme::SPACE_3)).top(px(theme::SPACE_3))
            })
            .when(!is_top_plate, |el| {
                el.left(px(theme::SPACE_2)).bottom(px(theme::SPACE_2))
            })
            .px(px(theme::SPACE_2))
            .py(px(if is_top_plate { 4.0 } else { 3.0 }))
            .rounded(px(theme::RADIUS_SM))
            .bg(theme::plate())
            .flex()
            .items_center()
            .gap(px(theme::SPACE_1))
            .child(render_placeholder_avatar(
                &tile.name,
                avatar,
                if is_top_plate { 20.0 } else { 14.0 },
            ))
            .child(
                div()
                    .text_size(px(if is_top_plate {
                        theme::TEXT_SM
                    } else {
                        theme::TEXT_XS
                    }))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .child(tile.name.clone()),
            )
            .when(tile.audio_muted, |el| {
                el.child(icon(Icon::VolumeOff, px(12.0), theme::danger()))
            });
        container = container.child(plate);
    }

    container
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui::{Context, Modifiers, Render, size};
    use pylon_call_api::ClientId;

    use super::*;

    struct TileHarness {
        tile: StageTile,
        is_strip: bool,
        is_focused: bool,
        is_fullscreen: bool,
        chrome_visible: bool,
        focus_handle: FocusHandle,
        holes: StageHoles,
        actions: Rc<RefCell<Vec<Action>>>,
    }

    impl Render for TileHarness {
        fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let actions = Rc::clone(&self.actions);
            let on_action: ActionSink = Rc::new(move |action, _| {
                actions.borrow_mut().push(action);
            });
            div().size(px(400.0)).child(render_tile(
                TileRenderSpec {
                    tile: &self.tile,
                    tile_id: Some(TileId(7)),
                    z_order: 0,
                    fit: ScaleFit::Contain,
                    is_strip: self.is_strip,
                    is_focused: self.is_focused,
                    is_fullscreen: self.is_fullscreen,
                    chrome_visible: self.chrome_visible,
                    focus_handle: self.focus_handle.clone(),
                    layer: None,
                    avatar: None,
                    holes: &self.holes,
                    on_action,
                },
                window,
            ))
        }
    }

    fn sample_tile(visual: TileVisualState) -> StageTile {
        StageTile {
            key: TileKey {
                client: ClientId::from(2),
                source: VideoSource::Screen,
            },
            is_self: false,
            name: "mia".into(),
            avatar: None,
            sink: Some(pylon_call_api::SinkId(1)),
            watched: matches!(
                visual,
                TileVisualState::Playing
                    | TileVisualState::Paused
                    | TileVisualState::Waiting { .. }
            ),
            paused: visual == TileVisualState::Paused,
            visual,
            audio_muted: true,
            viewer_count: 2,
            codec: Some("H264".into()),
        }
    }

    #[gpui::test]
    fn tile_emits_click_double_click_right_click_and_keyboard_actions(
        cx: &mut gpui::TestAppContext,
    ) {
        let actions = Rc::new(RefCell::new(Vec::new()));
        let tile = sample_tile(TileVisualState::Unwatched);
        let tile_key = tile.key.clone();

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(600.0), px(400.0)));
            TileHarness {
                tile,
                is_strip: false,
                is_focused: false,
                is_fullscreen: false,
                chrome_visible: true,
                focus_handle: cx.focus_handle(),
                holes: StageHoles::new(),
                actions: Rc::clone(&actions),
            }
        });
        cx.run_until_parked();

        let bounds = cx.debug_bounds("stage-tile-2-screen").expect("tile bounds");
        let center = bounds.center();

        // Single left click -> ClickTile.
        cx.simulate_click(center, Modifiers::default());
        // Double left click -> DoubleClickTile.
        cx.simulate_event(MouseDownEvent {
            position: center,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        // Right click -> OpenMenu(TileMenu(tile_key)).
        cx.simulate_mouse_down(center, MouseButton::Right, Modifiers::default());

        // Keyboard focus + Enter -> ClickTile; Shift+F10 -> OpenMenu(TileMenu(tile_key)).
        cx.update(|window, cx| {
            let fh = view.read(cx).focus_handle.clone();
            window.focus(&fh, cx);
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_keystrokes("shift-f10");

        let recorded = actions.borrow();
        assert_eq!(recorded.len(), 5);
        assert!(matches!(&recorded[0], Action::ClickTile(k) if *k == tile_key));
        assert!(matches!(&recorded[1], Action::DoubleClickTile(k) if *k == tile_key));
        assert!(matches!(
            &recorded[2],
            Action::OpenMenu(OpenMenu::TileMenu(k)) if *k == tile_key
        ));
        assert!(matches!(&recorded[3], Action::ClickTile(k) if *k == tile_key));
        assert!(matches!(
            &recorded[4],
            Action::OpenMenu(OpenMenu::TileMenu(k)) if *k == tile_key
        ));
    }

    #[gpui::test]
    fn fullscreen_hides_grid_and_strip_name_plates(cx: &mut gpui::TestAppContext) {
        let actions = Rc::new(RefCell::new(Vec::new()));
        let tile = sample_tile(TileVisualState::Playing);

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(600.0), px(400.0)));
            TileHarness {
                tile,
                is_strip: false,
                is_focused: false,
                is_fullscreen: false,
                chrome_visible: false,
                focus_handle: cx.focus_handle(),
                holes: StageHoles::new(),
                actions,
            }
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("stage-tile-2-screen-plate").is_some());

        // Entering fullscreen hides grid tile name plates.
        cx.update(|_window, cx| {
            view.update(cx, |h, cx| {
                h.is_fullscreen = true;
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("stage-tile-2-screen-plate").is_none());

        // Focused tile in fullscreen shows plate only while chrome is visible.
        cx.update(|_window, cx| {
            view.update(cx, |h, cx| {
                h.is_focused = true;
                h.chrome_visible = true;
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("stage-tile-2-screen-plate").is_some());
    }
}
