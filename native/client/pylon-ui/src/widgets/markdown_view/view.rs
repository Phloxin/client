//! The element: lays a message out, draws it and takes the mouse.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, CursorStyle, DispatchPhase, Element, ElementId,
    EntityId, GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollEvent, SharedString, Style,
    Window, canvas, div, point, prelude::*, px, relative, size,
};

use super::inline::Fonts;
use super::layout::{Face, Layout, MarkdownLook, Row, Target, UNBOUNDED};
use super::paint::{Bar, Picture};
use super::prepared::{Mention, PreparedMarkdown};
use super::selection::{Holder, Laid, MarkdownSelection};
use crate::widgets::tooltip::PylonTooltipExt;

/// What a view tells its owner.
#[derive(Clone, Debug, PartialEq)]
pub enum MarkdownEvent {
    /// A link was clicked.
    Link { address: SharedString },
    /// The mention of a person was clicked. `bounds` is where it is drawn in the window.
    Mention {
        id: SharedString,
        bounds: Bounds<Pixels>,
    },
    /// Whether [`MarkdownView::max_lines`] leaves some of the text out. Told when it changes, and first
    /// when something is cut.
    Cut(bool),
}

type Names = Rc<dyn Fn(&str) -> Option<String>>;
type EventHandler = Rc<dyn Fn(&MarkdownEvent, &mut Window, &mut App)>;

/// Draws a [`PreparedMarkdown`] as wide as the room it is given and as high as it gets.
pub struct MarkdownView {
    id: ElementId,
    text: Arc<PreparedMarkdown>,
    selection: MarkdownSelection,
    names: Names,
    on_event: Option<EventHandler>,
    look: MarkdownLook,
    max_lines: Option<usize>,
    query: SharedString,
    current: Option<usize>,
    order: Option<u64>,
}

impl MarkdownView {
    /// `id` tells this view from the others of the window, together with the ids of the elements around
    /// it, and has to stay the same as long as it shows the same message.
    pub fn new(
        id: impl Into<ElementId>,
        text: Arc<PreparedMarkdown>,
        selection: &MarkdownSelection,
    ) -> Self {
        Self {
            id: id.into(),
            text,
            selection: selection.clone(),
            names: Rc::new(|_| None),
            on_event: None,
            look: MarkdownLook::default(),
            max_lines: None,
            query: SharedString::default(),
            current: None,
            order: None,
        }
    }

    /// The name of the person with an id, for the mentions. `None` is drawn as `@unknown`.
    pub fn names(mut self, names: impl Fn(&str) -> Option<String> + 'static) -> Self {
        self.names = Rc::new(names);
        self
    }

