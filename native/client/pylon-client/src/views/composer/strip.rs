// The files waiting in a chat's composer: a row of square tiles inside the message box, above the
// text, in the order they will be sent. It scrolls sideways; a tile is moved by dragging it or with
// Alt and an arrow, and opens its file's dialog.
//
// Reads `m.chat.pending_files(channel)`, `m.chat.limits`, and `app.waiting_picture(..)`.
//
// Sends `ChatAction::{EditFile, MoveFile, RemoveFile}`.

use std::collections::HashMap;

use gpui::{
    AnyElement, Bounds, Context, CursorStyle, DevicePixels, DispatchPhase, Entity, FocusHandle,
    Hsla, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit,
    Pixels, Point, ScrollEvent, SharedString, Size, Subscription, TextRun, Window, canvas, div,
    img, linear_color_stop, linear_gradient, point, prelude::*, px, size,
};
use pylon_call_api::ChannelId;
use pylon_chat_api::AttachmentKind;
use pylon_client_state::{
    Action, Changed, ChatAction,
    chat::desk::{
        PendingFile, Usage, attachment_usage, composer_kind, extension_label, fit_name,
        format_bytes,
    },
};
use pylon_ui::emoji_text::with_emoji_runs;
use pylon_ui::{
    Icon, emoji_text, theme,
    widgets::{PylonTooltipExt, multi_line_input::MultiLineInput},
};

use super::{box_ground, waiting_picture};
use crate::{app::PictureState, views::connection::ViewApp};

/// A tile's square, and the room between two.
const TILE: f32 = 129.0;
const GAP: f32 = 8.0;
const STEP: f32 = TILE + GAP;
/// Room around the tiles for their focus rings.
const PAD: f32 = 4.0;
const NAME_TOP: f32 = 4.0;
const NAME_HEIGHT: f32 = 19.0;
const NAME_SIZE: f32 = theme::TEXT_XS + 2.0;
/// Room kept beside a tile that is scrolled into view, clear of the arrow and the fade.
const EDGE_ROOM: f32 = 32.0;
const FADE: f32 = 44.0;
const ARROW: f32 = 26.0;
/// How far the pointer moves before a press becomes a drag.
const DRAG_THRESHOLD: f64 = 3.0;
/// How far a tile held at the edge scrolls the row in a frame.
const DRAG_SCROLL: f32 = 8.0;

const PRIVATE: &str = "Private: only people in this channel";
const PUBLIC: &str = "Public: anyone with the link";

/// A tile held down, which becomes a drag once the pointer has moved far enough.
struct Press {
    file: u64,
    from: Point<Pixels>,
    /// How far into the tile it was taken.
    grab: f32,
    drag: Option<Drag>,
}

struct Drag {
    /// The pointer's place in the window.
    x: f32,
    _subscriptions: [Subscription; 2],
}

pub(super) struct WaitingStrip {
    app: ViewApp,
    channel: ChannelId,
    /// Takes the keyboard when the last tile goes.
    editor: Entity<MultiLineInput>,
    /// How far the row is scrolled, and where it was laid out.
    scroll: f32,
    row: Bounds<Pixels>,
    press: Option<Press>,
    focus: HashMap<u64, FocusHandle>,
    /// The tile that had the keyboard in the last frame.
    focused: Option<u64>,
    /// The files of the last frame, in their order.
    known: Vec<u64>,
    /// Names cut to fit under a tile, beside what they were cut from.
    fitted: HashMap<u64, (String, SharedString)>,
    /// A tile to scroll to once the row's width is known.
    reveal: Option<u64>,
}

/// Where the tile at `index` begins in the row.
fn tile_left(index: usize) -> f32 {
    PAD + index as f32 * STEP
}

fn row_width(count: usize) -> f32 {
    2.0 * PAD + count as f32 * STEP - GAP
}

