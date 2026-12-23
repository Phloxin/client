// Video stage view subscribed to `Changed::STAGE` (and menu open/close transitions on
// `Changed::OVERLAY`).
//
// Renders empty states, reconnecting plate, focused + collapsible strip or uniform 16:9 grid
// layouts over transparent `StageHoles` backed by `pylon-video-layer`, auto-hiding stage overlay
// controls (focused share volume bar, viewer count badge + deferred viewer list popover, strip
// chevron toggle, fullscreen button), and keyboard shortcuts (`F`, `F11`, Tab through tiles).

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    Anchor, AnyElement, App, Bounds, Context, CursorStyle, ElementId, Entity, FocusHandle,
    Focusable, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels,
    RenderImage, SharedString, Window, anchored, canvas, deferred, div, point, prelude::*, px,
};
use pylon_call_api::{AudioLevel, CallPhase, ClientId, ShareState, TileKey, VideoSource};
use pylon_client_state::{
    Action, Changed, ClientModel, FocusResolution, OpenMenu, StageTile, StreamPartition,
    TileVisualState,
    stream_view::{GRID_GAP, layout_uniform_tiles},
};
use pylon_ui::{
    Avatar, AvatarSize, Icon, icon, theme,
    widgets::{
        Button, ButtonSize, ButtonVariant, IconButton, PylonTooltipExt, Slider, SliderModel,
        SliderStyle,
    },
};
use pylon_video_layer::{ScaleFit, TileId, VideoLayerHandle};

use crate::{
    app::{ClientApp, ModelChanged},
    stage_hole::StageHoles,
    views::tile::{ActionSink, TileRenderSpec, render_tile},
};

/// Minimum interval between redundant `StagePointerMoved` actions while chrome is already visible.
const POINTER_MOVE_THROTTLE: Duration = Duration::from_millis(250);

/// One entry rendered inside the viewer-list popover.
#[derive(Clone)]
struct ViewerEntry {
    id: ClientId,
    name: String,
    avatar: Option<ArcImage>,
}

type ArcImage = std::sync::Arc<RenderImage>;

/// Per-frame read-only snapshot of stage state used by both `StageView` and GPUI tests.
struct StageSnapshot {
    in_call: bool,
    connected: bool,
    reconnecting: bool,
    share_starting: bool,
    camera_starting: bool,
    is_fullscreen: bool,
    tiles: Vec<StageTile>,
    focus: FocusResolution,
    partition: StreamPartition,
    strip_collapsed: bool,
    stage_chrome_visible: bool,
    stage_control_focused: bool,
    open_menu: Option<OpenMenu>,
    focused_stream_audio: Option<(ClientId, AudioLevel)>,
    viewers_for_focused: Vec<ViewerEntry>,
    viewers_for_popover: Option<(TileKey, Vec<ViewerEntry>)>,
    tile_ids: BTreeMap<TileKey, TileId>,
    avatars: BTreeMap<ClientId, ArcImage>,
    layer: Option<VideoLayerHandle>,
}

fn resolve_viewers(
    model: &ClientModel,
    tile: &TileKey,
    avatar_lookup: &dyn Fn(&ClientId) -> Option<ArcImage>,
) -> Vec<ViewerEntry> {
    if tile.source != VideoSource::Screen {
        return Vec::new();
    }
    let Some(active_ch) = model.active_channel() else {
        return Vec::new();
    };
    let Some(stream) = model
        .core
        .directory
        .streams
        .iter()
        .find(|s| &s.channel == active_ch && s.owner == tile.client)
    else {
        return Vec::new();
    };
    let me = model.self_id();
    stream
        .viewers
        .iter()
        .map(|id| {
            let name = if me == Some(id) {
                "You".to_string()
            } else {
                model
                    .core
                    .directory
                    .clients
                    .get(id)
                    .map(|c| c.name.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| "Unknown".to_string())
            };
            ViewerEntry {
                id: id.clone(),
                name,
                avatar: avatar_lookup(id),
            }
        })
        .collect()
}

fn snapshot_from_model(
    model: &ClientModel,
    is_fullscreen: bool,
    now: Instant,
    tile_id_lookup: impl Fn(&TileKey) -> Option<TileId>,
    avatar_lookup: impl Fn(&ClientId) -> Option<ArcImage>,
    layer: Option<VideoLayerHandle>,
) -> StageSnapshot {
    let tiles = model.stage_tiles(now);
    let focus = model.focus_resolution();
    let partition = model.stream_partition();

    let mut tile_ids = BTreeMap::new();
    let mut avatars = BTreeMap::new();
    for tile in &tiles {
        if let Some(tid) = tile_id_lookup(&tile.key) {
            tile_ids.insert(tile.key.clone(), tid);
        }
        if let Some(img) = avatar_lookup(&tile.key.client) {
            avatars.insert(tile.key.client.clone(), img);
        }
    }

    let host = model.server_host().unwrap_or("");
    let focused_tile = focus
        .focused
        .as_ref()
        .and_then(|fk| tiles.iter().find(|t| &t.key == fk));

    let focused_stream_audio = focused_tile
        .filter(|t| !t.is_self && t.key.source == VideoSource::Screen)
        .map(|t| {
            let level = model
                .core
                .settings
                .stream_audio(host, t.key.client.as_str());
            (t.key.client.clone(), level)
        });

    let viewers_for_focused = focused_tile
        .map(|t| resolve_viewers(model, &t.key, &avatar_lookup))
        .unwrap_or_default();

    let viewers_for_popover = match &model.ui.open_menu {
        Some(OpenMenu::ViewerList(key)) if tiles.iter().any(|t| &t.key == key) => {
            Some((key.clone(), resolve_viewers(model, key, &avatar_lookup)))
        }
        _ => None,
    };

    StageSnapshot {
        in_call: model.in_call(),
        connected: model.is_connected_call(),
        reconnecting: matches!(model.core.call.phase, CallPhase::Reconnecting { .. }),
        share_starting: matches!(model.core.share, ShareState::Starting),
        camera_starting: matches!(model.core.camera, ShareState::Starting),
        is_fullscreen,
        tiles,
        focus,
        partition,
        strip_collapsed: model.ui.strip_collapsed,
        stage_chrome_visible: model.ui.stage_chrome_visible,
        stage_control_focused: model.ui.stage_control_focused,
        open_menu: model.ui.open_menu.clone(),
        focused_stream_audio,
        viewers_for_focused,
        viewers_for_popover,
        tile_ids,
        avatars,
        layer,
    }
}

/// Interactive stage controller shared by `StageView` and simulated-input GPUI tests.
struct StageInner {
    holes: StageHoles,
    stage_focus: FocusHandle,
    tile_focus_handles: BTreeMap<TileKey, FocusHandle>,
    mute_focus: FocusHandle,
    chevron_focus: FocusHandle,
    fullscreen_focus: FocusHandle,
    viewer_badge_focus: FocusHandle,
    volume_slider: Entity<Slider>,
    volume_client: Rc<RefCell<Option<ClientId>>>,
    last_model_audio: Option<(ClientId, AudioLevel)>,
    last_non_zero_pct: Rc<Cell<f32>>,
    last_pointer_move_at: Option<Instant>,
    viewer_badge_bounds: Rc<Cell<Bounds<Pixels>>>,
    controls_focused: bool,
    on_action: ActionSink,
}