    pub fn on_event(
        mut self,
        handler: impl Fn(&MarkdownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_event = Some(Rc::new(handler));
        self
    }

    /// The place the text is drawn for. A message, unless told otherwise.
    pub fn look(mut self, look: MarkdownLook) -> Self {
        self.look = look;
        self
    }

    /// Cuts the view off at the height of so many lines of plain text, fading out towards the end.
    pub fn max_lines(mut self, lines: usize) -> Self {
        self.max_lines = Some(lines.max(1));
        self
    }

    /// Marks every place that reads as `query`, in any case.
    pub fn highlight(mut self, query: impl Into<SharedString>) -> Self {
        self.query = query.into();
        self
    }

    /// Which of the marked places, from the first, is marked as the current one.
    pub fn current(mut self, index: usize) -> Self {
        self.current = Some(index);
        self
    }

    /// Its place among the texts of the same view that can be selected together, which are read by
    /// rising numbers. The view that draws them has to follow the pointer from one to the next: see
    /// [`MarkdownSelection::drag_to`].
    pub fn in_order(mut self, order: u64) -> Self {
        self.order = Some(order);
        self
    }
}

/// What a view keeps from frame to frame.
#[derive(Default)]
struct Kept {
    layout: Option<Rc<Layout>>,
    /// How wide the text would like to be.
    natural: Option<f32>,
    /// How far each area is scrolled.
    scroll: Vec<f32>,
    hovered: Option<Target>,
    bar: Option<Bar>,
    /// Between the left edge of the held scrollbar's handle and the pointer.
    grab: f32,
    cut: bool,
    found: Option<(SharedString, Rc<[Range<usize>]>)>,
}

type Shared = Rc<RefCell<Kept>>;

/// Lays the text out unless it already is for this room.
#[allow(clippy::too_many_arguments)]
fn lay_out(
    kept: &Shared,
    text: &Arc<PreparedMarkdown>,
    names: &[SharedString],
    face: Face,
    room: f32,
    slack: f32,
    window: &Window,
    cx: &App,
) -> Rc<Layout> {
    if let Some(layout) = &kept.borrow().layout
        && (layout.room - room).abs() <= slack
        && layout.face == face
        && (Arc::ptr_eq(&layout.prepared, text) || layout.prepared == *text)
    {
        return layout.clone();
    }
    let layout = Rc::new(Layout::new(
        text.clone(),
        names.to_vec(),
        face,
        room,
        &Fonts::new(cx),
        window.text_system(),
    ));
    let mut kept = kept.borrow_mut();
    kept.scroll.resize(layout.areas.len(), 0.0);
    for (scroll, area) in kept.scroll.iter_mut().zip(&layout.areas) {
        *scroll = scroll.min(area.max);
    }
    kept.layout = Some(layout.clone());
    layout
}

pub struct RequestState {
    kept: Shared,
    face: Face,
    names: Vec<SharedString>,
}

pub struct PrepaintState {
    view: GlobalElementId,
    kept: Shared,
    picture: Rc<Picture>,
    hitbox: Hitbox,
    /// Over the letters.
    rows: Vec<Hitbox>,
    /// Over links and mentions, with the pointer's shape and the tooltip, and the fading end.
    over: Vec<AnyElement>,
    /// Where the text is drawn in full.
    clip: Bounds<Pixels>,
}

impl Element for MarkdownView {
    type RequestLayoutState = RequestState;
    type PrepaintState = Option<PrepaintState>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, RequestState) {
        let kept: Shared = match id {
            Some(id) => window.with_element_state(id, |kept: Option<Shared>, _| {
                let kept = kept.unwrap_or_default();
                (kept.clone(), kept)
            }),
            None => Shared::default(),
        };
        let names = self.text.names(&*self.names);
        let face = Face::new(self.look, window.text_style().color);
        {
            let mut kept = kept.borrow_mut();
            let same = kept.layout.as_ref().map(|layout| {
                let same_text =
                    Arc::ptr_eq(&layout.prepared, &self.text) || layout.prepared == self.text;
                (
                    same_text,
                    same_text && layout.names == names && layout.face == face,
                )
            });
            if let Some((same_text, false)) = same {
                kept.layout = None;
                kept.natural = None;
                kept.found = None;
                kept.hovered = None;
                kept.bar = None;
                if !same_text {
                    kept.scroll.clear();
                }
            }
        }
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.min_size.width = px(0.0).into();
        style.flex_shrink = 0.0;
        let max_lines = self.max_lines;
        let (measured, text, drawn_names) = (kept.clone(), self.text.clone(), names.clone());
        let layout = window.request_measured_layout(style, move |known, available, window, cx| {
            let room = match (known.width, available.width) {
                (Some(width), _) | (None, AvailableSpace::Definite(width)) => f32::from(width),
                // It gets by with any width, so that a long word or a wide table widens nothing.
                (None, AvailableSpace::MinContent) => return size(px(0.0), px(0.0)),
                (None, AvailableSpace::MaxContent) => {
                    let known = measured.borrow().natural;
                    known.unwrap_or_else(|| {
                        let widest = lay_out(
                            &measured,
                            &text,
                            &drawn_names,
                            face,
                            UNBOUNDED,
                            0.0,
                            window,
                            cx,
                        )
                        .widest
                        .ceil();
                        measured.borrow_mut().natural = Some(widest);
                        widest
                    })
                }
            };
            let layout = lay_out(&measured, &text, &drawn_names, face, room, 0.0, window, cx);
            size(px(room), px(shown_height(&layout, max_lines)))
        });
        (layout, RequestState { kept, face, names })
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request: &mut RequestState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<PrepaintState> {
        let view = id?.clone();
        let kept = request.kept.clone();
        // The room is rounded to whole pixels after it was measured, which moves no word.
        let layout = lay_out(
            &kept,
            &self.text,
            &request.names,
            request.face,
            f32::from(bounds.size.width),
            1.0,
            window,
            cx,
        );
        let holder = Holder {
            view: view.clone(),
            painter: window.current_view(),
            order: self.order,
            text: self.text.clone(),
            names: request.names.clone(),
        };
        self.selection.refresh(&holder, cx);
        let selected = self.selection.range_in(&holder, cx).unwrap_or_default();
        if self.selection.has_keyboard_in(&view, cx) {
            window.set_focus_handle(&self.selection.focus_handle(cx), cx);
        }

        let cut = layout.height > shown_height(&layout, self.max_lines) + 1.0;
        if std::mem::replace(&mut kept.borrow_mut().cut, cut) != cut {
            self.tell(MarkdownEvent::Cut(cut), window, cx);
        }

        let origin = window.pixel_snap_point(bounds.origin);
        self.selection.note_place(
            &holder,
            || Laid {
                layout: layout.clone(),
                origin,
                scroll: kept.borrow().scroll.clone(),
                bounds,
                text: self.text.clone(),
                names: request.names.clone(),
            },
            cx,
        );
        let picture = {
            let mut kept = kept.borrow_mut();
            let found = self.found(&mut kept, &request.names);
            Rc::new(Picture {
                layout,
                origin,
                scroll: kept.scroll.clone(),
                selected,
                found,
                current: self.current,
                hovered_link: match kept.hovered {
                    Some(Target::Link(link)) => Some(link),
                    _ => None,
                },
                bar: kept.bar,
            })
        };
        // Letters that lean reach a little past the edges.
        let mut clip = bounds.extend(gpui::Edges {
            left: px(3.0),
            right: px(3.0),
            ..Default::default()
        });
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let (rows, mut over) = window
            .with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                self.targets(&picture, window, cx)
            });
        if cut {
            let end = clip.bottom();
            let fading = px(picture.layout.line_height).min(clip.size.height);
            clip.size.height = window.pixel_snap(end - fading) - clip.top();
            over.extend(fade(&picture, clip, end, window, cx));
        }
        Some(PrepaintState {
            view,
            kept,
            picture,
            hitbox,
            rows,
            over,
            clip,
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        request: &mut RequestState,
        prepaint: &mut Option<PrepaintState>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(state) = prepaint else {
            return;
        };
        for row in &state.rows {
            window.set_cursor_style(CursorStyle::IBeam, row);
        }
        self.listen(state, &request.names, window);
        state.picture.draw(state.clip, window, cx);
        for element in &mut state.over {
            element.paint(window, cx);
        }
    }
}

/// How much of the height is seen.
fn shown_height(layout: &Layout, max_lines: Option<usize>) -> f32 {
    let most = max_lines.map_or(f32::INFINITY, |lines| lines as f32 * layout.line_height);
    layout.height.min(most)
}

/// The last line of a cut text in strips, each fainter than the one above. A mask would do it in one,
/// but there is none, and what is behind the text is not known here.
fn fade(
    picture: &Rc<Picture>,
    above: Bounds<Pixels>,
    end: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Vec<AnyElement> {
    const STRIP: f32 = 3.0;
    let height = end - above.bottom();
    let count = (f32::from(height) / STRIP).ceil().max(1.0) as usize;
    // On whole pixels, or two strips would both draw the pixels they share.
    let edge = |i: usize| above.bottom() + height * (i as f32 / count as f32);
    let edges: Vec<Pixels> = (0..=count).map(|i| window.pixel_snap(edge(i))).collect();
    (0..count)
        .map(|i| {
            let picture = picture.clone();
            let strip = Bounds::from_corners(
                point(above.left(), edges[i]),
                point(above.right(), edges[i + 1]),
            );
            let mut element = div()
                .w(strip.size.width)
                .h(strip.size.height)
                .opacity(1.0 - (i as f32 + 0.5) / count as f32)
                .child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, window, cx| picture.draw(strip, window, cx),
                    )
                    .size_full(),
                )
                .into_any_element();
            element.prepaint_as_root(strip.origin, AvailableSpace::min_size(), window, cx);
            element
        })
        .collect()
}

