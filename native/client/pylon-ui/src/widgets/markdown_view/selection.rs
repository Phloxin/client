//! The one selection of a window's messages.
//!
//! It begins in one text and may end in another that the same view draws, if both have a place in an
//! order (`MarkdownView::in_order`). Its ends are kept by text and offset, so the texts between need
//! not be laid out. Which text the pointer has reached, and what is copied of all that lies between
//! the two, only the owner of the texts knows: it tells through [`MarkdownSelection::drag_to`].

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Bounds, ClipboardItem, Entity, EntityId, FocusHandle, GlobalElementId,
    Pixels, Point, SharedString, Subscription, WeakEntity, Window,
};

use super::layout::{Layout, Target};
use super::prepared::PreparedMarkdown;

/// What a drag goes by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Unit {
    #[default]
    Character,
    Word,
    Block,
}

impl Unit {
    pub fn of_clicks(count: usize) -> Self {
        match count {
            0 | 1 => Self::Character,
            2 => Self::Word,
            _ => Self::Block,
        }
    }

    fn around(self, text: &PreparedMarkdown, offset: usize) -> Range<usize> {
        match self {
            Self::Character => offset..offset,
            Self::Word => text.word_at(offset),
            Self::Block => text.unit_at(offset),
        }
    }
}

/// The view a selection is in.
#[derive(Clone)]
pub(super) struct Holder {
    pub view: GlobalElementId,
    /// What has to be drawn again when the selection changes.
    pub painter: EntityId,
    /// The text's place among those that are selected together.
    pub order: Option<u64>,
    pub text: Arc<PreparedMarkdown>,
    pub names: Vec<SharedString>,
}

/// How far a drag has come in a text other than the one it began in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reach {
    /// Nothing of what belongs to this text is selected, but all before it.
    Before,
    /// To the letter nearest to this point of the window.
    At(Point<Pixels>),
    /// All of it is selected, with what stands under the text.
    After,
}

/// Where in a text's surroundings an end of a selection is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SelectedEnd {
    Before,
    Within,
    After,
}

/// A selection over several texts: the first and the last of them by their places in the order, and
/// where it begins and ends there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectedSpan {
    pub first: (u64, SelectedEnd),
    pub last: (u64, SelectedEnd),
}

/// Puts together what is copied of a selection over several texts. It is given what is selected of
/// the first and of the last text, empty where the end is not within that text.
pub type WholeText = Rc<dyn Fn(&SelectedSpan, [String; 2], &App) -> String>;

#[derive(Clone)]
enum End {
    Before,
    Within {
        text: Arc<PreparedMarkdown>,
        names: Vec<SharedString>,
        range: Range<usize>,
    },
    After,
}

impl End {
    fn kind(&self) -> SelectedEnd {
        match self {
            Self::Before => SelectedEnd::Before,
            Self::Within { .. } => SelectedEnd::Within,
            Self::After => SelectedEnd::After,
        }
    }

    fn range(&self) -> Option<Range<usize>> {
        match self {
            Self::Within { range, .. } => Some(range.clone()),
            _ => None,
        }
    }
}

/// The moving end while it is in another text than the selection began in.
struct Beyond {
    order: u64,
    end: End,
    whole: WholeText,
}

/// A text as it was laid out last.
pub(super) struct Laid {
    pub layout: Rc<Layout>,
    pub origin: Point<Pixels>,
    pub scroll: Vec<f32>,
    pub bounds: Bounds<Pixels>,
    pub text: Arc<PreparedMarkdown>,
    pub names: Vec<SharedString>,
}

impl Laid {
    fn offset_at(&self, position: Point<Pixels>) -> usize {
        let at = position - self.origin;
        let (x, y) = (f32::from(at.x), f32::from(at.y));
        self.layout.offset_at(x, y, &self.scroll)
    }
}

struct Held {
    holder: Holder,
    /// Where the selection began, and its moving end.
    anchor: Range<usize>,
    head: Range<usize>,
    unit: Unit,
    dragging: bool,
    /// A link or mention the button went down on, and where: it is pressed as long as the pointer stays.
    pressed: Option<(Target, Point<Pixels>)>,
    beyond: Option<Beyond>,
}

impl Held {
    fn range(&self) -> Range<usize> {
        self.anchor.start.min(self.head.start)..self.anchor.end.max(self.head.end)
    }

