//! Draws the rows of the editor and takes the mouse.

use gpui::{
    App, AvailableSpace, Bounds, ContentMask, CursorStyle, DispatchPhase, Element, ElementId,
    ElementInputHandler, Entity, Focusable, GlobalElementId, Hitbox, HitboxBehavior,
    InspectorElementId, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PaintQuad, Pixels, ScrollEvent, Style, TextAlign, TextRun, Window, fill, point, px, relative,
    size,
};

use super::input::MultiLineInput;
use super::layout::{Layout, QUOTE_BAR, ShapedLine};
use super::wrap::{Wrap, visible_lines};
use crate::emoji_text::with_emoji_runs;
use crate::theme;
use crate::widgets::scrollbar::ScrollbarModel;

const CARET_WIDTH: f32 = 2.0;
/// A selected line break is shown this wide.
const BREAK_WIDTH: f32 = 5.0;
/// Between the background of a pill or of code and the edges of its row.
const TINT_INSET: f32 = 1.0;
const TINT_RADIUS: f32 = 4.0;

pub(super) struct EditorElement {
    input: Entity<MultiLineInput>,
}

impl EditorElement {
    pub fn new(input: Entity<MultiLineInput>) -> Self {
        Self { input }
    }
}

impl Element for EditorElement {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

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
        // The text style is that of the elements around this one, known only here.
        let font = window.text_style().font();
        self.input.update(cx, |input, _| input.set_font(font));
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.min_size.width = px(0.0).into();
        style.flex_shrink = 0.0;
        let input = self.input.clone();
        let layout = window.request_measured_layout(style, move |known, available, window, cx| {
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(width) => width,
                AvailableSpace::MinContent => px(0.0),
                AvailableSpace::MaxContent => window.viewport_size().width,
            });
            input.update(cx, |input, _| {
                let layout = input.lay_out(width, window);
                size(
                    width,
                    layout.line_height * visible_lines(layout.row_count()) as f32,
                )
            })
        });
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        let scrolls_on = self
            .input
            .update(cx, |input, _| input.place(bounds, window));
        if scrolls_on {
            window.request_animation_frame();
        }
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let input = self.input.read(cx);
        let enabled = !input.is_disabled();
        let focus_handle = input.focus_handle(cx);
        let focused = enabled && focus_handle.is_focused(window);
        if enabled {
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
            window.handle_input(
                &focus_handle,
                ElementInputHandler::new(bounds, self.input.clone()),
                cx,
            );
            self.listen(bounds, hitbox, window);
        }
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            self.input
                .update(cx, |input, cx| draw(input, bounds, focused, window, cx));
        });
    }
}

impl EditorElement {
    fn listen(&self, bounds: Bounds<Pixels>, hitbox: &Hitbox, window: &mut Window) {
        let (input, over) = (self.input.clone(), hitbox.clone());
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble
                && event.button == MouseButton::Left
                && over.is_hovered(window)
            {
                input.update(cx, |input, cx| {
                    let extend = event.modifiers.shift;
                    input.mouse_down(event.position, event.click_count, extend, window, cx);
                });
                // Or an element around the editor takes the focus back.
                window.prevent_default();
            }
        });
        let input = self.input.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !input.read(cx).model().is_dragging() {
                return;
            }
            input.update(cx, |input, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    input.mouse_drag(event.position, window, cx);
                } else {
                    // The button went up outside the window.
                    input.mouse_up(cx);
                }
            });
        });
        let input = self.input.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble
                && event.button == MouseButton::Left
                && input.read(cx).model().is_dragging()
            {
                input.update(cx, |input, cx| input.mouse_up(cx));
            }
        });
        let (input, over) = (self.input.clone(), hitbox.clone());
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !over.should_handle_scroll(window) {
                return;
            }
            let line = input.read(cx).lettering().line_height;
            let delta = event.delta.pixel_delta(line).y;
            // At either end the turn is left to whatever scrolls around the editor.
            if bounds.contains(&event.position)
                && input.update(cx, |input, cx| input.scroll_by(delta, cx))
            {
                cx.stop_propagation();
            }
        });
    }
}