/// The links and mentions of a row and the text of each in it.
fn targets_in(text: &PreparedMarkdown, row: &Row) -> Vec<(Target, Range<usize>)> {
    let mut out: Vec<(Target, Range<usize>)> = Vec::new();
    for span in text.spans[text.span_at(row.text.start)..]
        .iter()
        .take_while(|span| span.range.start < row.text.end)
    {
        let target = match (span.style.pill, span.style.link) {
            (Some(pill), _) => Target::Mention(pill),
            (None, Some(link)) => Target::Link(link),
            (None, None) => continue,
        };
        let range = span.range.start.max(row.text.start)..span.range.end.min(row.text.end);
        match out.last_mut() {
            Some((last, known)) if *last == target => known.end = range.end,
            _ => out.push((target, range)),
        }
    }
    out
}

/// An address in a tooltip: its start tells where it leads.
fn shortened(address: &str) -> SharedString {
    const LONGEST: usize = 120;
    match address.char_indices().nth(LONGEST) {
        Some((at, _)) => format!("{}…", &address[..at]).into(),
        None => address.to_string().into(),
    }
}

impl MarkdownView {
    /// Tells the owner once the frame or the event at hand is done with.
    fn tell(&self, event: MarkdownEvent, window: &Window, cx: &mut App) {
        if let Some(handler) = self.on_event.clone() {
            window.defer(cx, move |window, cx| handler(&event, window, cx));
        }
    }