    /// The order's place of the text it began in and the end in another, if that is where it is.
    fn across(&self) -> Option<(u64, &Beyond)> {
        self.holder.order.zip(self.beyond.as_ref())
    }

    /// Whether anything is selected, be it only what stands between two texts.
    fn selects(&self) -> bool {
        self.across().is_some() || !self.range().is_empty()
    }

    /// What is selected of a text the selection goes over or ends in.
    fn range_in(&self, holder: &Holder) -> Option<Range<usize>> {
        let all = 0..holder.text.text.len();
        let own = holder.view == self.holder.view;
        let Some((began, beyond)) = self.across() else {
            return own.then(|| self.range());
        };
        let down = beyond.order > began;
        if own {
            return Some(if down {
                self.anchor.start..all.end
            } else {
                0..self.anchor.end
            });
        }
        let order = holder.order?;
        if holder.painter != self.holder.painter {
            return None;
        }
        if order == beyond.order {
            return Some(match (&beyond.end, down) {
                (End::Within { range, .. }, true) => 0..range.end.min(all.end),
                (End::Within { range, .. }, false) => range.start.min(all.end)..all.end,
                (End::Before, true) | (End::After, false) => 0..0,
                (End::Before, false) | (End::After, true) => all,
            });
        }
        let between = began.min(beyond.order)..began.max(beyond.order);
        (between.contains(&order) && order != began).then_some(all)
    }

    fn span(&self) -> Option<SelectedSpan> {
        let (began, beyond) = self.across()?;
        let (from, to) = (
            (began, SelectedEnd::Within),
            (beyond.order, beyond.end.kind()),
        );
        let (first, last) = if beyond.order > began {
            (from, to)
        } else {
            (to, from)
        };
        Some(SelectedSpan { first, last })
    }

    /// Of a selection over several texts what is selected in the first and the last.
    fn texts_of_ends(&self) -> Option<[String; 2]> {
        let (began, beyond) = self.across()?;
        let down = beyond.order > began;
        let (text, names) = (&self.holder.text, &self.holder.names);
        let own = if down {
            text.copy(self.anchor.start..text.text.len(), names)
        } else {
            text.copy(0..self.anchor.end, names)
        };
        let other = match &beyond.end {
            End::Within { text, names, range } if down => text.copy(0..range.end, names),
            End::Within { text, names, range } => text.copy(range.start..text.text.len(), names),
            _ => String::new(),
        };
        Some(if down { [own, other] } else { [other, own] })
    }
}

pub(super) struct SelectionState {
    focus: FocusHandle,
    held: Option<Held>,
    /// Set by the press that is being handled, so that the other views leave it alone.
    just_begun: bool,
    /// The texts in the order that are drawn by the view with the selection, by their places in it.
    laid: HashMap<u64, Laid>,
    _copy_key: Subscription,
}

/// How far the pointer may move on a link before the press becomes a selection.
const PRESS_SLACK: f32 = 4.0;

/// The selection that all [`MarkdownView`](super::MarkdownView)s of a window share. The window's owner
/// makes one and gives it to every view: beginning a selection in one of them ends that of another.
///
/// While something is selected it has the keyboard focus, and Ctrl+C copies it.
#[derive(Clone)]
pub struct MarkdownSelection {
    pub(super) state: Entity<SelectionState>,
}

impl MarkdownSelection {
    pub fn new(cx: &mut App) -> Self {
        let state = cx.new(|cx| {
            let this: WeakEntity<SelectionState> = cx.weak_entity();
            let copy_key = cx.intercept_keystrokes(move |event, window, cx| {
                let keystroke = &event.keystroke;
                let modifiers = keystroke.modifiers;
                if keystroke.key != "c"
                    || !modifiers.secondary(cx)
                    || modifiers.number_of_modifiers() != 1
                {
                    return;
                }
                let Some(state) = this.upgrade() else {
                    return;
                };
                if state.read(cx).focus.is_focused(window) && (Self { state }).copy(cx) {
                    cx.stop_propagation();
                }
            });
            SelectionState {
                focus: cx.focus_handle(),
                held: None,
                just_begun: false,
                laid: HashMap::new(),
                _copy_key: copy_key,
            }
        });
        Self { state }
    }