impl StageInner {
    fn new(on_action: ActionSink, cx: &mut App) -> Self {
        let volume_client: Rc<RefCell<Option<ClientId>>> = Rc::new(RefCell::new(None));
        let last_non_zero_pct = Rc::new(Cell::new(100.0_f32));

        let client_change = Rc::clone(&volume_client);
        let pct_change = Rc::clone(&last_non_zero_pct);
        let act_change = Rc::clone(&on_action);

        let client_commit = Rc::clone(&volume_client);
        let pct_commit = Rc::clone(&last_non_zero_pct);
        let act_commit = Rc::clone(&on_action);

        let volume_slider = cx.new(move |cx| {
            let model = SliderModel::new(0.0, 200.0, 1.0, 100.0, 100.0)
                .with_wheel_step(5.0)
                .with_tick(100.0);
            Slider::new(model, cx)
                .style(SliderStyle::Video)
                .on_change(move |v, _window, cx| {
                    let clamped = v.clamp(0.0, 200.0);
                    if clamped > 0.0 {
                        pct_change.set(clamped);
                    }
                    if let Some(client) = client_change.borrow().clone() {
                        act_change(
                            Action::SetStreamAudio {
                                client,
                                level: AudioLevel {
                                    gain: clamped / 100.0,
                                    muted: clamped <= 0.0,
                                },
                            },
                            cx,
                        );
                    }
                })
                .on_commit(move |v, _window, cx| {
                    let clamped = v.clamp(0.0, 200.0);
                    if clamped > 0.0 {
                        pct_commit.set(clamped);
                    }
                    if let Some(client) = client_commit.borrow().clone() {
                        act_commit(
                            Action::SetStreamAudio {
                                client,
                                level: AudioLevel {
                                    gain: clamped / 100.0,
                                    muted: clamped <= 0.0,
                                },
                            },
                            cx,
                        );
                    }
                })
        });

        Self {
            holes: StageHoles::new(),
            stage_focus: cx.focus_handle(),
            tile_focus_handles: BTreeMap::new(),
            mute_focus: cx.focus_handle(),
            chevron_focus: cx.focus_handle(),
            fullscreen_focus: cx.focus_handle(),
            viewer_badge_focus: cx.focus_handle(),
            volume_slider,
            volume_client,
            last_model_audio: None,
            last_non_zero_pct,
            last_pointer_move_at: None,
            viewer_badge_bounds: Rc::new(Cell::new(Bounds::default())),
            controls_focused: false,
            on_action,
        }
    }

    fn sync_volume_slider(&mut self, focused_audio: Option<&(ClientId, AudioLevel)>, cx: &mut App) {
        let Some((client, level)) = focused_audio else {
            *self.volume_client.borrow_mut() = None;
            self.last_model_audio = None;
            return;
        };

        let target_changed = self.volume_client.borrow().as_ref() != Some(client);
        let model_changed = self
            .last_model_audio
            .as_ref()
            .is_none_or(|(c, l)| c != client || *l != *level);

        if target_changed || model_changed {
            *self.volume_client.borrow_mut() = Some(client.clone());
            self.last_model_audio = Some((client.clone(), *level));
            let gain_pct = (level.gain * 100.0).round().clamp(0.0, 200.0);
            if gain_pct > 0.0 {
                self.last_non_zero_pct.set(gain_pct);
            }
            let display_pct = if level.muted { 0.0 } else { gain_pct };
            self.volume_slider.update(cx, |s, cx| {
                s.set_value(display_pct, cx);
            });
        }
    }

    fn sync_control_focus(&mut self, window: &Window, cx: &mut App) {
        let slider_focused = self.volume_slider.read(cx).focus_handle.is_focused(window);
        let any_focused = slider_focused
            || self.mute_focus.is_focused(window)
            || self.chevron_focus.is_focused(window)
            || self.fullscreen_focus.is_focused(window)
            || self.viewer_badge_focus.is_focused(window);
        if any_focused != self.controls_focused {
            self.controls_focused = any_focused;
            let on_action = Rc::clone(&self.on_action);
            cx.defer(move |cx| {
                on_action(Action::SetStageControlFocused(any_focused), cx);
            });
        }
    }