    fn found(&self, kept: &mut Kept, names: &[SharedString]) -> Rc<[Range<usize>]> {
        if self.query.is_empty() {
            kept.found = None;
            return Rc::new([]);
        }
        match &kept.found {
            Some((query, found)) if *query == self.query => found.clone(),
            _ => {
                let found: Rc<[Range<usize>]> = self.text.matches(&self.query, names).into();
                kept.found = Some((self.query.clone(), found.clone()));
                found
            }
        }
    }

    /// Whether a click on it is told to the owner.
    fn is_clickable(&self, target: Target) -> bool {
        match target {
            Target::Link(_) => true,
            Target::Mention(pill) => match self.text.mentions.get(pill as usize) {
                Some(Mention::Person(id)) => (self.names)(id).is_some(),
                _ => false,
            },
        }
    }

    /// The hitboxes of the rows in sight, and an element over each link and mention of theirs.
    fn targets(
        &self,
        picture: &Picture,
        window: &mut Window,
        cx: &mut App,
    ) -> (Vec<Hitbox>, Vec<AnyElement>) {
        let (mut hitboxes, mut over) = (Vec::new(), Vec::new());
        let seen = window.content_mask().bounds;
        let layout = &picture.layout;
        let in_sight =
            f32::from(seen.top() - picture.origin.y)..f32::from(seen.bottom() - picture.origin.y);
        for section in layout.sections_in(in_sight.clone()) {
            let scroll = section.area.map_or(0.0, |area| picture.scroll[area]);
            let mut mask = seen;
            if let Some(area) = section.area {
                let clip = layout.areas[area].clip;
                mask = mask.intersect(&Bounds::new(
                    picture.origin + point(px(clip.x), px(clip.y)),
                    size(px(clip.width), px(clip.height)),
                ));
            }
            for i in layout.rows_in(section.rows.clone(), in_sight.clone()) {
                let row = &layout.rows[i];
                let place = |span: Range<f32>| {
                    let left = row.left - scroll + span.start;
                    let bounds = Bounds::new(
                        picture.origin + point(px(left), px(row.top)),
                        size(px(span.end - span.start), px(row.height)),
                    );
                    let part = bounds.intersect(&mask);
                    (part.size.width > px(0.0) && part.size.height > px(0.0)).then_some(part)
                };
                let Some(bounds) = place(0.0..row.width) else {
                    continue;
                };
                hitboxes.push(window.insert_hitbox(bounds, HitboxBehavior::Normal));
                let mut targets = targets_in(&self.text, row);
                targets.retain(|(target, _)| self.is_clickable(*target));
                if targets.is_empty() {
                    continue;
                }
                let from = picture.origin.x + px(row.left - scroll);
                let across = f32::from(mask.left() - from)..f32::from(mask.right() - from);
                let letters = layout.letters(i, across);
                for (target, range) in targets {
                    for bounds in letters.spans(&range).into_iter().filter_map(place) {
                        let id = ElementId::named_usize("markdown-target", range.start);
                        let element = div()
                            .id(id)
                            .w(bounds.size.width)
                            .h(bounds.size.height)
                            .cursor_pointer();
                        let mut element = match target {
                            Target::Link(link) => {
                                let address = &self.text.links[link as usize].0;
                                element.pylon_tooltip(shortened(address)).into_any_element()
                            }
                            Target::Mention(_) => element.into_any_element(),
                        };
                        element.prepaint_as_root(
                            bounds.origin,
                            AvailableSpace::min_size(),
                            window,
                            cx,
                        );
                        over.push(element);
                    }
                }
            }
        }
        (hitboxes, over)
    }