    /// What is selected as plain text, or `None`.
    pub fn selected_text(&self, cx: &App) -> Option<String> {
        let held = self.state.read(cx).held.as_ref()?;
        if let Some((span, texts)) = held.span().zip(held.texts_of_ends()) {
            let (_, beyond) = held.across()?;
            let text = (beyond.whole)(&span, texts, cx);
            return (!text.is_empty()).then_some(text);
        }
        let range = held.range();
        (!range.is_empty()).then(|| held.holder.text.copy(range, &held.holder.names))
    }

    /// Puts what is selected on the clipboard. Returns whether anything was.
    pub fn copy(&self, cx: &mut App) -> bool {
        let Some(text) = self.selected_text(cx) else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    /// Selects nothing.
    pub fn clear(&self, cx: &mut App) {
        let held = self.state.update(cx, |state, _| {
            state.laid.clear();
            state.held.take()
        });
        if let Some(held) = held {
            cx.notify(held.holder.painter);
        }
    }

    /// Selects nothing if the selection is in a text that `painter` draws, and leaves one in
    /// another view's alone.
    pub fn clear_in(&self, painter: EntityId, cx: &mut App) {
        let held = self.state.read(cx).held.as_ref();
        if held.is_some_and(|held| held.holder.painter == painter) {
            self.clear(cx);
        }
    }

    /// What has the keyboard while something is selected. It is only in the window while the text
    /// with the selection is laid out: a list keeps that one laid out also when it is out of sight,
    /// or the keyboard goes elsewhere and Ctrl+C copies nothing.
    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.state.read(cx).focus.clone()
    }

    /// The selection in a view, empty where only a click was.
    pub(super) fn range_in(&self, holder: &Holder, cx: &App) -> Option<Range<usize>> {
        let held = self.state.read(cx).held.as_ref()?;
        held.range_in(holder)
    }

    /// What is selected of the text at this place in the order, drawn or not.
    #[cfg(test)]
    pub(super) fn range_at(
        &self,
        order: u64,
        text: &Arc<PreparedMarkdown>,
        cx: &App,
    ) -> Option<Range<usize>> {
        let held = self.state.read(cx).held.as_ref()?;
        let mut holder = held.holder.clone();
        if holder.order != Some(order) {
            holder.view = GlobalElementId::default();
        }
        (holder.order, holder.text) = (Some(order), text.clone());
        held.range_in(&holder)
    }

    /// Whether the selection began in `view` and something is or is about to be selected: the keyboard
    /// is with that one view, however many the selection goes over.
    pub(super) fn has_keyboard_in(&self, view: &GlobalElementId, cx: &App) -> bool {
        let held = self.state.read(cx).held.as_ref();
        // Also in the moment of a drag in which nothing is: the keyboard would go elsewhere.
        held.is_some_and(|held| held.holder.view == *view && (held.selects() || held.dragging))
    }

    // ── Over several texts ─────────────────────────────────────────────────

    /// The place in the order of the text that a selection in what `painter` draws began in.
    pub fn began_in(&self, painter: EntityId, cx: &App) -> Option<u64> {
        let held = self.state.read(cx).held.as_ref()?;
        (held.holder.painter == painter).then_some(held.holder.order)?
    }

    /// The same while the button is still down.
    pub fn dragged_from(&self, painter: EntityId, cx: &App) -> Option<u64> {
        let held = self.state.read(cx).held.as_ref();
        held.filter(|held| held.dragging)?;
        self.began_in(painter, cx)
    }

    /// The selection in what `painter` draws, if it goes over several texts.
    pub fn span_in(&self, painter: EntityId, cx: &App) -> Option<SelectedSpan> {
        let held = self.state.read(cx).held.as_ref()?;
        (held.holder.painter == painter).then(|| held.span())?
    }

    /// Where the text at this place in the order was drawn last. Known only while there is a
    /// selection in what the same view draws.
    pub fn place_of(&self, order: u64, cx: &App) -> Option<Bounds<Pixels>> {
        self.state.read(cx).laid.get(&order).map(|laid| laid.bounds)
    }

    /// To be told by the painter before it draws anew: which texts it draws may have changed.
    pub fn forget_places(&self, painter: EntityId, cx: &mut App) {
        if self.began_in(painter, cx).is_some() {
            self.state.update(cx, |state, _| state.laid.clear());
        }
    }

    pub(super) fn note_place(&self, holder: &Holder, laid: impl FnOnce() -> Laid, cx: &mut App) {
        let Some(order) = holder.order else {
            return;
        };
        if self.began_in(holder.painter, cx).is_some() {
            self.state
                .update(cx, |state, _| state.laid.insert(order, laid()));
        }
    }