    fn focus_handle_for(&mut self, key: &TileKey, cx: &mut App) -> FocusHandle {
        self.tile_focus_handles
            .entry(key.clone())
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    fn render(
        &mut self,
        snap: &StageSnapshot,
        on_stage_resize: impl Fn(Bounds<Pixels>, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.sync_volume_slider(snap.focused_stream_audio.as_ref(), cx);
        self.sync_control_focus(window, cx);

        // Drop focus handles for removed tiles so the map stays bounded.
        self.tile_focus_handles
            .retain(|k, _| snap.tiles.iter().any(|t| &t.key == k));

        // Keep only video holes actively drawn this frame.
        let mut active_hole_ids: Vec<TileId> = Vec::new();
        for tile in &snap.tiles {
            let in_main = snap.partition.main.contains(&tile.key);
            let in_strip = !snap.strip_collapsed && snap.partition.strip.contains(&tile.key);
            if (in_main || in_strip)
                && matches!(
                    tile.visual,
                    TileVisualState::Playing | TileVisualState::Paused
                )
                && let Some(&tid) = snap.tile_ids.get(&tile.key)
            {
                active_hole_ids.push(tid);
            }
        }
        self.holes.retain_laid_out(&active_hole_ids);

        if !snap.in_call {
            return div()
                .id("stage-empty-no-call")
                .relative()
                .size_full()
                .bg(theme::gradient_surface())
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(px(theme::TEXT_MD))
                        .text_color(theme::text_2())
                        .child("Join a voice channel to talk."),
                )
                .into_any_element();
        }

        if snap.tiles.is_empty() {
            if snap.reconnecting {
                return div()
                    .id("stage-empty-reconnecting")
                    .relative()
                    .size_full()
                    .bg(theme::gradient_surface())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(render_reconnecting_plate())
                    .into_any_element();
            }

            let act_share = Rc::clone(&self.on_action);
            let act_cam = Rc::clone(&self.on_action);
            return div()
                .id("stage-empty-in-call")
                .relative()
                .size_full()
                .bg(theme::gradient_surface())
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(theme::SPACE_3))
                .child(icon(Icon::VideoOff, px(48.0), theme::text_3()))
                .child(
                    div()
                        .text_size(px(theme::TEXT_LG))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text_2())
                        .child("Nobody is sharing."),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(theme::SPACE_2))
                        .child(
                            div()
                                .id("stage-empty-share-wrap")
                                .debug_selector(|| "stage-empty-share".to_string())
                                .child(
                                    Button::new("stage-empty-share", "Share screen")
                                        .icon(Icon::ScreenShare)
                                        .variant(ButtonVariant::Primary)
                                        .size(ButtonSize::Md)
                                        .disabled(!snap.connected || snap.share_starting)
                                        .on_click(move |_, cx| {
                                            act_share(Action::ToggleShare, cx);
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .id("stage-empty-cam-wrap")
                                .debug_selector(|| "stage-empty-cam".to_string())
                                .child(
                                    Button::new("stage-empty-cam", "Start camera")
                                        .icon(Icon::Video)
                                        .variant(ButtonVariant::Secondary)
                                        .size(ButtonSize::Md)
                                        .disabled(!snap.connected || snap.camera_starting)
                                        .on_click(move |_, cx| {
                                            act_cam(Action::ToggleCamera, cx);
                                        }),
                                ),
                        ),
                )
                .into_any_element();
        }

        let chrome_visible = snap.stage_chrome_visible
            || snap.stage_control_focused
            || matches!(
                snap.open_menu,
                Some(OpenMenu::TileMenu(_) | OpenMenu::ViewerList(_))
            );

        let tile_by_key = |k: &TileKey| snap.tiles.iter().find(|t| &t.key == k);
        let area = self.holes.area();
        let has_strip_tiles = !snap.partition.strip.is_empty();
        let show_strip = has_strip_tiles && !snap.strip_collapsed;
        let strip_h = if show_strip {
            theme::STRIP_TILE_HEIGHT + theme::SPACE_3
        } else {
            0.0
        };
        let stage_pad = if snap.is_fullscreen {
            0.0
        } else {
            theme::STAGE_PADDING
        };

        let mut z_order = 0i32;
        let main_area = if snap.partition.main.len() == 1 {
            let key = &snap.partition.main[0];
            if let Some(tile) = tile_by_key(key) {
                let tid = snap.tile_ids.get(key).copied();
                let avatar = snap.avatars.get(&tile.key.client).cloned();
                let fh = self.focus_handle_for(key, cx);
                let is_focused = snap.focus.focused.as_ref() == Some(key);
                let z = z_order;
                z_order += 1;
                div()
                    .flex_1()
                    .size_full()
                    .child(render_tile(
                        TileRenderSpec {
                            tile,
                            tile_id: tid,
                            z_order: z,
                            fit: ScaleFit::Contain,
                            is_strip: false,
                            is_focused,
                            is_fullscreen: snap.is_fullscreen,
                            chrome_visible,
                            focus_handle: fh,
                            layer: snap.layer.clone(),
                            avatar,
                            holes: &self.holes,
                            on_action: Rc::clone(&self.on_action),
                        },
                        window,
                    ))
                    .into_any_element()
            } else {
                div().flex_1().into_any_element()
            }
        } else {
            let (avail_w, avail_h) = match area {
                Some(b) => (
                    (f32::from(b.size.width) - 2.0 * stage_pad).max(64.0),
                    (f32::from(b.size.height) - 2.0 * stage_pad - strip_h).max(64.0),
                ),
                None => (960.0, 540.0),
            };
            let grid = layout_uniform_tiles(avail_w, avail_h, snap.partition.main.len(), GRID_GAP);
            let mut grid_children = Vec::new();
            for (idx, key) in snap.partition.main.iter().enumerate() {
                if let (Some(tile), Some(pos)) = (tile_by_key(key), grid.positions.get(idx)) {
                    let tid = snap.tile_ids.get(key).copied();
                    let avatar = snap.avatars.get(&tile.key.client).cloned();
                    let fh = self.focus_handle_for(key, cx);
                    let z = z_order;
                    z_order += 1;
                    grid_children.push(
                        div()
                            .absolute()
                            .left(px(pos.left))
                            .top(px(pos.top))
                            .w(px(grid.tile_width))
                            .h(px(grid.tile_height))
                            .child(render_tile(
                                TileRenderSpec {
                                    tile,
                                    tile_id: tid,
                                    z_order: z,
                                    fit: ScaleFit::Contain,
                                    is_strip: false,
                                    is_focused: false,
                                    is_fullscreen: snap.is_fullscreen,
                                    chrome_visible,
                                    focus_handle: fh,
                                    layer: snap.layer.clone(),
                                    avatar,
                                    holes: &self.holes,
                                    on_action: Rc::clone(&self.on_action),
                                },
                                window,
                            )),
                    );
                }
            }
            div()
                .relative()
                .flex_1()
                .size_full()
                .children(grid_children)
                .into_any_element()
        };

        let strip_el = show_strip.then(|| {
            let mut thumbs = Vec::new();
            for key in &snap.partition.strip {
                if let Some(tile) = tile_by_key(key) {
                    let tid = snap.tile_ids.get(key).copied();
                    let avatar = snap.avatars.get(&tile.key.client).cloned();
                    let fh = self.focus_handle_for(key, cx);
                    let z = z_order;
                    z_order += 1;
                    thumbs.push(
                        div()
                            .flex_none()
                            .w(px(theme::STRIP_TILE_WIDTH))
                            .h(px(theme::STRIP_TILE_HEIGHT))
                            .child(render_tile(
                                TileRenderSpec {
                                    tile,
                                    tile_id: tid,
                                    z_order: z,
                                    fit: ScaleFit::Cover,
                                    is_strip: true,
                                    is_focused: false,
                                    is_fullscreen: snap.is_fullscreen,
                                    chrome_visible,
                                    focus_handle: fh,
                                    layer: snap.layer.clone(),
                                    avatar,
                                    holes: &self.holes,
                                    on_action: Rc::clone(&self.on_action),
                                },
                                window,
                            )),
                    );
                }
            }
            div()
                .id("stage-thumbnail-strip")
                .debug_selector(|| "stage-thumbnail-strip".to_string())
                .flex_none()
                .w_full()
                .flex()
                .items_center()
                .justify_start()
                .gap(px(theme::STRIP_GAP))
                .pt(px(theme::SPACE_3))
                .children(thumbs)
        });

        // Overlay: viewer count badge (top-right of main area).
        let viewer_badge_el = self.render_viewer_badge(snap, chrome_visible);

        // Overlay: bottom bar over main area (strip chevron centered; volume + fullscreen right).
        let bottom_controls_el = self.render_bottom_controls(snap, chrome_visible, window, cx);

        // Overlay: reconnecting plate when pictures have stopped during voice reconnection.
        let pictures_stopped = !snap
            .tiles
            .iter()
            .any(|t| t.visual == TileVisualState::Playing);
        let reconnecting_overlay = (snap.reconnecting && pictures_stopped).then(|| {
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(render_reconnecting_plate())
        });

        // Deferred viewer list popover directly over video without hiding or pausing any tile.
        let viewer_popover_el = self.render_viewer_popover(snap);

        let main_wrapper = div()
            .relative()
            .flex_1()
            .size_full()
            .child(main_area)
            .children(viewer_badge_el)
            .children(bottom_controls_el)
            .children(reconnecting_overlay);

        let act_move = Rc::clone(&self.on_action);
        let chrome_currently_visible = snap.stage_chrome_visible;
        let last_move = self.last_pointer_move_at;
        let last_move_cell = Rc::new(Cell::new(last_move));
        let last_move_write = Rc::clone(&last_move_cell);

        let act_key = Rc::clone(&self.on_action);

        let root = div()
            .id("stage-root")
            .relative()
            .size_full()
            .track_focus(&self.stage_focus)
            .on_mouse_move(move |_ev: &MouseMoveEvent, _, cx| {
                let now = Instant::now();
                let due = !chrome_currently_visible
                    || last_move_write.get().is_none_or(|prev| {
                        now.saturating_duration_since(prev) >= POINTER_MOVE_THROTTLE
                    });
                if due {
                    last_move_write.set(Some(now));
                    act_move(Action::StagePointerMoved, cx);
                }
            })
            .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                let k = ev.keystroke.key.as_str();
                let plain = !ev.keystroke.modifiers.control
                    && !ev.keystroke.modifiers.alt
                    && !ev.keystroke.modifiers.platform;
                if (k == "f" && plain) || k == "f11" {
                    cx.stop_propagation();
                    act_key(Action::ToggleFullscreen, cx);
                }
            })
            .child(
                self.holes
                    .background_canvas_on_resize(theme::canvas(), on_stage_resize),
            )
            .child(
                div()
                    .relative()
                    .size_full()
                    .p(px(stage_pad))
                    .flex()
                    .flex_col()
                    .child(main_wrapper)
                    .children(strip_el),
            )
            .children(viewer_popover_el)
            .into_any_element();

