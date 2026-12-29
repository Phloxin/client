// Single video tile renderer shared by `StageView`.
//
// Draws either a transparent `StageHoles` video hole (square corners, `Contain` or `Cover`) or a
// placeholder surface for unwatched, loading, refused/failed, and video-off states, with name
// plates, focus-ring keyboard navigation, click/double-click, and right-click / Menu context menus.

use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, Element, ElementId, Entity, FocusHandle,
    FontWeight, GlobalElementId, InspectorElementId, IntoElement, KeyDownEvent, LayoutId,
    MouseButton, MouseDownEvent, Pixels, RenderImage, Rgba, SharedString, Window, canvas, div,
    fill, point, prelude::*, px, rgba, size,
};
use pylon_call_api::{TileKey, VideoSource};
use pylon_client_host::layer_glue::complement_rects;
use pylon_client_state::{
    Action, Changed, OpenMenu, StageTile, TileVisualState, debug::box_lines::Line,
};
use pylon_ui::{
    Avatar, AvatarSize, Icon, avatar_initial, code_font, emoji_text, icon,
    motion::{EASE, Glide, Moves, moves},
    theme,
    widgets::MenuAnchor,
};
use pylon_video_layer::{ScaleFit, TileId};

use crate::{
    stage_hole::{Pictures, StageHoles},
    views::{connection::ViewApp, tile_menu::set_tile_menu_anchor},
};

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

/// How long what lies over a picture takes to come and to go.
pub(super) const FADE: Duration = Duration::from_millis(150);

/// Aims `glide` at being there or not, and tells how opaque that is now and whether it changes.
pub(super) fn fade(glide: &mut Glide, there: bool, cx: &App) -> (f32, bool) {
    let now = cx.background_executor().now();
    let to = if there { 1.0 } else { 0.0 };
    if moves(Moves::Always, cx) {
        glide.aim(to, now, FADE, EASE);
    } else {
        *glide = Glide::resting(to);
    }
    glide.at(now, FADE, EASE)
}

/// Whether the pointer is over an element, for what fades in there.
#[derive(Clone)]
struct Pointed(Entity<(bool, Glide)>);

impl Pointed {
    fn at(id: String, window: &mut Window, cx: &mut App) -> Self {
        let id = SharedString::from(id);
        Self(window.use_keyed_state(id, cx, |_, _| (false, Glide::resting(0.0))))
    }

    fn set(&self, over: bool, cx: &mut App) {
        self.0.update(cx, |(pointed, _), cx| {
            *pointed = over;
            cx.notify();
        });
    }

    fn opacity(&self, window: &mut Window, cx: &mut App) -> f32 {
        let (opacity, moving) = self
            .0
            .update(cx, |(pointed, glide), cx| fade(glide, *pointed, cx));
        if moving {
            window.request_animation_frame();
        }
        opacity
    }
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
    /// How opaque the stage's controls are; none while they are not there.
    pub chrome: Option<f32>,
    pub focus_handle: FocusHandle,
    pub layer: Option<Rc<dyn Pictures>>,
    pub avatar: Option<Arc<RenderImage>>,
    pub holes: &'a StageHoles,
    pub on_action: ActionSink,
}