fn draw(
    input: &MultiLineInput,
    bounds: Bounds<Pixels>,
    focused: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let Some((layout, model)) = input.drawn() else {
        return;
    };
    let scroll = input.scroll_offset();
    let origin = bounds.origin - point(px(0.0), scroll);
    let line_height = layout.line_height;
    let selection = model.selection();
    let selected = selection.range();

    let first = (scroll / line_height).floor().max(0.0) as usize;
    let last = ((scroll + bounds.size.height) / line_height).ceil() as usize;
    let row_top = |row: usize| origin.y + line_height * row as f32;

    let mut below: Vec<PaintQuad> = Vec::new();
    let mut over: Vec<PaintQuad> = Vec::new();
    let mut lines: Vec<&ShapedLine> = Vec::new();
    for line in &layout.lines {
        if line.first_row + line.rows() <= first || line.first_row >= last {
            continue;
        }
        lines.push(line);
        let top = row_top(line.first_row);
        let whole = Bounds::new(
            point(origin.x, top),
            size(layout.width, line_height * line.rows() as f32),
        );
        if line.blocks.code {
            below.push(fill(whole, theme::hairline()));
        }
        if line.blocks.quote {
            let bar = size(px(QUOTE_BAR), whole.size.height);
            below.push(fill(Bounds::new(whole.origin, bar), theme::border_light()));
        }
        let left = origin.x + px(line.left());
        let drawn_selection = line.line.to_drawn(selected.start)..line.line.to_drawn(selected.end);
        let touches = !selected.is_empty()
            && selected.start <= line.line.range.end
            && line.line.range.start <= selected.end;
        let rows = first.saturating_sub(line.first_row)..line.rows().min(last - line.first_row);
        for row in rows {
            let top = row_top(line.first_row + row);
            let span = |span: std::ops::Range<Pixels>, inset: f32| {
                Bounds::from_corners(
                    point(left + span.start, top + px(inset)),
                    point(left + span.end, top + line_height - px(inset)),
                )
            };
            for code in &line.code {
                for part in line.spans(row, code) {
                    below.push(
                        fill(span(part, TINT_INSET), theme::hairline())
                            .corner_radii(px(TINT_RADIUS)),
                    );
                }
            }
            for pill in line.line.stands.iter().filter(|stand| stand.is_pill) {
                for part in line.spans(row, &pill.drawn) {
                    below.push(
                        fill(span(part, TINT_INSET), theme::mention_tint())
                            .corner_radii(px(TINT_RADIUS)),
                    );
                }
            }
            if touches {
                let mut parts = line.spans(row, &drawn_selection);
                let breaks = row + 1 == line.rows()
                    && selected.start <= line.line.range.end
                    && line.line.range.end < selected.end;
                if breaks {
                    let end = line.shaped.rows().last().map_or(px(0.0), |row| row.width());
                    match parts.last_mut() {
                        Some(last) if last.end == end => last.end = end + px(BREAK_WIDTH),
                        _ => parts.push(end..end + px(BREAK_WIDTH)),
                    }
                }
                for part in parts {
                    over.push(fill(span(part, 0.0), theme::selection()));
                }
            }
        }
    }
    for quad in below.into_iter().chain(over) {
        window.paint_quad(quad);
    }

    let caret = (focused && selection.is_empty()).then(|| {
        let at = layout.caret_bounds(selection.head, model.affinity());
        let x = (origin.x + at.origin.x)
            .min(bounds.right() - px(CARET_WIDTH))
            .max(bounds.left());
        Bounds::new(
            point(x, origin.y + at.origin.y + px(1.0)),
            size(px(CARET_WIDTH), line_height - px(2.0)),
        )
    });
    let thumb = thumb(layout, scroll, bounds);
    if let Some(text) = input.placeholder_text() {
        let lettering = input.lettering();
        let run = TextRun {
            len: text.len(),
            font: lettering.font.clone(),
            color: theme::text_3().into(),
            ..TextRun::default()
        };
        let runs = with_emoji_runs(&text, vec![run]);
        let line = window
            .text_system()
            .shape_line(text, lettering.size, &runs, None);
        line.paint(origin, line_height, TextAlign::Left, None, window, cx)
            .ok();
    }
    for line in lines {
        let at = point(origin.x + px(line.left()), row_top(line.first_row));
        line.shaped
            .paint(at, line_height, TextAlign::Left, None, window, cx)
            .ok();
    }
    if let Some(caret) = caret {
        window.paint_quad(fill(caret, theme::primary()));
    }
    if let Some(thumb) = thumb {
        window.paint_quad(fill(thumb, theme::border_light()).corner_radii(px(3.0)));
    }
}

/// The handle that shows how far the text is scrolled, when it is higher than the editor.
fn thumb(layout: &Layout, scroll: Pixels, bounds: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let height = f32::from(bounds.size.height);
    let (top, length) = ScrollbarModel::new(
        height,
        f32::from(layout.height()),
        f32::from(scroll),
        height,
    )
    .thumb_geometry()?;
    let width = px(theme::SCROLLBAR_WIDTH);
    Some(Bounds::new(
        point(bounds.right() - width, bounds.top() + px(top)),
        size(width, px(length)),
    ))
}