        self.last_pointer_move_at = last_move_cell.get();
        root
    }

    fn render_viewer_badge(
        &self,
        snap: &StageSnapshot,
        chrome_visible: bool,
    ) -> Option<AnyElement> {
        let focused_key = snap.focus.focused.as_ref()?;
        let focused_tile = snap.tiles.iter().find(|t| &t.key == focused_key)?;
        let count = snap
            .viewers_for_focused
            .len()
            .max(focused_tile.viewer_count);
        let popover_open = matches!(
            &snap.open_menu,
            Some(OpenMenu::ViewerList(k)) if k == focused_key
        );
        if count == 0 && !popover_open {
            return None;
        }
        if !chrome_visible && !popover_open {
            return None;
        }

        let bounds_write = Rc::clone(&self.viewer_badge_bounds);
        let key_click = focused_key.clone();
        let act_click = Rc::clone(&self.on_action);
        let key_kb = focused_key.clone();
        let act_kb = Rc::clone(&self.on_action);
        let fh = self.viewer_badge_focus.clone();
        let fh_down = fh.clone();

        Some(
            div()
                .id("stage-viewer-badge")
                .debug_selector(|| "stage-viewer-badge".to_string())
                .absolute()
                .right(px(theme::SPACE_3))
                .top(px(theme::SPACE_3))
                .h(px(theme::STAGE_BUTTON_SIZE))
                .px(px(theme::SPACE_2))
                .rounded(px(theme::RADIUS_MD))
                .bg(theme::plate())
                .border_1()
                .border_color(if popover_open {
                    theme::primary()
                } else {
                    theme::hairline()
                })
                .focus_visible(|s| s.border_2().border_color(theme::focus_ring()))
                .cursor(CursorStyle::PointingHand)
                .tab_stop(true)
                .track_focus(&fh)
                .pylon_tooltip("Viewers")
                .flex()
                .items_center()
                .gap(px(6.0))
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
                .child(icon(Icon::Eye, px(16.0), theme::text()))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .font_features(theme::tabular_nums())
                        .text_color(theme::text())
                        .child(count.to_string()),
                )
                .on_mouse_down(MouseButton::Left, move |_: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&fh_down, cx);
                    if popover_open {
                        act_click(Action::CloseMenu, cx);
                    } else {
                        act_click(
                            Action::OpenMenu(OpenMenu::ViewerList(key_click.clone())),
                            cx,
                        );
                    }
                })
                .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                    if matches!(ev.keystroke.key.as_str(), "enter" | "space" | " ") {
                        cx.stop_propagation();
                        if popover_open {
                            act_kb(Action::CloseMenu, cx);
                        } else {
                            act_kb(Action::OpenMenu(OpenMenu::ViewerList(key_kb.clone())), cx);
                        }
                    }
                })
                .into_any_element(),
        )
    }

    fn render_viewer_popover(&self, snap: &StageSnapshot) -> Option<AnyElement> {
        let (_key, viewers) = snap.viewers_for_popover.as_ref()?;
        let act_close = Rc::clone(&self.on_action);
        let act_close_right = Rc::clone(&self.on_action);
        let act_esc = Rc::clone(&self.on_action);

        let rows: Vec<AnyElement> = if viewers.is_empty() {
            vec![
                div()
                    .py(px(theme::SPACE_1))
                    .text_size(px(theme::TEXT_SM))
                    .text_color(theme::text_2())
                    .child("No viewers")
                    .into_any_element(),
            ]
        } else {
            viewers
                .iter()
                .map(|v| {
                    let row_id = format!("stage-viewer-row-{}", v.id.as_str());
                    let row_debug = row_id.clone();
                    div()
                        .id(ElementId::Name(SharedString::from(row_id)))
                        .debug_selector(move || row_debug.clone())
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_2))
                        .py(px(4.0))
                        .child(
                            Avatar::new(v.name.clone())
                                .image(v.avatar.clone())
                                .size(AvatarSize::Xs),
                        )
                        .child(
                            div()
                                .text_size(px(theme::TEXT_SM))
                                .text_color(theme::text())
                                .child(v.name.clone()),
                        )
                        .into_any_element()
                })
                .collect()
        };

        let panel = div()
            .id("stage-viewer-popover")
            .debug_selector(|| "stage-viewer-popover".to_string())
            .w(px(220.0))
            .p(px(theme::SPACE_3))
            .rounded(px(theme::MENU_RADIUS))
            .bg(theme::canvas())
            .border_1()
            .border_color(theme::border())
            .shadow(theme::floating_shadows())
            .occlude()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_1))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    act_esc(Action::CloseMenu, cx);
                }
            })
            .child(
                div()
                    .pb(px(theme::SPACE_1))
                    .border_b_1()
                    .border_color(theme::hairline())
                    .text_size(px(theme::TEXT_XS))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_2())
                    .child(format!("Watching ({})", viewers.len())),
            )
            .children(rows);

        let anchor_bounds = self.viewer_badge_bounds.get();
        let anchored_panel = if f32::from(anchor_bounds.size.width) > 0.0 {
            anchored()
                .anchor(Anchor::TopRight)
                .attach(anchor_bounds, Anchor::BottomRight)
                .offset(point(px(0.0), px(6.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(panel)
        } else {
            anchored()
                .anchor(Anchor::TopRight)
                .position(point(px(1240.0), px(56.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(panel)
        };

        let backdrop = div()
            .id("stage-viewer-popover-backdrop")
            .absolute()
            .inset_0()
            .size_full()
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                act_close(Action::CloseMenu, cx);
            })
            .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                cx.stop_propagation();
                act_close_right(Action::CloseMenu, cx);
            })
            .child(anchored_panel);

        Some(deferred(backdrop).with_priority(25).into_any_element())
    }

    fn render_bottom_controls(
        &self,
        snap: &StageSnapshot,
        chrome_visible: bool,
        _window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let has_strip = !snap.partition.strip.is_empty();
        // Keep the collapsed-strip chevron accessible when not in fullscreen so hidden tiles
        // remain discoverable; hide all overlay controls when idle in fullscreen or no controls
        // apply.
        let show_chevron =
            has_strip && (chrome_visible || (snap.strip_collapsed && !snap.is_fullscreen));
        let show_right_controls = chrome_visible;
        if !show_chevron && !show_right_controls {
            return None;
        }

        let chevron_el = show_chevron.then(|| {
            let act_toggle = Rc::clone(&self.on_action);
            let icon_kind = if snap.strip_collapsed {
                Icon::ChevronUp
            } else {
                Icon::ChevronDown
            };
            let tip = if snap.strip_collapsed {
                "Show stream strip"
            } else {
                "Hide stream strip"
            };
            div()
                .id("stage-strip-chevron-wrap")
                .debug_selector(|| "stage-strip-chevron".to_string())
                .rounded(px(theme::RADIUS_MD))
                .bg(theme::plate())
                .border_1()
                .border_color(theme::hairline())
                .pylon_tooltip(tip)
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    IconButton::new("stage-strip-chevron", icon_kind)
                        .variant(ButtonVariant::Ghost)
                        .size(px(theme::STAGE_BUTTON_SIZE))
                        .icon_size(px(18.0))
                        .focus_handle(self.chevron_focus.clone())
                        .on_click(move |_, cx| {
                            act_toggle(Action::ToggleStripCollapsed, cx);
                        }),
                )
        });

        let volume_el = (show_right_controls && snap.focused_stream_audio.is_some()).then(|| {
            let slider_val = self.volume_slider.read(cx).value();
            let muted = slider_val <= 0.0;
            let vol_icon = if muted {
                Icon::VolumeOff
            } else if slider_val <= 100.0 {
                Icon::Volume2
            } else {
                Icon::Volume
            };
            let readout = format!("{}%", slider_val.round() as i32);

            let slider_mute = self.volume_slider.clone();
            let client_mute = Rc::clone(&self.volume_client);
            let last_pct_mute = Rc::clone(&self.last_non_zero_pct);
            let act_mute = Rc::clone(&self.on_action);

            div()
                .id("stage-volume-bar")
                .h(px(theme::STAGE_BUTTON_SIZE))
                .px(px(theme::SPACE_2))
                .rounded(px(theme::RADIUS_MD))
                .bg(theme::plate())
                .border_1()
                .border_color(theme::hairline())
                .flex()
                .items_center()
                .gap(px(theme::SPACE_2))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .id("stage-volume-mute-wrap")
                        .debug_selector(|| "stage-volume-mute".to_string())
                        .pylon_tooltip(if muted {
                            "Unmute stream"
                        } else {
                            "Mute stream"
                        })
                        .child(
                            IconButton::new("stage-volume-mute", vol_icon)
                                .variant(if muted {
                                    ButtonVariant::Danger
                                } else {
                                    ButtonVariant::Ghost
                                })
                                .size(px(26.0))
                                .icon_size(px(16.0))
                                .focus_handle(self.mute_focus.clone())
                                .on_click(move |_, cx| {
                                    let current = slider_mute.read(cx).value();
                                    let (next_val, level) = if current <= 0.0 {
                                        let restore = last_pct_mute.get().clamp(1.0, 200.0);
                                        (
                                            restore,
                                            AudioLevel {
                                                gain: restore / 100.0,
                                                muted: false,
                                            },
                                        )
                                    } else {
                                        last_pct_mute.set(current);
                                        (
                                            0.0,
                                            AudioLevel {
                                                gain: current / 100.0,
                                                muted: true,
                                            },
                                        )
                                    };
                                    slider_mute.update(cx, |s, cx| s.set_value(next_val, cx));
                                    if let Some(client) = client_mute.borrow().clone() {
                                        act_mute(Action::SetStreamAudio { client, level }, cx);
                                    }
                                }),
                        ),
                )
                .child(
                    div()
                        .id("stage-volume-slider")
                        .debug_selector(|| "stage-volume-slider".to_string())
                        .w(px(96.0))
                        .flex()
                        .items_center()
                        .child(self.volume_slider.clone()),
                )
                .child(
                    div()
                        .w(px(36.0))
                        .text_right()
                        .text_size(px(theme::TEXT_XS))
                        .font_weight(FontWeight::MEDIUM)
                        .font_features(theme::tabular_nums())
                        .text_color(if muted {
                            theme::text_2()
                        } else {
                            theme::text()
                        })
                        .child(readout),
                )
        });

        let fullscreen_el = show_right_controls.then(|| {
            let act_fs = Rc::clone(&self.on_action);
            let fs_icon = if snap.is_fullscreen {
                Icon::Minimize
            } else {
                Icon::Maximize
            };
            let tip = if snap.is_fullscreen {
                "Exit fullscreen (F)"
            } else {
                "Fullscreen (F)"
            };
            div()
                .id("stage-fullscreen-wrap")
                .debug_selector(|| "stage-fullscreen-btn".to_string())
                .rounded(px(theme::RADIUS_MD))
                .bg(theme::plate())
                .border_1()
                .border_color(theme::hairline())
                .pylon_tooltip(tip)
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    IconButton::new("stage-fullscreen-btn", fs_icon)
                        .variant(ButtonVariant::Ghost)
                        .size(px(theme::STAGE_BUTTON_SIZE))
                        .icon_size(px(16.0))
                        .focus_handle(self.fullscreen_focus.clone())
                        .on_click(move |_, cx| {
                            act_fs(Action::ToggleFullscreen, cx);
                        }),
                )
        });

        Some(
            div()
                .id("stage-bottom-controls")
                .absolute()
                .left(px(theme::SPACE_3))
                .right(px(theme::SPACE_3))
                .bottom(px(theme::SPACE_3))
                .h(px(theme::STAGE_BUTTON_SIZE))
                .flex()
                .items_center()
                .child(div().flex_1())
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .children(chevron_el),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(theme::SPACE_2))
                        .children(volume_el)
                        .children(fullscreen_el),
                )
                .into_any_element(),
        )
    }
}