    fn listen(&self, state: &PrepaintState, names: &[SharedString], window: &mut Window) {
        let painter = window.current_view();
        let mouse = Rc::new(Mouse {
            view: state.view.clone(),
            painter,
            order: self.order,
            kept: state.kept.clone(),
            layout: state.picture.layout.clone(),
            origin: state.picture.origin,
            text: self.text.clone(),
            names: names.to_vec(),
            selection: self.selection.clone(),
            hitbox: state.hitbox.clone(),
        });

        let this = mouse.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                this.down(event, window, cx);
            }
        });
        let this = mouse.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                this.moved(event, window, cx);
            }
        });
        let this = mouse.clone();
        let (handler, name_of) = (self.on_event.clone(), self.names.clone());
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                return;
            }
            let Some(target) = this.up(event, window, cx) else {
                return;
            };
            let told = match target {
                Target::Link(link) => {
                    this.text
                        .links
                        .get(link as usize)
                        .map(|(address, _)| MarkdownEvent::Link {
                            address: address.clone(),
                        })
                }
                Target::Mention(pill) => match this.text.mentions.get(pill as usize) {
                    Some(Mention::Person(id)) if name_of(id).is_some() => {
                        Some(MarkdownEvent::Mention {
                            id: id.clone(),
                            bounds: this.bounds_of_mention(pill),
                        })
                    }
                    _ => None,
                },
            };
            if let (Some(told), Some(handler)) = (told, handler.clone()) {
                window.defer(cx, move |window, cx| handler(&told, window, cx));
            }
        });
        if state.picture.layout.areas.is_empty() {
            return;
        }
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && mouse.hitbox.should_handle_scroll(window) {
                mouse.wheel(event, cx);
            }
        });
    }
}

/// What the listeners of a frame go by.
struct Mouse {
    view: GlobalElementId,
    painter: EntityId,
    order: Option<u64>,
    kept: Shared,
    layout: Rc<Layout>,
    origin: Point<Pixels>,
    text: Arc<PreparedMarkdown>,
    names: Vec<SharedString>,
    selection: MarkdownSelection,
    hitbox: Hitbox,
}

impl Mouse {
    fn local(&self, position: Point<Pixels>) -> (f32, f32) {
        let at = position - self.origin;
        (f32::from(at.x), f32::from(at.y))
    }

    fn offset_at(&self, position: Point<Pixels>) -> usize {
        let (x, y) = self.local(position);
        self.layout.offset_at(x, y, &self.kept.borrow().scroll)
    }

    fn target_at(&self, position: Point<Pixels>, window: &Window) -> Option<Target> {
        let (x, y) = self.local(position);
        let over = self.hitbox.is_hovered(window);
        over.then(|| self.layout.target_at(x, y, &self.kept.borrow().scroll))?
    }

    /// The area whose scrollbar is under a point.
    fn bar_at(&self, position: Point<Pixels>) -> Option<usize> {
        let (x, y) = self.local(position);
        let area = self.layout.area_at(x, y)?;
        self.layout.areas[area].track.contains(x, y).then_some(area)
    }

    fn scroll_of(&self, area: usize) -> f32 {
        self.kept.borrow().scroll.get(area).copied().unwrap_or(0.0)
    }

    fn scroll_to(&self, area: usize, to: f32, cx: &mut App) -> bool {
        let to = to.clamp(0.0, self.layout.areas[area].max);
        let changed = match self.kept.borrow_mut().scroll.get_mut(area) {
            Some(scroll) if *scroll != to => {
                *scroll = to;
                true
            }
            _ => false,
        };
        if changed {
            cx.notify(self.painter);
        }
        changed
    }