impl WaitingStrip {
    pub(super) fn new(
        app: ViewApp,
        channel: ChannelId,
        editor: Entity<MultiLineInput>,
        cx: &mut Context<Self>,
    ) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::COMPOSER) {
                cx.notify();
            }
        })
        .detach();
        let known = app.read_model(cx, |m| ids(m.chat.pending_files(&channel)));
        Self {
            app,
            channel,
            editor,
            scroll: 0.0,
            row: Bounds::default(),
            press: None,
            focus: HashMap::new(),
            focused: None,
            known,
            fitted: HashMap::new(),
            reveal: None,
        }
    }

    fn act(&self, action: ChatAction, cx: &mut Context<Self>) {
        self.app.act(Action::Chat(action), cx);
    }

    /// What has the keyboard while this file's tile is pressed or tabbed to.
    pub(super) fn focus_of(&mut self, file: u64, cx: &mut Context<Self>) -> FocusHandle {
        self.focus
            .entry(file)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    pub(super) fn has_keyboard(&self, window: &Window) -> bool {
        self.focus.values().any(|focus| focus.is_focused(window))
    }

    // ── Scrolling ──────────────────────────────────────────────────────────

    fn view_width(&self) -> f32 {
        f32::from(self.row.size.width)
    }

    fn scroll_to(&mut self, scroll: f32, cx: &mut Context<Self>) {
        let most = (row_width(self.known.len()) - self.view_width()).max(0.0);
        let scroll = scroll.clamp(0.0, most);
        if scroll != self.scroll {
            self.scroll = scroll;
            cx.notify();
        }
    }

    /// Scrolls just far enough to show the whole tile clear of the fades.
    fn reveal(&mut self, file: u64, cx: &mut Context<Self>) {
        let Some(at) = self.known.iter().position(|&known| known == file) else {
            return;
        };
        let (left, right) = (tile_left(at), tile_left(at) + TILE);
        if left - EDGE_ROOM < self.scroll {
            self.scroll_to(left - EDGE_ROOM, cx);
        } else if right + EDGE_ROOM > self.scroll + self.view_width() {
            self.scroll_to(right + EDGE_ROOM - self.view_width(), cx);
        }
    }

    /// One arrow: by the visible width less a tile, so that the tile at the far edge stays on
    /// screen as the first one.
    fn page(&mut self, forward: bool, cx: &mut Context<Self>) {
        let by = (self.view_width() - STEP).max(STEP);
        let by = if forward { by } else { -by };
        self.scroll_to(self.scroll + by, cx);
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.modifiers.control || row_width(self.known.len()) <= self.view_width() {
            return;
        }
        let delta = event.delta.pixel_delta(window.line_height());
        let by = if delta.x.abs() > delta.y.abs() {
            delta.x
        } else {
            delta.y
        };
        self.scroll_to(self.scroll - f32::from(by), cx);
        // The row takes the wheel at its ends too: the chat under it does not start to move.
        cx.stop_propagation();
    }

    // ── Dragging ───────────────────────────────────────────────────────────

    fn index_of(&self, file: u64) -> Option<usize> {
        self.known.iter().position(|&known| known == file)
    }

    /// Where the dragged tile begins in the row: under the pointer, held inside the row.
    fn dragged_left(&self, press: &Press, drag: &Drag) -> f32 {
        let left = drag.x - f32::from(self.row.left()) + self.scroll - press.grab;
        left.clamp(PAD, tile_left(self.known.len().saturating_sub(1)))
    }

    /// The dragged file and the place it would take.
    fn landing(&self) -> Option<(u64, usize)> {
        let press = self.press.as_ref()?;
        let left = self.dragged_left(press, press.drag.as_ref()?);
        let index = ((left - PAD + STEP / 2.0) / STEP).floor() as usize;
        Some((press.file, index.min(self.known.len().saturating_sub(1))))
    }

    fn pointer_moved(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(press) = &mut self.press else {
            return;
        };
        // Without the button held, the release went somewhere this window was not told of.
        if !event.dragging() {
            self.cancel_press(cx);
            return;
        }
        let x = f32::from(event.position.x);
        if let Some(drag) = &mut press.drag {
            drag.x = x;
        } else if (event.position - press.from).magnitude() >= DRAG_THRESHOLD {
            let strip = cx.weak_entity();
            // Ahead of every other handler, so that nothing else acts on this Escape.
            let escape = cx.intercept_keystrokes(move |event, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    let _ = strip.update(cx, |strip, cx| strip.cancel_press(cx));
                }
            });
            let deactivated = cx.observe_window_activation(window, |strip, window, cx| {
                if !window.is_window_active() {
                    strip.cancel_press(cx);
                }
            });
            press.drag = Some(Drag {
                x,
                _subscriptions: [escape, deactivated],
            });
        }
        cx.notify();
    }

    fn pointer_released(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        let landing = self.landing();
        let Some(press) = self.press.take() else {
            return;
        };
        cx.notify();
        let (channel, file) = (self.channel.clone(), press.file);
        if let Some((_, index)) = landing {
            let to = index as isize;
            self.act(ChatAction::MoveFile { channel, file, to }, cx);
        } else if let Some(at) = self.index_of(file) {
            let left = f32::from(self.row.left()) + tile_left(at) - self.scroll;
            let tile = Bounds::new(
                point(px(left), self.row.top()),
                size(px(TILE), self.row.size.height),
            );
            if tile.contains(&event.position) {
                self.act(ChatAction::EditFile { channel, file }, cx);
            }
        }
    }

    fn cancel_press(&mut self, cx: &mut Context<Self>) {
        if self.press.take().is_some() {
            cx.notify();
        }
    }

    // ── Keys ───────────────────────────────────────────────────────────────

    fn on_key(
        &mut self,
        file: u64,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (key, mods) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        let channel = self.channel.clone();
        match key {
            "enter" | "space" if !mods.modified() => {
                self.act(ChatAction::EditFile { channel, file }, cx);
            }
            "delete" | "backspace" if !mods.modified() => self.remove(file, window, cx),
            "left" | "right" if mods.alt => {
                let Some(at) = self.index_of(file) else {
                    return;
                };
                let to = at as isize + if key == "left" { -1 } else { 1 };
                self.act(ChatAction::MoveFile { channel, file, to }, cx);
                self.reveal = Some(file);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Takes a file away. The keyboard goes to the tile that takes its place, else to the one
    /// before it, else to the text, so that it is never left on nothing.
    fn remove(&mut self, file: u64, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.index_of(file);
        let next = at.and_then(|at| {
            let before = at.checked_sub(1).and_then(|at| self.known.get(at));
            self.known.get(at + 1).or(before).copied()
        });
        match next {
            Some(next) => {
                let focus = self.focus_of(next, cx);
                window.focus(&focus, cx);
                self.reveal = Some(next);
            }
            None => self
                .editor
                .update(cx, |editor, cx| editor.focus(window, cx)),
        }
        let channel = self.channel.clone();
        self.act(ChatAction::RemoveFile { channel, file }, cx);
    }

    // ── Drawing ────────────────────────────────────────────────────────────

    /// Brings what is kept for each tile up to the files there are.
    fn follow(&mut self, files: &[PendingFile], window: &mut Window, cx: &mut Context<Self>) {
        let now = ids(files);
        if now != self.known {
            let added = now.iter().rev().find(|file| !self.known.contains(file));
            self.reveal = added.copied().or(self.reveal);
            self.known = now;
            let known = &self.known;
            self.focus.retain(|file, _| known.contains(file));
            self.fitted.retain(|file, _| known.contains(file));
            if let Some(press) = &self.press
                && !known.contains(&press.file)
            {
                self.press = None;
            }
        }
        let focused = self
            .focus
            .iter()
            .find(|(_, focus)| focus.is_focused(window))
            .map(|(file, _)| *file);
        // A press of the mouse is left alone, so that no drag starts on a moving row.
        if focused != self.focused && window.last_input_was_keyboard() {
            self.reveal = focused.or(self.reveal);
        }
        self.focused = focused;
        if self.view_width() > 0.0 {
            // Its bounds may be another width now.
            self.scroll_to(self.scroll, cx);
            if let Some(file) = self.reveal.take() {
                self.reveal(file, cx);
            }
        }
    }

    fn fitted_name(&mut self, file: &PendingFile, window: &Window) -> SharedString {
        if let Some((name, fitted)) = self.fitted.get(&file.id)
            && name == &file.name
        {
            return fitted.clone();
        }
        let font = window.text_style().font();
        let fits = |text: &str| {
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                ..TextRun::default()
            };
            let line = window.text_system().layout_line(
                text,
                px(NAME_SIZE),
                &with_emoji_runs(text, vec![run]),
                None,
            );
            line.width <= px(TILE - 1.0)
        };
        // A name may hold a line break, which a line of text cannot.
        let name = file.name.replace(['\n', '\r'], " ");
        let fitted: SharedString = fit_name(&name, fits).into();
        self.fitted
            .insert(file.id, (file.name.clone(), fitted.clone()));
        fitted
    }

    fn render_media(
        &self,
        file: &PendingFile,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if composer_kind(&file.content_type) == AttachmentKind::Image {
            let side = DevicePixels((TILE * window.scale_factor()).ceil() as i32);
            let shown_in = Size::new(side, side);
            let view = cx.entity_id();
            match waiting_picture(&self.app, view, &self.channel, file.id, shown_in, cx) {
                PictureState::Ready(picture) => {
                    return img(picture.image)
                        .id(("waiting-picture", file.id))
                        .size(px(TILE))
                        // Else the box takes the picture's own, and a tall one reaches under the tile.
                        .aspect_ratio(1.0)
                        .rounded(px(theme::RADIUS_LG))
                        .object_fit(ObjectFit::Cover)
                        .into_any_element();
                }
                PictureState::Loading => return div().size_full().into_any_element(),
                PictureState::TooLarge | PictureState::Failed(_) => {}
            }
        }
        let glyph = match composer_kind(&file.content_type) {
            AttachmentKind::Video => Icon::Movie,
            AttachmentKind::Image => Icon::PhotoOff,
            _ => Icon::FileText,
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(4.0))
            .child(glyph.render(px(46.0), theme::text_3()))
            .children(extension_label(&file.name).map(|label| {
                div()
                    .text_size(px(16.0))
                    .line_height(px(16.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme::text_3())
                    .child(label)
            }))
            .into_any_element()
    }

    fn render_button(
        &self,
        file: u64,
        what: &'static str,
        icon: Icon,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let removes = what == "Remove";
        let id = SharedString::from(format!("waiting-{}-{file}", what.to_lowercase()));
        let (ground, color): (Hsla, Hsla) = if removes {
            (
                Hsla::from(theme::danger()).opacity(0.18),
                theme::danger().into(),
            )
        } else {
            (theme::surface().into(), theme::text().into())
        };
        div()
            .id(id.clone())
            .debug_selector({
                let id = id.clone();
                move || id.to_string()
            })
            .group(id.clone())
            .size(px(32.0))
            .rounded(px(theme::RADIUS_SM))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(ground))
            .pylon_tooltip(what)
            // A press on a button is neither a press on the tile nor the start of a drag.
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                if removes {
                    this.remove(file, window, cx);
                } else {
                    let channel = this.channel.clone();
                    this.act(ChatAction::EditFile { channel, file }, cx);
                }
            }))
            .child(
                icon.render(px(20.0), theme::text_2())
                    .group_hover(id, move |style| style.text_color(color)),
            )
    }

    fn render_tile(
        &mut self,
        file: &PendingFile,
        left: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = file.id;
        let focus = self.focus_of(id, cx);
        let dragged = self
            .press
            .as_ref()
            .is_some_and(|press| press.file == id && press.drag.is_some());
        let dragging = self
            .press
            .as_ref()
            .is_some_and(|press| press.drag.is_some());
        // The dialog covers the tile it was opened from, whose tooltips would come up over it.
        let covered = self.app.read_model(cx, |m| m.chat.file_edit.is_some());
        let ringed = focus.is_focused(window) && window.last_input_was_keyboard();
        let name = self.fitted_name(file, window);
        let media = self.render_media(file, window, cx);
        let group = SharedString::from(format!("waiting-{id}"));
        let tooltip = [
            file.name.as_str(),
            &format_bytes(file.size),
            file.description.trim(),
        ]
        .into_iter()
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");

        let badge = div()
            .id(("waiting-badge", id))
            .debug_selector({
                let kind = if file.public { "public" } else { "private" };
                move || format!("waiting-{kind}-{id}")
            })
            .absolute()
            .left(px(6.0))
            .bottom(px(6.0))
            .size(px(32.0))
            .rounded_full()
            .shadow(theme::shadow_1())
            .flex()
            .items_center()
            .justify_center()
            .pylon_tooltip(if file.public { PUBLIC } else { PRIVATE })
            .map(|el| {
                if file.public {
                    el.bg(theme::primary())
                        .child(Icon::World.render(px(19.0), theme::on_primary()))
                } else {
                    el.bg(scrim())
                        .child(Icon::Lock.render(px(19.0), theme::text_2()))
                }
            });
        let buttons = div()
            .absolute()
            .top(px(6.0))
            .right(px(6.0))
            .flex()
            .gap(px(3.0))
            .p(px(1.0))
            .rounded(px(theme::RADIUS_MD))
            .bg(scrim())
            .shadow(theme::shadow_1())
            .when(!ringed, |el| {
                el.opacity(0.0)
                    .group_hover(group.clone(), |style| style.opacity(1.0))
            })
            .child(self.render_button(id, "Modify", Icon::Pencil, cx))
            .child(self.render_button(id, "Remove", Icon::X, cx));
        let square = div()
            .relative()
            .size(px(TILE))
            .rounded(px(theme::RADIUS_LG))
            .bg(theme::well())
            .when(dragged, |el| el.shadow(theme::shadow_2()))
            .child(media)
            // Over the picture, so that its edge reads on any.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(theme::RADIUS_LG))
                    .border_1()
                    .border_color(theme::hairline()),
            )
            .when(ringed, |el| {
                el.child(
                    div()
                        .absolute()
                        .inset(px(-3.0))
                        .rounded(px(theme::RADIUS_LG + 3.0))
                        .border_2()
                        .border_color(theme::focus_ring()),
                )
            })
            .child(badge)
            .when(!dragging && !covered, |el| el.child(buttons));

        div()
            .id(("waiting-file", id))
            .debug_selector(move || format!("waiting-file-{id}"))
            .group(group)
            .absolute()
            .top(px(PAD))
            .left(px(left))
            .w(px(TILE))
            .track_focus(&focus)
            .cursor(if dragged {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::PointingHand
            })
            .when(!dragging && !covered, |el| el.pylon_tooltip(tooltip))
            .on_key_down(cx.listener(move |this, event, window, cx| {
                this.on_key(id, event, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let Some(at) = this.index_of(id) else {
                        return;
                    };
                    let left = f32::from(this.row.left()) + tile_left(at) - this.scroll;
                    this.press = Some(Press {
                        file: id,
                        from: event.position,
                        grab: f32::from(event.position.x) - left,
                        drag: None,
                    });
                    cx.notify();
                }),
            )
            .child(square)
            .child(
                div()
                    .mt(px(NAME_TOP))
                    .h(px(NAME_HEIGHT))
                    .text_size(px(NAME_SIZE))
                    .line_height(px(NAME_HEIGHT))
                    .text_color(theme::text_2())
                    .text_center()
                    .truncate()
                    .child(emoji_text(name)),
            )
            .into_any_element()
    }

    /// The fade at one end and the arrow over it, where more tiles are.
    fn render_edge(&self, at_end: bool, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let (id, icon, label) = if at_end {
            (
                "waiting-scroll-right",
                Icon::ChevronRight,
                "Scroll attachments right",
            )
        } else {
            (
                "waiting-scroll-left",
                Icon::ChevronLeft,
                "Scroll attachments left",
            )
        };
        let ground = Hsla::from(box_ground());
        let fade = div()
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(FADE))
            .map(|el| if at_end { el.right_0() } else { el.left_0() })
            .bg(linear_gradient(
                if at_end { 90.0 } else { 270.0 },
                linear_color_stop(ground.opacity(0.0), 0.0),
                linear_color_stop(ground, 1.0),
            ));
        let arrow = div()
            .id(id)
            .debug_selector(move || id.to_string())
            .absolute()
            // Level with the middle of the squares, not of the names under them.
            .top(px(PAD + (TILE - ARROW) / 2.0))
            .map(|el| {
                if at_end {
                    el.right(px(2.0))
                } else {
                    el.left(px(2.0))
                }
            })
            .size(px(ARROW))
            .rounded_full()
            .border_1()
            .border_color(theme::border_light())
            .bg(theme::surface())
            .shadow(theme::shadow_2())
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .occlude()
            .hover(|style| style.bg(theme::border_light()))
            .pylon_tooltip(label)
            // The keyboard stays where it was, in the text usually.
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(cx.listener(move |this, _, _, cx| this.page(at_end, cx)))
            .child(icon.render(px(16.0), theme::text_2()));
        [fade.into_any_element(), arrow.into_any_element()]
    }

    /// Notes where the row is, and follows the pointer while a tile is held.
    fn follow_pointer(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let strip = cx.entity();
        let noted = strip.clone();
        let held = self.press.is_some();
        canvas(
            move |bounds, _, cx| {
                let resized = noted.update(cx, |strip, _| {
                    let resized = strip.row.size.width != bounds.size.width;
                    strip.row = bounds;
                    resized
                });
                if resized {
                    // How far it scrolls and what is cut off hang on the width.
                    cx.defer(move |cx| noted.update(cx, |_, cx| cx.notify()));
                }
            },
            move |_, _, window, _| {
                if !held {
                    return;
                }
                let moved = strip.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        moved.update(cx, |strip, cx| strip.pointer_moved(event, window, cx));
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        strip.update(cx, |strip, cx| strip.pointer_released(event, cx));
                    }
                });
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    /// Scrolls on while a dragged tile is held at an end of the row.
    fn scroll_with_drag(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(drag) = self.press.as_ref().and_then(|press| press.drag.as_ref()) else {
            return;
        };
        let x = drag.x - f32::from(self.row.left());
        let by = if x < EDGE_ROOM {
            -DRAG_SCROLL
        } else if x > self.view_width() - EDGE_ROOM {
            DRAG_SCROLL
        } else {
            return;
        };
        let before = self.scroll;
        self.scroll_to(self.scroll + by, cx);
        if self.scroll != before {
            let strip = cx.weak_entity();
            window.on_next_frame(move |_, cx| {
                let _ = strip.update(cx, |_, cx| cx.notify());
            });
        }
    }
}