/// Renders one circular avatar on a placeholder tile: decoded image via `Avatar` when present, or
/// an uppercase initial disc on `theme::tile_avatar()` (`#483212`) otherwise.
fn render_placeholder_avatar(
    client: &pylon_call_api::ClientId,
    name: &str,
    avatar: Option<Arc<RenderImage>>,
    diameter: f32,
) -> impl IntoElement {
    if avatar.is_some() {
        return Avatar::new(name.to_string())
            .id(SharedString::from(format!(
                "tile-avatar-{}",
                client.as_str()
            )))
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

/// Four 1-pixel edge strips forming the outer border of `frame`.
fn border_edges(frame: Bounds<Pixels>) -> [Bounds<Pixels>; 4] {
    let one = px(1.0);
    let x = frame.origin.x;
    let y = frame.origin.y;
    let w = frame.size.width;
    let h = frame.size.height;
    let inner_h = (h - one * 2.0).max(px(0.0));
    [
        Bounds::new(point(x, y), size(w, one)),
        Bounds::new(point(x, y + h - one), size(w, one)),
        Bounds::new(point(x, y + one), size(one, inner_h)),
        Bounds::new(point(x + w - one, y + one), size(one, inner_h)),
    ]
}

/// Paints its child only when no higher-stacked video tile overlaps its bounds.
struct UncoveredPlate {
    child: AnyElement,
    tile_id: TileId,
    holes: StageHoles,
}

impl Element for UncoveredPlate {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let covered = self
            .holes
            .over_frames(self.tile_id)
            .iter()
            .any(|upper| upper.intersects(&bounds));
        if !covered {
            self.child.paint(window, cx);
        }
    }
}

/// Renders a single stage tile (focused main tile, uniform grid tile, or strip thumbnail).
pub fn render_tile(
    spec: TileRenderSpec<'_>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let TileRenderSpec {
        tile,
        tile_id,
        z_order,
        fit,
        is_strip,
        is_focused,
        is_fullscreen,
        chrome,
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

    let clip_border = show_hole && tile_id.is_some();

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
        .border_color(if clip_border {
            rgba(0x00000000)
        } else {
            theme::border()
        })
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
                let play_id = format!("{}-play", tile_element_id(&key));
                let pointed = Pointed::at(format!("{play_id}-pointed"), window, cx);
                let shown = pointed.opacity(window, cx);
                let play_btn = div()
                    .debug_selector({
                        let play_id = play_id.clone();
                        move || play_id.clone()
                    })
                    .absolute()
                    .size(px(play_size))
                    .rounded_full()
                    .flex_none()
                    .bg(gpui::rgba(0x0000009e))
                    .opacity(shown)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(
                        Icon::PlayerPlayFilled,
                        px((play_size * 0.42).round()),
                        gpui::rgb(0xffffff),
                    ));
                div()
                    .id(ElementId::Name(SharedString::from(play_id)))
                    .on_hover(move |over, _, cx| pointed.set(*over, cx))
                    .size_full()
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
                                &tile.key.client,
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
                    &tile.key.client,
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
                        el.child(render_placeholder_avatar(
                            &tile.key.client,
                            &tile.name,
                            avatar.clone(),
                            44.0,
                        ))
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
                    &tile.key.client,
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
    let plate_opacity = if is_fullscreen {
        chrome.filter(|_| is_focused && !is_strip)
    } else {
        Some(1.0)
    };

    if let Some(opacity) = plate_opacity {
        let plate_id = format!("{}-plate", tile_element_id(&key));
        let plate_debug = plate_id.clone();
        let is_top_plate = is_focused && !is_strip;
        let plate = div()
            .id(ElementId::Name(SharedString::from(plate_id)))
            .debug_selector(move || plate_debug.clone())
            .absolute()
            .opacity(opacity)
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
                &tile.key.client,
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
                    .child(emoji_text(tile.name.clone())),
            )
            .when(tile.audio_muted, |el| {
                el.child(icon(Icon::VolumeOff, px(12.0), theme::danger()))
            });
        if let Some(tid) = tile_id.filter(|_| show_hole) {
            container = container.child(UncoveredPlate {
                child: plate.into_any_element(),
                tile_id: tid,
                holes: holes.clone(),
            });
        } else {
            container = container.child(plate);
        }
    }

    if !is_strip && tile.watched {
        container = container.child(DebugBox {
            key,
            under_plate: is_focused,
        });
    }

    if let Some(tid) = tile_id.filter(|_| show_hole) {
        let holes = holes.clone();
        div()
            .relative()
            .size_full()
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        let over = holes.over_frames(tid);
                        let color = theme::border();
                        for edge in border_edges(bounds) {
                            for rect in complement_rects(edge, &over) {
                                window.paint_quad(fill(rect, color));
                            }
                        }
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .child(container)
            .into_any_element()
    } else {
        container.into_any_element()
    }
}

/// Whose figures the boxes on the tiles show. Without it no tile has one.
#[derive(Clone)]
pub(crate) struct DebugBoxes(pub(crate) ViewApp);

impl gpui::Global for DebugBoxes {}

/// The box with a stream's figures in the corner of its tile, while the setting has it. It is a view
/// of its own, so that the figures of every second draw it anew by themselves.
#[derive(IntoElement)]
struct DebugBox {
    key: TileKey,
    /// The focused tile's name has the corner: the box goes under it.
    under_plate: bool,
}