fn render_reconnecting_plate() -> impl IntoElement {
    div()
        .id("stage-reconnecting-plate")
        .debug_selector(|| "stage-reconnecting-plate".to_string())
        .px(px(theme::SPACE_4))
        .py(px(theme::SPACE_3))
        .rounded(px(theme::RADIUS_MD))
        .bg(theme::plate())
        .border_1()
        .border_color(theme::border())
        .flex()
        .items_center()
        .gap(px(theme::SPACE_2))
        .child(icon(Icon::AlertTriangle, px(16.0), theme::warning()))
        .child(
            div()
                .text_size(px(theme::TEXT_SM))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child("Reconnecting…"),
        )
}

pub struct StageView {
    app: Entity<ClientApp>,
    inner: StageInner,
    last_open_menu: Option<OpenMenu>,
}

impl StageView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        let initial_menu = app.read(cx).model().ui.open_menu.clone();
        cx.subscribe(&app, |this, app, ev: &ModelChanged, cx| {
            let next_menu = app.read(cx).model().ui.open_menu.clone();
            let menu_changed = this.last_open_menu != next_menu;
            this.last_open_menu = next_menu;
            if ev.0.intersects(Changed::STAGE)
                || (ev.0.intersects(Changed::OVERLAY) && menu_changed)
            {
                cx.notify();
            }
        })
        .detach();

        let app_act = app.clone();
        let on_action: ActionSink = Rc::new(move |action, cx| {
            app_act.update(cx, |app, cx| app.act(action, cx));
        });
        let inner = StageInner::new(on_action, cx);
        Self {
            app,
            inner,
            last_open_menu: initial_menu,
        }
    }
}