fn ids(files: &[PendingFile]) -> Vec<u64> {
    files.iter().map(|file| file.id).collect()
}

/// Under what is drawn over a picture, so that it reads on a light and on a dark one.
fn scrim() -> Hsla {
    Hsla::from(theme::canvas()).opacity(0.82)
}

/// "2/10 files · 1.2 MB of 500 MB", and whether nothing more fits.
fn usage_line(usage: &Usage) -> (String, bool) {
    let bytes = format_bytes(usage.bytes);
    let count = match usage.max_count {
        Some(max) => format!("{}/{max} files", usage.count),
        None => crate::views::parts::count_of(usage.count, "file", "files"),
    };
    let line = match usage.max_bytes {
        Some(max) => format!("{count} · {bytes} of {}", format_bytes(max)),
        None => format!("{count} · {bytes}"),
    };
    let full = usage.max_count.is_some_and(|max| usage.count >= max)
        || usage.max_bytes.is_some_and(|max| usage.bytes >= max);
    (line, full)
}

impl Render for WaitingStrip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (mut files, usage) = self.app.read_model(cx, |m| {
            let files = m.chat.pending_files(&self.channel);
            (
                files.to_vec(),
                attachment_usage(m.chat.limits.as_ref(), files).ok(),
            )
        });
        self.follow(&files, window, cx);
        if files.is_empty() {
            return div().into_any_element();
        }
        self.scroll_with_drag(window, cx);

        // The others make room for the dragged tile where it would land; it is drawn over them.
        let landing = self.landing();
        if let Some((file, index)) = landing
            && let Some(from) = files.iter().position(|held| held.id == file)
        {
            let held = files.remove(from);
            files.insert(index, held);
        }
        let held_left = self
            .press
            .as_ref()
            .and_then(|press| Some(self.dragged_left(press, press.drag.as_ref()?)));
        let mut tiles = Vec::with_capacity(files.len());
        let mut on_top = None;
        for (at, file) in files.iter().enumerate() {
            let dragged = landing.is_some_and(|(held, _)| held == file.id);
            let left = held_left
                .filter(|_| dragged)
                .unwrap_or_else(|| tile_left(at));
            let tile = self.render_tile(file, left - self.scroll, window, cx);
            if dragged {
                on_top = Some(tile);
            } else {
                tiles.push(tile);
            }
        }

        let more_before = self.scroll > 1.0;
        let more_after = self.view_width() > 0.0
            && self.scroll + self.view_width() < row_width(files.len()) - 1.0;
        let edges: Vec<AnyElement> = [(more_before, false), (more_after, true)]
            .into_iter()
            .filter(|(more, _)| *more)
            .flat_map(|(_, at_end)| self.render_edge(at_end, cx))
            .collect();
        div()
            .debug_selector(|| "waiting-files".to_string())
            .w_full()
            .pb(px(8.0))
            .mb(px(6.0))
            .border_b_1()
            .border_color(theme::hairline())
            .children(usage.map(|usage| {
                let (line, full) = usage_line(&usage);
                div()
                    .px(px(4.0))
                    .pt(px(1.0))
                    .text_right()
                    .text_size(px(theme::TEXT_XS))
                    .line_height(px(16.0))
                    .font_features(theme::tabular_nums())
                    .text_color(if full {
                        theme::warning()
                    } else {
                        theme::text_muted()
                    })
                    .child(line)
            }))
            .child(
                div()
                    .id("waiting-row")
                    .relative()
                    .w_full()
                    .h(px(2.0 * PAD + TILE + NAME_TOP + NAME_HEIGHT))
                    .overflow_hidden()
                    .on_scroll(cx.listener(Self::on_scroll))
                    .child(self.follow_pointer(cx))
                    .children(tiles)
                    .children(on_top)
                    .children(edges),
            )
            .into_any_element()
    }
}