impl RenderOnce for DebugBox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(DebugBoxes(app)) = cx.try_global::<DebugBoxes>().cloned() else {
            return div().into_any_element();
        };
        let key = self.key;
        let id = format!("{}-debug", tile_element_id(&key));
        let view = window.use_keyed_state(SharedString::from(id), cx, |_, cx| {
            DebugBoxView::new(app, key, cx)
        });
        div()
            .absolute()
            .left(px(theme::SPACE_3))
            .top(px(if self.under_plate {
                54.0
            } else {
                theme::SPACE_3
            }))
            .right(px(theme::SPACE_3))
            .flex()
            .child(view)
            .into_any_element()
    }
}

const DEBUG_LABEL: u32 = 0xffffff9e;

/// Darker than the plate of a name: its words are small, half of them grey, and a white picture
/// under the box must not take them away.
fn debug_ground() -> Rgba {
    Rgba {
        a: 0.9,
        ..theme::plate()
    }
}

struct DebugBoxView {
    app: ViewApp,
    key: TileKey,
}

impl DebugBoxView {
    fn new(app: ViewApp, key: TileKey, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::DEBUG | Changed::SETTINGS) {
                cx.notify();
            }
        })
        .detach();
        Self { app, key }
    }
}

impl Render for DebugBoxView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lines = self.app.read_model(cx, |m| {
            let tiles = m.stage_tiles(Instant::now());
            let tile = tiles.iter().find(|tile| tile.key == self.key)?;
            m.debug_box(tile)
        });
        let Some(lines) = lines else {
            return div().into_any_element();
        };
        let name = format!("{}-debug", tile_element_id(&self.key));
        // White on a dark ground in every theme: it lies over a picture.
        let label = |line: &Line| div().text_color(rgba(DEBUG_LABEL)).child(line.label);
        let labels = lines.iter().map(label);
        div()
            .debug_selector(move || name.clone())
            .min_w_0()
            .px(px(9.0))
            .py(px(6.0))
            .rounded(px(theme::RADIUS_SM))
            .bg(debug_ground())
            .flex()
            .gap(px(10.0))
            .font(code_font(cx))
            .text_size(px(theme::TEXT_XS))
            .line_height(px(theme::TEXT_XS * 1.35))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .children(labels),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .children(lines.iter().map(render_debug_value)),
            )
            .into_any_element()
    }
}