impl Focusable for StageView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.inner.stage_focus.clone()
    }
}

impl Render for StageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let snap = {
            let app = self.app.read(cx);
            let m = app.model();
            let is_fullscreen = window.is_fullscreen() || m.host.window.fullscreen;
            snapshot_from_model(
                m,
                is_fullscreen,
                now,
                |k| app.tile_id_for(k),
                |c| app.avatar_for_client(c),
                app.layer(),
            )
        };

        let is_grid = snap.partition.main.len() > 1;
        let weak = cx.weak_entity();
        self.inner.render(
            &snap,
            move |_bounds, cx| {
                if is_grid {
                    let _ = weak.update(cx, |_, cx| cx.notify());
                }
            },
            window,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{Modifiers, size};
    use pylon_call_api::{
        AccountState, CallState, ChannelId, ChannelInfo, ChannelKind, ClientCommand, ClientEvent,
        ClientInfo, Directory, EventLink, Presence, RemoteVideo, SinkId, StreamInfo, StreamKey,
        WatchState,
    };
    use pylon_client_state::{HostChange, STAGE_CHROME_DURATION, VideoState, WindowHost};

    use super::*;

    fn test_stream_key(name: &str) -> StreamKey {
        serde_json::from_value(serde_json::Value::String(name.to_string()))
            .expect("valid stream key")
    }

    fn seed_multi_tile_model(now: Instant) -> ClientModel {
        let mut model = ClientModel::new_at(now, 1_700_000_000_000);
        let me = ClientId::from(1);
        let mia = ClientId::from(2);
        let ana = ClientId::from(3);
        let ben = ClientId::from(4);
        let ch = ChannelId::from(100);

        let _ = model.event(
            ClientEvent::Account(AccountState::Online {
                me: me.clone(),
                server: "pylon.example:8443".into(),
                link: EventLink::Connected,
            }),
            now,
        );
        let mut clients = BTreeMap::new();
        for (id, name) in [
            (me.clone(), "chris"),
            (mia.clone(), "mia"),
            (ana.clone(), "ana"),
            (ben.clone(), "ben"),
        ] {
            clients.insert(
                id,
                ClientInfo {
                    name: name.into(),
                    presence: Presence::Online,
                    avatar: None,
                },
            );
        }
        let _ = model.event(
            ClientEvent::Directory(Arc::new(Directory {
                server_name: "Pylon HQ".into(),
                channels: vec![ChannelInfo {
                    id: ch.clone(),
                    name: "General".into(),
                    kind: ChannelKind::Voice,
                    participants: Vec::new(),
                }],
                clients,
                voice: BTreeMap::new(),
                streams: vec![StreamInfo {
                    key: test_stream_key("stream-mia"),
                    owner: mia.clone(),
                    channel: ch.clone(),
                    viewers: vec![me, ana.clone()],
                }],
            })),
            now,
        );
        let _ = model.event(
            ClientEvent::Call(CallState {
                phase: CallPhase::Connected { channel: ch },
                ..Default::default()
            }),
            now,
        );

        let mia_screen = TileKey {
            client: mia,
            source: VideoSource::Screen,
        };
        let ana_cam = TileKey {
            client: ana,
            source: VideoSource::Camera,
        };
        let ben_screen = TileKey {
            client: ben,
            source: VideoSource::Screen,
        };
        let _ = model.event(
            ClientEvent::Video(vec![
                RemoteVideo {
                    tile: mia_screen.clone(),
                    stream: Some(test_stream_key("stream-mia")),
                    paused: false,
                    watch: WatchState::Yes,
                    sink: Some(SinkId(1)),
                    codec: Some("H264".into()),
                },
                RemoteVideo {
                    tile: ana_cam,
                    stream: None,
                    paused: false,
                    watch: WatchState::No,
                    sink: None,
                    codec: None,
                },
                RemoteVideo {
                    tile: ben_screen,
                    stream: None,
                    paused: false,
                    watch: WatchState::No,
                    sink: None,
                    codec: None,
                },
            ]),
            now,
        );
        let _ = model.host(HostChange::PictureSize(mia_screen, (1920, 1080)), now);
        model
    }

    struct StageHarness {
        model: Rc<RefCell<ClientModel>>,
        actions: Rc<RefCell<Vec<Action>>>,
        commands: Rc<RefCell<Vec<ClientCommand>>>,
        inner: StageInner,
        now: Rc<Cell<Instant>>,
    }

    impl StageHarness {
        fn new(model: ClientModel, now: Instant, cx: &mut Context<Self>) -> Self {
            let model_rc = Rc::new(RefCell::new(model));
            let actions = Rc::new(RefCell::new(Vec::new()));
            let commands = Rc::new(RefCell::new(Vec::new()));
            let now_cell = Rc::new(Cell::new(now));

            let entity = cx.entity();
            let model_act = Rc::clone(&model_rc);
            let actions_act = Rc::clone(&actions);
            let commands_act = Rc::clone(&commands);
            let now_act = Rc::clone(&now_cell);

            let on_action: ActionSink = Rc::new(move |action, cx| {
                actions_act.borrow_mut().push(action.clone());
                let t = now_act.get();
                let outcome = model_act.borrow_mut().act(action, t);
                commands_act.borrow_mut().extend(outcome.commands);

                // Mirror `RootView`'s fullscreen reconciliation in headless tests.
                let wants_fs = model_act.borrow().wants_fullscreen();
                let cur_win = model_act.borrow().host.window;
                if wants_fs != cur_win.fullscreen {
                    let _ = model_act.borrow_mut().host(
                        HostChange::Window(WindowHost {
                            fullscreen: wants_fs,
                            ..cur_win
                        }),
                        t,
                    );
                }

                entity.update(cx, |_, cx| cx.notify());
            });

            let inner = StageInner::new(on_action, cx);
            Self {
                model: model_rc,
                actions,
                commands,
                inner,
                now: now_cell,
            }
        }
    }

    impl Render for StageHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let m = self.model.borrow().clone();
            let is_fs = m.host.window.fullscreen;
            let snap = snapshot_from_model(
                &m,
                is_fs,
                self.now.get(),
                |k| Some(TileId(k.client.as_str().parse().unwrap_or(1))),
                |_| None,
                None,
            );
            let weak = cx.weak_entity();
            let is_grid = snap.partition.main.len() > 1;
            div().size_full().child(self.inner.render(
                &snap,
                move |_, cx| {
                    if is_grid {
                        let _ = weak.update(cx, |_, cx| cx.notify());
                    }
                },
                window,
                cx,
            ))
        }
    }

    #[gpui::test]
    fn stage_empty_in_call_buttons_dispatch_share_and_camera_toggles(
        cx: &mut gpui::TestAppContext,
    ) {
        let now = Instant::now();
        let mut model = ClientModel::new_at(now, 1_700_000_000_000);
        let ch = ChannelId::from(100);
        let _ = model.event(
            ClientEvent::Account(AccountState::Online {
                me: ClientId::from(1),
                server: "pylon.example:8443".into(),
                link: EventLink::Connected,
            }),
            now,
        );
        let _ = model.event(
            ClientEvent::Call(CallState {
                phase: CallPhase::Connected { channel: ch },
                ..Default::default()
            }),
            now,
        );

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1000.0), px(700.0)));
            StageHarness::new(model, now, cx)
        });
        cx.run_until_parked();

        let share_b = cx
            .debug_bounds("stage-empty-share")
            .expect("Share screen button");
        cx.simulate_click(share_b.center(), Modifiers::default());

        let cam_b = cx
            .debug_bounds("stage-empty-cam")
            .expect("Start camera button");
        cx.simulate_click(cam_b.center(), Modifiers::default());
        cx.run_until_parked();

        assert!(view.read_with(cx, |h, _| {
            let acts = h.actions.borrow();
            acts.iter().any(|a| matches!(a, Action::ToggleShare))
                && acts.iter().any(|a| matches!(a, Action::ToggleCamera))
        }));
    }

    #[gpui::test]
    fn stage_tile_click_double_click_strip_chevron_and_fullscreen_toggle(
        cx: &mut gpui::TestAppContext,
    ) {
        let now = Instant::now();
        let mia_screen = TileKey {
            client: ClientId::from(2),
            source: VideoSource::Screen,
        };
        let ana_cam = TileKey {
            client: ClientId::from(3),
            source: VideoSource::Camera,
        };
        let model = seed_multi_tile_model(now);

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1200.0), px(800.0)));
            StageHarness::new(model, now, cx)
        });
        cx.run_until_parked();

        // Strip is visible initially with ana's unwatched camera tile.
        assert!(cx.debug_bounds("stage-thumbnail-strip").is_some());
        let ana_bounds = cx
            .debug_bounds("stage-tile-3-camera")
            .expect("ana thumbnail bounds");

        // Clicking unwatched strip tile emits Watch(ana_cam, true).
        cx.simulate_click(ana_bounds.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands
                .borrow()
                .iter()
                .any(|c| matches!(c, ClientCommand::Watch { tile, on: true } if *tile == ana_cam))
        }));

        // Moving pointer over stage reveals overlay controls (chevron, volume bar, fullscreen).
        cx.simulate_mouse_move(point(px(400.0), px(300.0)), None, Modifiers::default());
        cx.run_until_parked();
        let chevron_b = cx
            .debug_bounds("stage-strip-chevron")
            .expect("strip chevron bounds");

        // Clicking strip chevron collapses the strip and removes strip tiles from laid_out().
        cx.simulate_click(chevron_b.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| h.model.borrow().ui.strip_collapsed));
        assert!(cx.debug_bounds("stage-thumbnail-strip").is_none());
        assert_eq!(
            view.read_with(cx, |h, _| h.model.borrow().laid_out()),
            vec![mia_screen.clone()]
        );

        // Clicking strip chevron again expands the strip.
        let chevron_b2 = cx
            .debug_bounds("stage-strip-chevron")
            .expect("expanded chevron bounds");
        cx.simulate_click(chevron_b2.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(!view.read_with(cx, |h, _| h.model.borrow().ui.strip_collapsed));
        assert!(cx.debug_bounds("stage-thumbnail-strip").is_some());

        // Clicking fullscreen button toggles fullscreen on.
        let fs_b = cx
            .debug_bounds("stage-fullscreen-btn")
            .expect("fullscreen button bounds");
        cx.simulate_click(fs_b.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| h.model.borrow().host.window.fullscreen));

        // Pressing F toggles fullscreen off.
        cx.update(|window, cx| {
            let fh = view.read(cx).inner.stage_focus.clone();
            window.focus(&fh, cx);
        });
        cx.simulate_keystrokes("f");
        cx.run_until_parked();
        assert!(!view.read_with(cx, |h, _| h.model.borrow().host.window.fullscreen));

        // Double-clicking focused tile toggles fullscreen back on.
        let mia_bounds = cx
            .debug_bounds("stage-tile-2-screen")
            .expect("mia tile bounds");
        cx.simulate_event(MouseDownEvent {
            position: mia_bounds.center(),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| h.model.borrow().host.window.fullscreen));
    }

    #[gpui::test]
    fn focused_share_volume_slider_mute_reset_and_viewer_popover(cx: &mut gpui::TestAppContext) {
        let now = Instant::now();
        let model = seed_multi_tile_model(now);

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1200.0), px(800.0)));
            StageHarness::new(model, now, cx)
        });
        cx.run_until_parked();

        // Reveal overlay chrome via pointer movement.
        cx.simulate_mouse_move(point(px(400.0), px(300.0)), None, Modifiers::default());
        cx.run_until_parked();

        // Click mute button on focused share volume bar -> emits muted SetStreamAudio.
        let mute_b = cx
            .debug_bounds("stage-volume-mute")
            .expect("volume mute button bounds");
        cx.simulate_click(mute_b.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands.borrow().last().is_some_and(|c| {
                matches!(
                    c,
                    ClientCommand::SetStreamAudio { client, level }
                        if *client == ClientId::from(2) && level.muted
                )
            })
        }));

        // Click mute button again -> unmutes back to 100%.
        cx.simulate_click(mute_b.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands.borrow().last().is_some_and(|c| {
                matches!(
                    c,
                    ClientCommand::SetStreamAudio { client, level }
                        if *client == ClientId::from(2) && !level.muted && (level.gain - 1.0).abs() < 1e-4
                )
            })
        }));

        // Drag volume slider right past 100% -> emits > 1.0 gain, then double-click resets to 1.0.
        let slider_b = cx
            .debug_bounds("stage-volume-slider")
            .expect("volume slider bounds");
        let right_edge = point(
            slider_b.origin.x + slider_b.size.width - px(2.0),
            slider_b.center().y,
        );
        cx.simulate_mouse_down(right_edge, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(right_edge, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands.borrow().last().is_some_and(|c| {
                matches!(
                    c,
                    ClientCommand::SetStreamAudio { client, level }
                        if *client == ClientId::from(2) && !level.muted && level.gain > 1.5
                )
            })
        }));

        cx.simulate_event(MouseDownEvent {
            position: slider_b.center(),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands.borrow().last().is_some_and(|c| {
                matches!(
                    c,
                    ClientCommand::SetStreamAudio { client, level }
                        if *client == ClientId::from(2) && !level.muted && (level.gain - 1.0).abs() < 1e-4
                )
            })
        }));

        // Click viewer badge -> opens deferred viewer list popover listing both viewers.
        let badge_b = cx
            .debug_bounds("stage-viewer-badge")
            .expect("viewer badge bounds");
        cx.simulate_click(badge_b.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("stage-viewer-popover").is_some());
        assert!(cx.debug_bounds("stage-viewer-row-1").is_some());
        assert!(cx.debug_bounds("stage-viewer-row-3").is_some());

        // Clicking backdrop outside popover closes it without hiding any tile.
        cx.simulate_mouse_down(
            point(px(10.0), px(10.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        cx.run_until_parked();
        assert!(cx.debug_bounds("stage-viewer-popover").is_none());
    }

    #[gpui::test]
    fn stage_chrome_auto_hides_after_four_seconds_and_reconnecting_plate_renders(
        cx: &mut gpui::TestAppContext,
    ) {
        let now = Instant::now();
        let model = seed_multi_tile_model(now);

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1200.0), px(800.0)));
            StageHarness::new(model, now, cx)
        });
        cx.run_until_parked();

        // Initially hidden until pointer moves.
        assert!(cx.debug_bounds("stage-fullscreen-btn").is_none());

        cx.simulate_mouse_move(point(px(300.0), px(300.0)), None, Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("stage-fullscreen-btn").is_some());

        // Advance model clock past 4 s auto-hide deadline -> controls disappear.
        cx.update(|_window, cx| {
            view.update(cx, |h, cx| {
                let later = now + STAGE_CHROME_DURATION + Duration::from_millis(50);
                h.now.set(later);
                let _ = h.model.borrow_mut().tick(later, 1_700_000_005_000);
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("stage-fullscreen-btn").is_none());

        // Switch call phase to Reconnecting with safe-mode/stopped pictures -> Reconnecting plate appears.
        cx.update(|_window, cx| {
            view.update(cx, |h, cx| {
                let t = h.now.get();
                let _ = h.model.borrow_mut().event(
                    ClientEvent::Call(CallState {
                        phase: CallPhase::Reconnecting {
                            channel: ChannelId::from(100),
                        },
                        ..Default::default()
                    }),
                    t,
                );
                let _ = h
                    .model
                    .borrow_mut()
                    .host(HostChange::Video(VideoState::SafeMode), t);
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("stage-reconnecting-plate").is_some());
    }

    #[gpui::test]
    fn stage_uniform_grid_focus_unfocus_and_f11_fullscreen(cx: &mut gpui::TestAppContext) {
        let now = Instant::now();
        let mia_screen = TileKey {
            client: ClientId::from(2),
            source: VideoSource::Screen,
        };
        let ana_cam = TileKey {
            client: ClientId::from(3),
            source: VideoSource::Camera,
        };
        let mut model = seed_multi_tile_model(now);
        // Watch two tiles so the stage renders in uniform grid mode with ben in the strip.
        let _ = model.event(
            ClientEvent::Video(vec![
                RemoteVideo {
                    tile: mia_screen.clone(),
                    stream: Some(test_stream_key("stream-mia")),
                    paused: false,
                    watch: WatchState::Yes,
                    sink: Some(SinkId(1)),
                    codec: Some("H264".into()),
                },
                RemoteVideo {
                    tile: ana_cam.clone(),
                    stream: None,
                    paused: false,
                    watch: WatchState::Yes,
                    sink: Some(SinkId(2)),
                    codec: Some("H264".into()),
                },
                RemoteVideo {
                    tile: TileKey {
                        client: ClientId::from(4),
                        source: VideoSource::Screen,
                    },
                    stream: None,
                    paused: false,
                    watch: WatchState::No,
                    sink: None,
                    codec: None,
                },
            ]),
            now,
        );
        let _ = model.host(HostChange::PictureSize(ana_cam.clone(), (1280, 720)), now);

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1200.0), px(800.0)));
            StageHarness::new(model, now, cx)
        });
        cx.run_until_parked();

        // Both watched tiles sit in the uniform grid (no tile focused yet).
        assert_eq!(
            view.read_with(cx, |h, _| h.model.borrow().focus_resolution().focused),
            None
        );
        let mia_b = cx
            .debug_bounds("stage-tile-2-screen")
            .expect("mia grid tile");
        let ana_b = cx
            .debug_bounds("stage-tile-3-camera")
            .expect("ana grid tile");
        assert!(f32::from(mia_b.size.width) > 200.0);
        assert!((f32::from(mia_b.size.width) - f32::from(ana_b.size.width)).abs() < 2.0);

        // Clicking mia focuses mia; clicking mia again returns to grid.
        cx.simulate_click(mia_b.center(), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |h, _| h.model.borrow().focus_resolution().focused),
            Some(mia_screen.clone())
        );

        let focused_mia_b = cx
            .debug_bounds("stage-tile-2-screen")
            .expect("focused mia tile");
        cx.simulate_click(focused_mia_b.center(), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |h, _| h.model.borrow().focus_resolution().focused),
            None
        );

        // F11 toggles fullscreen on and off.
        cx.update(|window, cx| {
            let fh = view.read(cx).inner.stage_focus.clone();
            window.focus(&fh, cx);
        });
        cx.simulate_keystrokes("f11");
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| h.model.borrow().host.window.fullscreen));
        cx.simulate_keystrokes("f11");
        cx.run_until_parked();
        assert!(!view.read_with(cx, |h, _| h.model.borrow().host.window.fullscreen));
    }

    #[gpui::test]
    fn stage_renders_paused_loading_refused_failed_tiles_and_keeps_laid_out_under_menu(
        cx: &mut gpui::TestAppContext,
    ) {
        let now = Instant::now();
        let mia_screen = TileKey {
            client: ClientId::from(2),
            source: VideoSource::Screen,
        };
        let ana_cam = TileKey {
            client: ClientId::from(3),
            source: VideoSource::Camera,
        };
        let ben_screen = TileKey {
            client: ClientId::from(4),
            source: VideoSource::Screen,
        };

        let mut model = seed_multi_tile_model(now);
        let _ = model.event(
            ClientEvent::Video(vec![
                RemoteVideo {
                    tile: mia_screen.clone(),
                    stream: None,
                    paused: true,
                    watch: WatchState::Yes,
                    sink: Some(SinkId(1)),
                    codec: Some("H264".into()),
                },
                RemoteVideo {
                    tile: ana_cam.clone(),
                    stream: None,
                    paused: false,
                    watch: WatchState::Asked,
                    sink: None,
                    codec: None,
                },
                RemoteVideo {
                    tile: ben_screen.clone(),
                    stream: None,
                    paused: false,
                    watch: WatchState::Refused("Stream limit reached".into()),
                    sink: None,
                    codec: None,
                },
            ]),
            now,
        );
        // Advance past 500 ms so `Asked` shows "Loading…".
        let after_loading = now + Duration::from_millis(600);
        let _ = model.tick(after_loading, 1_700_000_000_600);

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1200.0), px(800.0)));
            StageHarness::new(model, after_loading, cx)
        });
        cx.run_until_parked();

        // All three tiles render cleanly.
        assert!(cx.debug_bounds("stage-tile-2-screen").is_some());
        assert!(cx.debug_bounds("stage-tile-3-camera").is_some());
        let ben_b = cx
            .debug_bounds("stage-tile-4-screen")
            .expect("refused tile bounds");

        // Clicking a refused tile retries watching it.
        cx.simulate_click(ben_b.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands.borrow().iter().any(
                |c| matches!(c, ClientCommand::Watch { tile, on: true } if *tile == ben_screen),
            )
        }));

        // Right-clicking mia opens the tile menu while keeping every laid-out tile intact.
        let laid_out_before = view.read_with(cx, |h, _| h.model.borrow().laid_out());
        let mia_b = cx
            .debug_bounds("stage-tile-2-screen")
            .expect("paused tile bounds");
        cx.simulate_mouse_down(mia_b.center(), MouseButton::Right, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |h, _| h.model.borrow().ui.open_menu.clone()),
            Some(OpenMenu::TileMenu(mia_screen))
        );
        assert_eq!(
            view.read_with(cx, |h, _| h.model.borrow().laid_out()),
            laid_out_before
        );
    }
}