    /// The pointer that holds a selection has come to another text than it began in. `whole` is
    /// asked when the selection is copied.
    pub fn drag_to(&self, order: u64, reach: Reach, whole: &WholeText, cx: &mut App) {
        let painter = self.state.update(cx, |state, _| {
            let held = state.held.as_mut().filter(|held| held.dragging)?;
            if held.holder.order.is_none_or(|began| began == order) {
                return None;
            }
            let end = match reach {
                Reach::Before => End::Before,
                Reach::After => End::After,
                Reach::At(position) => {
                    let laid = state.laid.get(&order)?;
                    let offset = laid.offset_at(position);
                    End::Within {
                        text: laid.text.clone(),
                        names: laid.names.clone(),
                        range: held.unit.around(&laid.text, offset),
                    }
                }
            };
            held.pressed = None;
            let same = held.beyond.as_ref().is_some_and(|before| {
                before.order == order
                    && before.end.kind() == end.kind()
                    && before.end.range() == end.range()
            });
            let whole = whole.clone();
            held.beyond = Some(Beyond { order, end, whole });
            (!same).then_some(held.holder.painter)
        });
        if let Some(painter) = painter {
            cx.notify(painter);
        }
    }

    /// The pointer that holds a selection is at the text it began in, which may have come to a
    /// pointer that stands still.
    pub fn drag_back(&self, position: Point<Pixels>, cx: &mut App) {
        let painter = self.state.update(cx, |state, _| {
            let held = state.held.as_mut().filter(|held| held.dragging)?;
            let mut changed = held.beyond.take().is_some();
            if let Some(laid) = state.laid.get(&held.holder.order?) {
                let head = held.unit.around(&laid.text, laid.offset_at(position));
                changed |= head != held.head;
                held.head = head;
                held.pressed = None;
            }
            changed.then_some(held.holder.painter)
        });
        if let Some(painter) = painter {
            cx.notify(painter);
        }
    }

    /// A press with Shift in another text than the selection began in takes its end there. To be told
    /// before the texts hear of the press.
    pub fn extend_to(&self, order: u64, reach: Reach, whole: &WholeText, cx: &mut App) {
        self.state.update(cx, |state, _| {
            state.just_begun = true;
            if let Some(held) = &mut state.held {
                held.dragging = true;
            }
        });
        self.drag_to(order, reach, whole, cx);
        let state = self.state.clone();
        cx.defer(move |cx| state.update(cx, |state, _| state.just_begun = false));
    }

    /// Gives the keyboard to the selection, if anything is selected.
    pub fn take_keyboard(&self, window: &mut Window, cx: &mut App) {
        let state = self.state.read(cx);
        let selects = state.held.as_ref().is_some_and(Held::selects);
        if selects && !state.focus.is_focused(window) {
            window.focus(&self.focus_handle(cx), cx);
        }
    }

    /// The button went up, and the text the selection began in may not be there to hear of it.
    pub fn let_go(&self, painter: EntityId, cx: &mut App) {
        if self.dragged_from(painter, cx).is_some() {
            self.release(cx);
        }
    }

    /// Ends a selection whose far end is in this text if it no longer reads as it did.
    pub fn text_is(&self, order: u64, text: &Arc<PreparedMarkdown>, cx: &mut App) {
        if self.ends_in_other_words(order, text, cx) {
            self.clear(cx);
        }
    }

    /// Whether the far end was taken in this text while it read differently.
    fn ends_in_other_words(&self, order: u64, text: &Arc<PreparedMarkdown>, cx: &App) -> bool {
        let held = self.state.read(cx).held.as_ref();
        held.and_then(Held::across).is_some_and(|(_, beyond)| {
            let End::Within { text: before, .. } = &beyond.end else {
                return false;
            };
            beyond.order == order && !Arc::ptr_eq(before, text) && before.text != text.text
        })
    }

    /// Whether the end that moves is in another text than the selection began in.
    pub(super) fn is_across(&self, cx: &App) -> bool {
        let held = self.state.read(cx).held.as_ref();
        held.is_some_and(|held| held.across().is_some())
    }

    pub(super) fn is_dragging(&self, view: &GlobalElementId, cx: &App) -> bool {
        let held = self.state.read(cx).held.as_ref();
        held.is_some_and(|held| held.dragging && held.holder.view == *view)
    }