/// A line's value, amber when it is worth a look, with whether the graphics card codes the stream.
fn render_debug_value(line: &Line) -> impl IntoElement + use<> {
    const AMBER: u32 = 0xfbbf24;
    const GREEN: u32 = 0x4ade80;
    let chip = line.hardware.map(|hardware| {
        let (text, color) = if hardware {
            ("HW", GREEN)
        } else {
            ("SW", AMBER)
        };
        div()
            .flex_none()
            .px(px(4.0))
            .rounded(px(3.0))
            .bg(rgba(0xffffff1f))
            .text_size(px(10.0))
            .font_weight(FontWeight::BOLD)
            .text_color(gpui::rgb(color))
            .child(text)
    });
    div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_color(gpui::rgb(if line.warns { AMBER } else { 0xffffff }))
        .child(div().min_w_0().truncate().child(line.value.clone()))
        .children(chip)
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
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                    chrome: self.chrome_visible.then_some(1.0),
                    focus_handle: self.focus_handle.clone(),
                    layer: None,
                    avatar: None,
                    holes: &self.holes,
                    on_action,
                },
                window,
                cx,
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

    /// The box of a tile that is watched and in the main area, over a preset that has figures.
    #[gpui::test]
    fn a_tile_has_the_box_while_the_setting_is_on_and_never_in_the_strip(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{fixture::apply_fixture, views::connection::test_store::TestAppStore};
        use pylon_call_api::ClientEvent;

        let now = Instant::now();
        let mut store = TestAppStore::new();
        apply_fixture(&mut store.model, "connection-info", now, 1_700_000_000_000).unwrap();
        let mut settings = (*store.model.core.settings).clone();
        settings.video.debug_info = true;
        let _ = store
            .model
            .event(ClientEvent::Settings(Arc::new(settings)), now);
        let tile = store.model.stage_tiles(now);
        let tile = tile.into_iter().find(|tile| tile.name == "mia").unwrap();
        let name = format!("{}-debug", tile_element_id(&tile.key)).leak();
        let store = cx.new(|_| store);
        cx.set_global(DebugBoxes(ViewApp::Test(store.clone())));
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
                actions: Rc::default(),
            }
        });
        cx.run_until_parked();
        let place = cx.debug_bounds("stage-tile-2-screen").unwrap();
        let free = cx.debug_bounds(name).unwrap();
        assert_eq!(free.top() - place.top(), px(theme::SPACE_3 + 1.0));

        // Under the name of the focused tile.
        let change = |change: fn(&mut TileHarness), cx: &mut gpui::VisualTestContext| {
            view.update(cx, |harness, cx| {
                change(harness);
                cx.notify();
            });
            cx.run_until_parked();
        };
        change(|harness| harness.is_focused = true, cx);
        let under = cx.debug_bounds(name).unwrap();
        let plate = cx.debug_bounds("stage-tile-2-screen-plate").unwrap();
        assert!(under.top() > plate.bottom());

        // Off, and on again, without the tile being drawn anew by its own view.
        for on in [false, true] {
            store.update(cx, |store, cx| {
                let mut settings = (*store.model.core.settings).clone();
                settings.video.debug_info = on;
                store.event(ClientEvent::Settings(Arc::new(settings)), cx);
            });
            cx.run_until_parked();
            assert_eq!(cx.debug_bounds(name).is_some(), on);
        }
        change(|harness| harness.is_strip = true, cx);
        assert!(cx.debug_bounds(name).is_none());
    }

    /// `over` laid over `under`, which nothing shines through.
    fn blend(over: Rgba, under: Rgba) -> Rgba {
        let mix = |over_: f32, under: f32| over_ * over.a + under * (1.0 - over.a);
        Rgba {
            r: mix(over.r, under.r),
            g: mix(over.g, under.g),
            b: mix(over.b, under.b),
            a: 1.0,
        }
    }

    /// How well two colours are told apart, as the web's rules for readable text count it: 1 to 21.
    fn contrast(a: Rgba, b: Rgba) -> f32 {
        let light = |color: Rgba| {
            let [r, g, b] = [color.r, color.g, color.b].map(|part| {
                if part <= 0.04045 {
                    part / 12.92
                } else {
                    ((part + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    #[test]
    fn the_words_of_the_figures_can_be_read_over_a_white_and_a_black_picture() {
        for picture in [0xffffff, 0x808080, 0x000000].map(gpui::rgb) {
            let ground = blend(debug_ground(), picture);
            for word in [DEBUG_LABEL, 0xffffffff, 0xfbbf24ff, 0x4ade80ff] {
                let word = blend(rgba(word), ground);
                let told = contrast(word, ground);
                assert!(told >= 7.0, "{word:?} on {ground:?}: {told}");
            }
        }
    }

    #[gpui::test]
    fn the_box_of_figures_has_its_dark_ground_under_all_of_it(cx: &mut gpui::TestAppContext) {
        use crate::{fixture::apply_fixture, views::connection::test_store::TestAppStore};

        let now = Instant::now();
        let mut store = TestAppStore::new();
        apply_fixture(&mut store.model, "debug-box", now, 1_700_000_000_000).unwrap();
        let tiles = store.model.stage_tiles(now);
        let tile = tiles.into_iter().find(|tile| tile.name == "mia").unwrap();
        let name = format!("{}-debug", tile_element_id(&tile.key)).leak();
        let store = cx.new(|_| store);
        cx.set_global(DebugBoxes(ViewApp::Test(store)));
        let (_, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(600.0), px(400.0)));
            TileHarness {
                tile,
                is_strip: false,
                is_focused: true,
                is_fullscreen: false,
                chrome_visible: true,
                focus_handle: cx.focus_handle(),
                holes: StageHoles::new(),
                actions: Rc::default(),
            }
        });
        cx.run_until_parked();
        let shown = cx.debug_bounds(name).expect("the box");
        let grounds = cx.update(|window, _| {
            let scale = window.scale_factor();
            let ground = gpui::Background::from(debug_ground());
            let quads = window.painted_quads().into_iter();
            quads
                .filter(|quad| quad.background == ground)
                .map(|quad| quad.bounds.map(|at| at.0 / scale))
                .collect::<Vec<_>>()
        });
        let covers = |ground: &Bounds<f32>| {
            let off = |a: Pixels, b: f32| (f32::from(a) - b).abs();
            off(shown.left(), ground.origin.x) < 1.0
                && off(shown.top(), ground.origin.y) < 1.0
                && off(shown.size.width, ground.size.width) < 1.0
                && off(shown.size.height, ground.size.height) < 1.0
        };
        assert!(grounds.iter().any(covers), "{shown:?} {grounds:?}");
    }
}