    fn down(&self, event: &MouseDownEvent, window: &mut Window, cx: &mut App) {
        if !self.hitbox.is_hovered(window) {
            self.selection.pressed_elsewhere(cx);
            return;
        }
        if let Some(area) = self.bar_at(event.position) {
            let (x, _) = self.local(event.position);
            let scroll = self.scroll_of(area);
            let thumb = self.layout.areas[area].thumb(scroll);
            let on_thumb = (thumb.x..thumb.right()).contains(&x);
            let grab = if on_thumb {
                x - thumb.x
            } else {
                thumb.width / 2.0
            };
            {
                let mut kept = self.kept.borrow_mut();
                kept.bar = Some(Bar { area, held: true });
                kept.grab = grab;
            }
            let to = self.layout.areas[area].scroll_for_thumb(x - grab);
            if !on_thumb {
                self.scroll_to(area, to, cx);
            }
            cx.notify(self.painter);
            cx.stop_propagation();
            return;
        }
        self.selection.press(
            Holder {
                view: self.view.clone(),
                painter: self.painter,
                order: self.order,
                text: self.text.clone(),
                names: self.names.clone(),
            },
            self.offset_at(event.position),
            event.click_count,
            event.modifiers.shift,
            self.target_at(event.position, window),
            event.position,
            window,
            cx,
        );
    }

    fn moved(&self, event: &MouseMoveEvent, window: &mut Window, cx: &mut App) {
        let is_down = event.pressed_button == Some(MouseButton::Left);
        let bar = self.kept.borrow().bar;
        if let Some(Bar { area, held: true }) = bar
            && is_down
        {
            let x = self.local(event.position).0 - self.kept.borrow().grab;
            self.scroll_to(area, self.layout.areas[area].scroll_for_thumb(x), cx);
            return;
        }
        if self.selection.is_dragging(&self.view, cx) {
            if !is_down {
                // The button went up outside of the window.
                self.selection.release(cx);
            } else if self.selection.is_across(cx) {
                return;
            } else {
                let offset = self.offset_at(event.position);
                if self.selection.drag(offset, event.position, window, cx) {
                    let scroll = self.kept.borrow().scroll.clone();
                    if let Some((area, to)) = self.layout.reveal(offset, &scroll) {
                        self.scroll_to(area, to, cx);
                    }
                }
                return;
            }
        }
        let hovered = self.target_at(event.position, window);
        let bar = self
            .hitbox
            .is_hovered(window)
            .then(|| self.bar_at(event.position))
            .flatten()
            .map(|area| Bar { area, held: false });
        let changed = {
            let mut kept = self.kept.borrow_mut();
            let changed = kept.hovered != hovered || kept.bar != bar;
            kept.hovered = hovered;
            kept.bar = bar;
            changed
        };
        if changed {
            cx.notify(self.painter);
        }
    }

    /// Returns the link or mention that was clicked.
    fn up(&self, event: &MouseUpEvent, window: &mut Window, cx: &mut App) -> Option<Target> {
        {
            let mut kept = self.kept.borrow_mut();
            if let Some(bar) = kept.bar.as_mut().filter(|bar| bar.held) {
                bar.held = false;
                cx.notify(self.painter);
                return None;
            }
        }
        if !self.selection.is_dragging(&self.view, cx) {
            return None;
        }
        let pressed = self.selection.release(cx)?;
        (self.target_at(event.position, window) == Some(pressed)).then_some(pressed)
    }

    fn wheel(&self, event: &ScrollEvent, cx: &mut App) {
        let (x, y) = self.local(event.position);
        let Some(area) = self.layout.area_at(x, y) else {
            return;
        };
        let delta = event.delta.pixel_delta(px(self.layout.line_height));
        let (mut dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if dx == 0.0 && event.modifiers.shift {
            dx = dy;
        } else if dx.abs() <= dy.abs() {
            // A turn that goes mostly up or down is for the list around the view.
            return;
        }
        let now = self.scroll_of(area);
        if self.scroll_to(area, now - dx, cx) {
            cx.stop_propagation();
        }
    }

    fn bounds_of_mention(&self, pill: u32) -> Bounds<Pixels> {
        let kept = self.kept.borrow();
        let place = self.layout.place_of_mention(pill, &kept.scroll);
        let rect = place.unwrap_or_default();
        Bounds::new(
            self.origin + point(px(rect.x), px(rect.y)),
            size(px(rect.width), px(rect.height)),
        )
    }
}