    /// Follows a view whose text was prepared again. A selection in another text is over.
    pub(super) fn refresh(&self, holder: &Holder, cx: &mut App) {
        if let Some(order) = holder.order
            && self.ends_in_other_words(order, &holder.text, cx)
            && self.began_in(holder.painter, cx).is_some()
        {
            // The texts it goes over may be drawn already in this frame: they are drawn once more.
            let selection = self.clone();
            cx.defer(move |cx| selection.clear(cx));
            return;
        }
        let held = self.state.read(cx).held.as_ref();
        let Some(held) = held.filter(|held| held.holder.view == holder.view) else {
            return;
        };
        let before = &held.holder;
        let same_text = Arc::ptr_eq(&before.text, &holder.text);
        if same_text && before.names == holder.names && before.painter == holder.painter {
            return;
        }
        let keep = same_text || before.text.text == holder.text.text;
        // The other texts it goes over may be drawn already in this frame.
        let others = (!keep && held.across().is_some()).then_some(before.painter);
        self.state.update(cx, |state, _| {
            if !keep {
                state.held = None;
            } else if let Some(held) = &mut state.held {
                held.holder = holder.clone();
            }
        });
        if let Some(painter) = others {
            cx.defer(move |cx| cx.notify(painter));
        }
    }

    /// The button went down over a view.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn press(
        &self,
        holder: Holder,
        offset: usize,
        clicks: usize,
        extend: bool,
        target: Option<Target>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if extend && self.state.read(cx).just_begun {
            // The end was taken here already, before this view heard of the press.
            window.focus(&self.focus_handle(cx), cx);
            window.prevent_default();
            return;
        }
        let painter = holder.painter;
        let unit = Unit::of_clicks(clicks);
        let (before, selects) = self.state.update(cx, |state, _| {
            state.just_begun = true;
            let before = state.held.take();
            let other = before.as_ref().map(|held| held.holder.painter);
            let held = match before {
                Some(mut held) if extend && held.holder.view == holder.view => {
                    held.head = held.unit.around(&holder.text, offset);
                    held.dragging = true;
                    held.pressed = None;
                    held.beyond = None;
                    held.holder = holder;
                    held
                }
                _ => {
                    let around = unit.around(&holder.text, offset);
                    Held {
                        anchor: around.clone(),
                        head: around,
                        unit,
                        dragging: true,
                        pressed: target
                            .filter(|_| clicks <= 1 && !extend)
                            .map(|target| (target, position)),
                        beyond: None,
                        holder,
                    }
                }
            };
            let selects = !held.range().is_empty();
            state.held = Some(held);
            (other, selects)
        });
        if selects {
            window.focus(&self.focus_handle(cx), cx);
            // Or an element around the view takes the focus.
            window.prevent_default();
        }
        cx.notify(painter);
        if let Some(before) = before.filter(|before| *before != painter) {
            cx.notify(before);
        }
        let state = self.state.clone();
        cx.defer(move |cx| state.update(cx, |state, _| state.just_begun = false));
    }

    /// The button went down somewhere outside of the view that asks.
    pub(super) fn pressed_elsewhere(&self, cx: &mut App) {
        let state = self.state.read(cx);
        if state.held.is_some() && !state.just_begun {
            self.clear(cx);
        }
    }

    /// The pointer moved with the button down. Returns whether the selection changed.
    pub(super) fn drag(
        &self,
        offset: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let changed = self.state.update(cx, |state, _| {
            let held = state.held.as_mut()?;
            if let Some((_, from)) = held.pressed {
                let (dx, dy) = (position.x - from.x, position.y - from.y);
                if f32::from(dx).hypot(f32::from(dy)) < PRESS_SLACK {
                    return None;
                }
                held.pressed = None;
            }
            let before = held.range();
            held.head = held.unit.around(&held.holder.text, offset);
            let now = held.range();
            (before != now).then_some((held.holder.painter, !now.is_empty()))
        });
        let Some((painter, selects)) = changed else {
            return false;
        };
        if selects {
            window.focus(&self.focus_handle(cx), cx);
        }
        cx.notify(painter);
        true
    }

    /// The button went up. Returns the link or mention that was pressed and not dragged from.
    pub(super) fn release(&self, cx: &mut App) -> Option<Target> {
        self.state.update(cx, |state, _| {
            let held = state.held.as_mut()?;
            held.dragging = false;
            held.pressed.take().map(|(target, _)| target)
        })
    }
}
